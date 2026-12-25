use super::{
    save_json, storage, valid_name,
    wire::{Channel, Reply, Request},
    Hub, Pairing, Peer, Result, PORT,
};
use serde::{Deserialize, Serialize};
use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    sync::{atomic::Ordering, mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
struct Beacon {
    markumo: u8,
    id: String,
    name: String,
}

fn local(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local() || (cfg!(test) && ip.is_loopback())
}

impl Hub {
    pub(super) fn start(self: &Arc<Self>) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if self.epoch.load(Ordering::Acquire) % 2 == 1 {
            return Ok(());
        }
        let addr = (Ipv4Addr::UNSPECIFIED, PORT);
        let listener = TcpListener::bind(addr).map_err(|e| format!("无法监听 TCP {PORT}：{e}"))?;
        listener.set_nonblocking(true)?;
        let udp = UdpSocket::bind(addr).and_then(|socket| {
            socket.set_nonblocking(true)?;
            socket.set_broadcast(true)?;
            Ok(socket)
        });
        state.discovery_error = udp
            .as_ref()
            .err()
            .map(|_| "自动发现不可用，请使用 IP 配对".to_string())
            .unwrap_or_default();
        if !self.data.join("identity").try_exists()? {
            save_json(&self.data.join("identity"), &self.identity)?;
        }
        let mut config = state.config.clone();
        config.enabled = true;
        save_json(&self.data.join("settings.json"), &config)?;
        state.config = config;
        state.error.clear();
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        let server = self.clone();
        thread::spawn(move || server.listen(epoch, listener, udp.ok()));
        let worker = self.clone();
        thread::spawn(move || worker.scheduler(epoch));
        Ok(())
    }

    pub(super) fn stop(&self) -> Result<()> {
        let _guard = self.writes.lock().unwrap();
        let mut state = self.state.lock().unwrap();
        let mut config = state.config.clone();
        config.enabled = false;
        let persisted = save_json(&self.data.join("settings.json"), &config);
        state.config = config;
        if self.epoch.load(Ordering::Acquire) % 2 == 1 {
            self.epoch.fetch_add(1, Ordering::AcqRel);
        }
        state.pending = None;
        state.disconnect(None);
        state.seen.clear();
        state.reports.clear();
        state.addresses.clear();
        state.error.clear();
        state.discovery_error.clear();
        persisted
    }

    fn advertise(&self, socket: Option<&UdpSocket>) {
        let interfaces = if_addrs::get_if_addrs().unwrap_or_default();
        let ips: Vec<_> = interfaces
            .into_iter()
            .filter_map(|iface| match iface.addr {
                if_addrs::IfAddr::V4(v) if local(v.ip) => Some(v),
                _ => None,
            })
            .collect();
        let mut state = self.state.lock().unwrap();
        if !state.config.enabled {
            return;
        }
        state.addresses = ips.iter().map(|v| v.ip).collect();
        state.seen.retain(|_, (_, at)| at.elapsed().as_secs() < 15);
        let Some(socket) = socket else {
            return;
        };
        let beacon = Beacon {
            markumo: 1,
            name: state.config.name.clone(),
            id: self.identity.id.clone(),
        };
        drop(state);
        if let Ok(packet) = serde_json::to_vec(&beacon) {
            for ip in ips {
                if let Some(address) = ip.broadcast {
                    let _ = socket.send_to(&packet, (address, PORT));
                }
            }
        }
    }

    pub(super) fn discover(&self, socket: &UdpSocket) {
        let mut packet = [0; 512];
        for _ in 0..32 {
            let Ok((n, SocketAddr::V4(addr))) = socket.recv_from(&mut packet) else {
                break;
            };
            if !local(*addr.ip()) {
                continue;
            }
            let Ok(Beacon {
                markumo: 1,
                id,
                name,
            }) = serde_json::from_slice(&packet[..n])
            else {
                continue;
            };
            if !valid_name(&name)
                || id == self.identity.id
                || id.len() != 64
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                continue;
            }
            let mut state = self.state.lock().unwrap();
            if state.config.enabled && (state.seen.len() < 128 || state.seen.contains_key(&id)) {
                // This is only an address hint. A beacon never confers access.
                state.seen.insert(
                    id.clone(),
                    (
                        Peer {
                            id,
                            name,
                            ip: *addr.ip(),
                        },
                        Instant::now(),
                    ),
                );
            }
        }
    }

    fn listen(self: Arc<Self>, epoch: usize, listener: TcpListener, udp: Option<UdpSocket>) {
        let mut next = Instant::now();
        while self.active(epoch) {
            if Instant::now() >= next {
                self.advertise(udp.as_ref());
                next = Instant::now() + Duration::from_secs(4);
            }
            if let Some(socket) = &udp {
                self.discover(socket);
            }
            for _ in 0..12 {
                match listener.accept() {
                    Ok((stream, SocketAddr::V4(addr)))
                        if local(*addr.ip()) && self.clients.load(Ordering::Relaxed) < 8 =>
                    {
                        self.clients.fetch_add(1, Ordering::Relaxed);
                        let server = self.clone();
                        thread::spawn(move || {
                            let _ = server.serve(epoch, stream, *addr.ip());
                            server.clients.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                    _ => (),
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn track(&self, channel: &Channel, epoch: usize) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        if !self.active(epoch) {
            return Err("互联已关闭".into());
        }
        state
            .connections
            .retain(|(_, socket)| socket.strong_count() != 0);
        state
            .connections
            .push((channel.peer.clone(), Arc::downgrade(&channel.stream)));
        Ok(())
    }

    fn dial(&self, ip: Ipv4Addr) -> Result<Channel> {
        let epoch = self.epoch.load(Ordering::Acquire);
        if !self.active(epoch) {
            return Err("互联已关闭".into());
        }
        if !local(ip) {
            return Err("请输入内网 IPv4 地址".into());
        }
        #[cfg(not(test))]
        let port = PORT;
        #[cfg(test)]
        let port = self.port.load(Ordering::Relaxed);
        let stream =
            TcpStream::connect_timeout(&SocketAddrV4::new(ip, port).into(), Duration::from_secs(3))
                .map_err(|_| "设备离线或连接失败，稍后可重试")?;
        let channel = Channel::open(stream, &self.identity, true)?;
        self.track(&channel, epoch)?;
        Ok(channel)
    }

    pub(super) fn connect(&self, id: &str) -> Result<Channel> {
        let peer = self.peer(id)?;
        let ip = self
            .state
            .lock()
            .unwrap()
            .seen
            .get(id)
            .map(|(p, _)| p.ip)
            .unwrap_or(peer.ip);
        let channel = self.dial(ip)?;
        if channel.peer != id {
            return Err("设备身份不符，请重新核对配对".into());
        }
        self.peer(id)?;
        self.state
            .lock()
            .unwrap()
            .seen
            .insert(id.to_owned(), (Peer { ip, ..peer }, Instant::now()));
        Ok(channel)
    }

    pub(super) fn pair(&self, ip: Ipv4Addr, expected: Option<&str>) -> Result<()> {
        let epoch = self.epoch.load(Ordering::Acquire);
        if !self.active(epoch) {
            return Err("请先开启局域网互联".into());
        }
        let mut channel = self.dial(ip)?;
        if expected.is_some_and(|id| id != channel.peer) {
            return Err("发现的设备已变化，请重试".into());
        }
        let name = self.state.lock().unwrap().config.name.clone();
        let Reply::Pair(remote) = channel.request(Request::Pair(name), None)? else {
            return Err("配对失败".into());
        };
        self.confirm(epoch, &mut channel, ip, remote)
    }

    fn confirm(
        &self,
        epoch: usize,
        channel: &mut Channel,
        ip: Ipv4Addr,
        name: String,
    ) -> Result<()> {
        if !valid_name(&name) {
            return Err("设备名称无效".into());
        }
        let (decision, rx) = mpsc::sync_channel(1);
        {
            let mut state = self.state.lock().unwrap();
            if state.pending.is_some() || !self.active(epoch) {
                return Err("已有配对请求或互联已关闭".into());
            }
            state.pending = Some(Pairing {
                name: name.clone(),
                ip,
                code: channel.code.clone(),
                waiting: false,
                decision,
            });
        }
        self.notice("请在“设备”中核对两台电脑上的配对码");
        let result: Result<()> = (|| {
            let approved = rx.recv_timeout(Duration::from_secs(90)).unwrap_or(false);
            channel.send(&approved)?;
            if !approved || !channel.read::<bool>(8)? {
                return Err("配对已取消或超时".into());
            }
            let id = channel.peer.clone();
            let peer = Peer {
                id: id.clone(),
                name,
                ip,
            };
            self.update(|cfg| {
                if !self.active(epoch) || !cfg.enabled {
                    return Err("互联已关闭".into());
                }
                cfg.peers.retain(|p| p.id != id);
                cfg.peers.push(peer.clone());
                Ok(())
            })?;
            self.state
                .lock()
                .unwrap()
                .seen
                .insert(id, (peer, Instant::now()));
            Ok(())
        })();
        let mut state = self.state.lock().unwrap();
        if state
            .pending
            .as_ref()
            .is_some_and(|p| p.code == channel.code)
        {
            state.pending = None;
            state.error = result
                .as_ref()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
        }
        result
    }

    pub(super) fn serve(&self, epoch: usize, stream: TcpStream, ip: Ipv4Addr) -> Result<()> {
        let mut channel = Channel::open(stream, &self.identity, false)?;
        self.track(&channel, epoch)?;
        let id = channel.peer.clone();
        for index in 0..20_002 {
            let request = channel.read::<Request>(8192)?;
            if !self.active(epoch) {
                return Err("互联已关闭".into());
            }
            if let Request::Pair(name) = request {
                if index != 0 {
                    return Err("无效的配对请求".into());
                }
                let own = self.state.lock().unwrap().config.name.clone();
                channel
                    .stream
                    .set_read_timeout(Some(Duration::from_secs(100)))?;
                channel.send(&Reply::Pair(own))?;
                return self.confirm(epoch, &mut channel, ip, name);
            }
            let Ok(peer) = self.peer(&id) else {
                channel.send(&Reply::Error("对方未授权此设备，请重新配对".into()))?;
                return Ok(());
            };
            if index == 0 {
                channel
                    .stream
                    .set_read_timeout(Some(Duration::from_secs(120)))?;
                self.state
                    .lock()
                    .unwrap()
                    .seen
                    .insert(id.clone(), (Peer { ip, ..peer }, Instant::now()));
            }
            if let Err(e) = self.reply(&mut channel, request) {
                let message = if e.is::<std::io::Error>()
                    || e.is::<crate::workspace::guard::GuardError>()
                    || e.is::<crate::files::FileError>()
                {
                    "对方无法访问文件，请检查目录".into()
                } else {
                    e.to_string()
                };
                let _ = channel.send(&Reply::Error(message));
                return Err(e);
            }
        }
        Ok(())
    }

    fn reply(&self, channel: &mut Channel, request: Request) -> Result<()> {
        let peer = channel.peer.clone();
        let id = peer.as_str();
        let reply = match request {
            Request::Pair(_) => unreachable!(),
            Request::Shares => {
                let state = self.state.lock().unwrap();
                Reply::Shares(
                    state
                        .config
                        .shares
                        .iter()
                        .filter(|s| s.peer == id)
                        .map(|s| s.remote())
                        .collect(),
                )
            }
            Request::List { root, dir } => {
                Reply::List(storage::list(&self.share(id, &root)?.dir, &dir)?)
            }
            Request::Index { root } => {
                let manifest = self.index.scan(&self.share(id, &root)?.dir)?;
                self.share(id, &root)?;
                Reply::Index(manifest)
            }
            Request::Get { root, path } => {
                let data = storage::read(&self.share(id, &root)?.dir, &path)?;
                self.share(id, &root)?;
                channel.send(&Reply::File)?;
                return channel.send_bytes(&data);
            }
            Request::Send { name } => {
                storage::name(&name)?;
                let bytes = channel.read_bytes(storage::LIMIT)?;
                self.receive(id, &name, &bytes)?;
                Reply::Ok
            }
            Request::Put {
                root,
                path,
                expected,
            } => {
                storage::validate(&path, true)?;
                let bytes = channel.read_bytes(storage::LIMIT)?;
                let _guard = self.writes.lock().unwrap();
                let share = self.share(id, &root)?;
                if !share.writable {
                    return Err("对方仅允许读取此目录".into());
                }
                storage::put(&share.dir, &path, expected.as_deref(), &bytes)?;
                Reply::Ok
            }
        };
        channel.send(&reply)
    }
}
