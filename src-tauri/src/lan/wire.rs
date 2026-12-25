//! Only discovery is plaintext. All requests, responses and file bytes travel
//! inside Noise records. The handshake binds the two confirmation screens.
use super::{
    storage::{Entry, Manifest, LIMIT},
    Remote, Result,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use snow::{Builder, TransportState};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::TcpStream,
    sync::Arc,
    time::Duration,
};

const SUITE: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const CHUNK: usize = 60 * 1024;
const MAX_JSON: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub(super) enum Request {
    Pair(String),
    Shares,
    List {
        root: String,
        dir: String,
    },
    Get {
        root: String,
        path: String,
    },
    Send {
        name: String,
    },
    Index {
        root: String,
    },
    Put {
        root: String,
        path: String,
        expected: Option<String>,
    },
}

#[derive(Serialize, Deserialize)]
pub(super) enum Reply {
    Pair(String),
    Ok,
    Shares(Vec<Remote>),
    List(Vec<Entry>),
    Index(Manifest),
    File,
    Error(String),
}

#[derive(Serialize, Deserialize)]
pub(super) struct Identity {
    private: Vec<u8>,
    pub id: String,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let key = Builder::new(SUITE.parse()?).generate_keypair()?;
        Ok(Self {
            private: key.private,
            id: hex(&key.public),
        })
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) struct Channel {
    pub stream: Arc<TcpStream>,
    session: TransportState,
    pub peer: String,
    pub code: String,
}

fn connection_error(error: io::Error) -> io::Error {
    let message = match error.kind() {
        ErrorKind::UnexpectedEof
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::NotConnected
        | ErrorKind::BrokenPipe => "设备连接已中断，请确认双方已开启局域网互联后重试",
        ErrorKind::TimedOut | ErrorKind::WouldBlock => "设备连接超时，请检查网络后重试",
        _ => return error,
    };
    io::Error::new(error.kind(), message)
}

fn send_frame(mut stream: &TcpStream, frame: &[u8]) -> Result<()> {
    stream
        .write_all(&u16::try_from(frame.len())?.to_be_bytes())
        .map_err(connection_error)?;
    stream.write_all(frame).map_err(connection_error)?;
    Ok(())
}
fn read_frame(mut stream: &TcpStream) -> Result<Vec<u8>> {
    let mut size = [0; 2];
    stream.read_exact(&mut size).map_err(connection_error)?;
    let mut frame = vec![0; u16::from_be_bytes(size) as usize];
    stream.read_exact(&mut frame).map_err(connection_error)?;
    Ok(frame)
}

impl Channel {
    pub fn open(stream: TcpStream, identity: &Identity, client: bool) -> Result<Self> {
        // Accepted sockets can inherit the listener's nonblocking mode on Windows.
        // Each channel has its own worker and must wait for complete frames.
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(8)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        let builder = Builder::new(SUITE.parse()?)
            .prologue(b"Markumo LAN 1")?
            .local_private_key(&identity.private)?;
        let mut state = if client {
            builder.build_initiator()?
        } else {
            builder.build_responder()?
        };
        let mut buf = [0; 256];
        while !state.is_handshake_finished() {
            if state.is_my_turn() {
                let n = state.write_message(&[], &mut buf)?;
                send_frame(&stream, &buf[..n])?;
            } else {
                let frame = read_frame(&stream)?;
                if frame.len() > 256 || state.read_message(&frame, &mut buf)? != 0 {
                    return Err("设备握手失败".into());
                }
            }
        }
        let peer = hex(state.get_remote_static().ok_or("缺少设备身份")?);
        if peer == identity.id {
            return Err("无法连接本机".into());
        }
        let code = hex(&state.get_handshake_hash()[..8]).to_uppercase();
        if client {
            stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        }
        Ok(Self {
            stream: Arc::new(stream),
            peer,
            code,
            session: state.into_transport_mode()?,
        })
    }

    fn record(&mut self, data: &[u8]) -> Result<()> {
        let mut frame = vec![0; data.len() + 16];
        let n = self.session.write_message(data, &mut frame)?;
        send_frame(&self.stream, &frame[..n])
    }
    fn next(&mut self) -> Result<Vec<u8>> {
        let frame = read_frame(&self.stream)?;
        let mut data = vec![0; frame.len()];
        let n = self.session.read_message(&frame, &mut data)?;
        data.truncate(n);
        Ok(data)
    }
    pub fn send_bytes(&mut self, data: &[u8]) -> Result<()> {
        if data.len() > LIMIT {
            return Err("文件超过 16 MiB".into());
        }
        self.record(&(data.len() as u32).to_be_bytes())?;
        for chunk in data.chunks(CHUNK) {
            self.record(chunk)?;
        }
        Ok(())
    }
    pub fn read_bytes(&mut self, limit: usize) -> Result<Vec<u8>> {
        let size = u32::from_be_bytes(self.next()?.try_into().map_err(|_| "无效的长度")?) as usize;
        if size > limit {
            return Err("数据超过接收上限".into());
        }
        let mut data = Vec::with_capacity(size);
        while data.len() < size {
            let record = self.next()?;
            if record.len() != CHUNK.min(size - data.len()) {
                return Err("传输不完整".into());
            }
            data.extend_from_slice(&record);
        }
        Ok(data)
    }
    pub fn send(&mut self, value: &impl Serialize) -> Result<()> {
        let data = serde_json::to_vec(value)?;
        if data.len() > MAX_JSON {
            return Err("目录过大，请选择更小的子目录".into());
        }
        self.send_bytes(&data)
    }
    pub fn read<T: DeserializeOwned>(&mut self, limit: usize) -> Result<T> {
        Ok(serde_json::from_slice(&self.read_bytes(limit)?)?)
    }
    pub fn request(&mut self, request: Request, data: Option<&[u8]>) -> Result<Reply> {
        self.send(&request)?;
        if let Some(bytes) = data {
            self.send_bytes(bytes)?;
        }
        match self.read(MAX_JSON)? {
            Reply::Error(error) => Err(error.into()),
            result => Ok(result),
        }
    }
    pub fn download(&mut self, root: &str, path: &str) -> Result<Vec<u8>> {
        match self.request(
            Request::Get {
                root: root.into(),
                path: path.into(),
            },
            None,
        )? {
            Reply::File => self.read_bytes(LIMIT),
            _ => Err("对方没有返回文件".into()),
        }
    }
}
