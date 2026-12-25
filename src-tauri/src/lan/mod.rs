//! One LAN service per application profile, shared by all editor windows.
mod ipc;
mod network;
mod storage;
mod sync;
#[cfg(test)]
mod tests;
mod wire;

pub use ipc::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::SyncSender,
        Arc, Mutex,
    },
    time::Instant,
};
use tauri::{AppHandle, Emitter, Manager};
use wire::Identity;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const PORT: u16 = 45837;

#[derive(Clone, Serialize, Deserialize)]
struct Peer {
    id: String,
    name: String,
    ip: Ipv4Addr,
}

#[derive(Clone, Serialize, Deserialize)]
struct Share {
    id: String,
    peer: String,
    dir: PathBuf,
    writable: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Remote {
    id: String,
    name: String,
    writable: bool,
}

impl Share {
    fn remote(&self) -> Remote {
        Remote {
            id: self.id.clone(),
            name: self
                .dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            writable: self.writable,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    id: String,
    peer: String,
    remote: String,
    name: String,
    dir: PathBuf,
    both: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Receipt {
    file: String,
    from: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Config {
    name: String,
    enabled: bool,
    peers: Vec<Peer>,
    shares: Vec<Share>,
    jobs: Vec<Job>,
    inbox: Vec<Receipt>,
}

impl Default for Config {
    fn default() -> Self {
        let name = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .ok()
            .filter(|name| valid_name(name))
            .unwrap_or_else(|| "Markumo".into());
        Self {
            name,
            enabled: false,
            peers: vec![],
            shares: vec![],
            jobs: vec![],
            inbox: vec![],
        }
    }
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.chars().count() <= 48 && !name.chars().any(char::is_control)
}

fn unique_id() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "无法生成目录编号")?;
    Ok(wire::hex(&bytes))
}

fn save_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path.parent().ok_or("无效的配置路径")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[derive(Serialize)]
struct Pairing {
    name: String,
    ip: Ipv4Addr,
    code: String,
    waiting: bool,
    #[serde(skip)]
    decision: SyncSender<bool>,
}

#[derive(Default, Serialize)]
struct Progress {
    running: bool,
    message: String,
    failed: bool,
}

#[derive(Default)]
struct State {
    config: Config,
    connections: Vec<(String, std::sync::Weak<std::net::TcpStream>)>,
    seen: HashMap<String, (Peer, Instant)>,
    addresses: Vec<Ipv4Addr>,
    pending: Option<Pairing>,
    reports: HashMap<String, Progress>,
    error: String,
    discovery_error: String,
}

impl State {
    fn disconnect(&mut self, peer: Option<&str>) {
        self.connections.retain(|(id, connection)| {
            let Some(socket) = connection.upgrade() else {
                return false;
            };
            if peer.is_some_and(|peer| peer != id) {
                return true;
            }
            let _ = socket.shutdown(std::net::Shutdown::Both);
            false
        });
    }
}

type Notify = Box<dyn Fn(&str) + Send + Sync>;

pub struct Hub {
    state: Mutex<State>,
    data: PathBuf,
    identity: Identity,
    epoch: AtomicUsize,
    clients: AtomicUsize,
    index: storage::Index,
    writes: Mutex<()>,
    notify: Option<Notify>,
    #[cfg(test)]
    port: std::sync::atomic::AtomicU16,
}

pub struct LanStore(std::result::Result<Arc<Hub>, String>);

impl LanStore {
    // Only exact local destinations chosen through the native folder picker.
    // No peer-supplied name or relative path can create a workspace grant.
    pub fn is_sync_directory(&self, path: &Path) -> bool {
        self.0.as_ref().is_ok_and(|hub| {
            hub.state
                .lock()
                .is_ok_and(|state| state.config.jobs.iter().any(|job| job.dir == path))
        })
    }
}

pub fn configure(app: &AppHandle, profile: &Path) {
    // Failure of an optional LAN feature must not prevent editing local files.
    let handle = app.clone();
    let notify: Notify = Box::new(move |message| {
        let _ = handle.emit("lan-notice", message);
    });
    let service = Hub::load(profile.join("lan"), Some(notify)).map_err(|e| e.to_string());
    if let Ok(hub) = &service {
        let enabled = hub.state.lock().unwrap().config.enabled;
        if enabled {
            if let Err(e) = hub.start() {
                let mut state = hub.state.lock().unwrap();
                state.config.enabled = false;
                state.error = e.to_string();
            }
        }
    }
    app.manage(LanStore(service));
}

impl Hub {
    fn load(data: PathBuf, notify: Option<Notify>) -> Result<Arc<Self>> {
        let identity = if data.join("identity").try_exists()? {
            serde_json::from_slice(&fs::read(data.join("identity"))?)?
        } else {
            Identity::generate()?
        };
        let config = if data.join("settings.json").try_exists()? {
            serde_json::from_slice(&fs::read(data.join("settings.json"))?)?
        } else {
            Config::default()
        };
        Ok(Arc::new(Self {
            state: Mutex::new(State {
                config,
                ..State::default()
            }),
            data,
            identity,
            epoch: AtomicUsize::new(0),
            clients: AtomicUsize::new(0),
            index: storage::Index::default(),
            writes: Mutex::new(()),
            notify,
            #[cfg(test)]
            port: std::sync::atomic::AtomicU16::new(PORT),
        }))
    }

    fn notice(&self, message: &str) {
        if let Some(notify) = &self.notify {
            notify(message);
        }
    }

    fn update(&self, change: impl FnOnce(&mut Config) -> Result<()>) -> Result<()> {
        let mut state = self.state.lock().unwrap();
        let mut next = state.config.clone();
        change(&mut next)?;
        save_json(&self.data.join("settings.json"), &next)?;
        state.config = next;
        Ok(())
    }

    fn peer(&self, id: &str) -> Result<Peer> {
        let state = self.state.lock().unwrap();
        if !state.config.enabled {
            return Err("局域网互联已关闭".into());
        }
        state
            .config
            .peers
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| "设备未配对或已解除配对".into())
    }

    fn share(&self, peer: &str, id: &str) -> Result<Share> {
        let state = self.state.lock().unwrap();
        if !state.config.enabled {
            return Err("局域网互联已关闭".into());
        }
        state
            .config
            .shares
            .iter()
            .find(|s| s.peer == peer && s.id == id)
            .cloned()
            .ok_or_else(|| "此目录已取消共享或未授权".into())
    }

    fn inbox(&self) -> PathBuf {
        self.data.join("inbox")
    }

    fn receive(&self, id: &str, name: &str, bytes: &[u8]) -> Result<String> {
        let _guard = self.writes.lock().unwrap();
        let from = self.peer(id)?.name;
        let file = storage::receive(&self.inbox(), name, bytes)?;
        self.update(|cfg| {
            cfg.inbox.retain(|item| item.file != file);
            cfg.inbox.insert(
                0,
                Receipt {
                    file: file.clone(),
                    from: from.clone(),
                },
            );
            cfg.inbox.truncate(100);
            Ok(())
        })?;
        self.notice(&format!("已收到 {from} 的文件「{file}」，可在“设备”中打开"));
        Ok(file)
    }

    fn folder(&self, path: &Path) -> Result<PathBuf> {
        let dir = storage::root(path)?;
        let profile = self.data.canonicalize()?;
        let profile = profile.parent().ok_or("无效的应用目录")?;
        if dir.starts_with(profile) || profile.starts_with(&dir) {
            return Err("请选择不包含应用配置的独立目录".into());
        }
        Ok(dir)
    }

    fn active(&self, epoch: usize) -> bool {
        self.epoch.load(Ordering::Acquire) == epoch && epoch % 2 == 1
    }
}
