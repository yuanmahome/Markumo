use super::{
    storage, unique_id, valid_name,
    wire::{Reply, Request},
    Hub, Job, LanStore, Remote, Result, Share,
};
use crate::{
    commands::{
        files::FileStore,
        workspace::{reveal_path, WorkspaceStore},
    },
    files,
    workspace::guard,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{atomic::Ordering, Arc},
};
use tauri::{AppHandle, Manager, State, Window};
use tauri_plugin_dialog::DialogExt;

#[tauri::command]
pub fn lan_status(store: State<'_, LanStore>) -> std::result::Result<Value, String> {
    let hub = store.0.as_ref().map_err(Clone::clone)?;
    let state = hub.state.lock().map_err(|e| e.to_string())?;
    let seen: Vec<_> = state.seen.values().map(|(p, _)| p).collect();
    Ok(json!({
        "config": state.config, "seen":seen, "addresses": state.addresses,
        "pending":state.pending, "reports":state.reports, "error":state.error,
        "discoveryError":state.discovery_error,
    }))
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Source {
    Pick,
    Document {
        name: String,
        text: String,
        encoding: String,
        bom: bool,
    },
    Token {
        token: String,
    },
    Workspace {
        path: PathBuf,
    },
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Action {
    Enable {
        enabled: bool,
    },
    Rename {
        name: String,
    },
    Pair {
        ip: Ipv4Addr,
        id: Option<String>,
    },
    Confirm {
        code: String,
        accept: bool,
    },
    Forget {
        peer: String,
    },
    Share {
        peer: String,
        writable: bool,
    },
    Unshare {
        id: String,
    },
    Subscribe {
        peer: String,
        root: String,
        both: bool,
    },
    Unsubscribe {
        id: String,
    },
    Sync {
        id: String,
    },
    Send {
        peer: String,
        source: Source,
    },
    Browse {
        peer: String,
        root: Option<String>,
        dir: String,
    },
    Download {
        peer: String,
        root: String,
        path: String,
    },
    Open {
        file: String,
    },
    SaveAs {
        file: String,
    },
    Reveal {
        file: Option<String>,
        job: Option<String>,
    },
}

#[tauri::command]
pub async fn lan_action(
    app: AppHandle,
    window: Window,
    action: Action,
) -> std::result::Result<Value, String> {
    let hub = app.state::<LanStore>().0.clone()?;
    tauri::async_runtime::spawn_blocking(move || {
        hub.execute(&app, &window, action)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn pick(app: &AppHandle, window: &Window, folder: bool) -> Result<Option<PathBuf>> {
    let dialog = app.dialog().file().set_parent(window);
    let selected = if folder {
        dialog.blocking_pick_folder()
    } else {
        dialog.blocking_pick_file()
    };
    Ok(selected.map(|p| p.into_path()).transpose()?)
}

fn source_bytes(
    app: &AppHandle,
    window: &Window,
    source: Source,
) -> Result<Option<(String, Vec<u8>)>> {
    let path = match source {
        Source::Pick => match pick(app, window, false)? {
            Some(path) => path,
            None => return Ok(None),
        },
        Source::Document {
            name,
            text,
            encoding,
            bom,
        } => {
            storage::name(&name)?;
            let bytes = files::codec::encode(&text, &encoding, bom)?;
            return Ok(Some((name, bytes)));
        }
        Source::Token { token } => {
            let store = app.state::<FileStore>();
            let mut service = store.lock().map_err(|_| "文件服务不可用")?;
            service.set_owner(window.label());
            service.revealed_path(&token)?
        }
        Source::Workspace { path } => {
            let workspace = app.state::<WorkspaceStore>().for_window(window.label())?;
            let ws = workspace.lock().map_err(|_| "工作区不可用")?;
            guard::validate_under_root(ws.root_for_path(&path)?, &path)?
        }
    };
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("文件名无效")?
        .to_owned();
    storage::name(&name)?;
    Ok(Some((name, files::read_disk(&path)?.0)))
}

impl Hub {
    fn roots(&self, peer: &str) -> Result<Vec<Remote>> {
        match self.connect(peer)?.request(Request::Shares, None)? {
            Reply::Shares(roots) => Ok(roots),
            _ => Err("读取共享目录失败".into()),
        }
    }

    fn receipt(&self, file: &str) -> Result<PathBuf> {
        if !self
            .state
            .lock()
            .unwrap()
            .config
            .inbox
            .iter()
            .any(|r| r.file == file)
        {
            return Err("无效的接收记录".into());
        }
        storage::received(&self.inbox(), file)
    }

    pub(super) fn copy_receipt(
        &self,
        file: &str,
        mut selected: PathBuf,
        store: &FileStore,
    ) -> Result<()> {
        // Revalidate the receipt after the native dialog. Copy bytes directly,
        // including formats the text editor can only preview.
        let source = self.receipt(file)?;
        let mut completed = false;
        if selected.extension().is_none_or(|ext| ext.is_empty()) {
            if let Some(ext) = source.extension() {
                completed = selected.set_extension(ext);
            }
        }
        let target = files::checked_path(&selected, true)?;
        let identity = files::file_identity(&target);
        if source == target || identity.is_some_and(|id| files::file_identity(&source) == Some(id))
        {
            return Err("请选择原文件以外的保存位置或文件名".into());
        }
        let version = files::disk_version(&target)?;
        if completed && version.is_some() {
            // The dialog did not confirm replacement of the suffixed path.
            return Err("补全扩展名后文件已存在，请使用完整文件名另存".into());
        }
        let (bytes, _, _) = files::read_disk(&source)?;
        let service = store.lock().map_err(|_| "文件服务不可用")?;
        if service.owner_of_path(&target, identity).is_some() {
            return Err("目标文件已打开，请选择其他文件名".into());
        }
        files::atomic::write_conversion_checked(&target, &bytes, version.as_deref(), || {
            if files::checked_path(&selected, true)? != target {
                return files::fail("scope", "保存位置已变化，请重试");
            }
            Ok(())
        })?;
        Ok(())
    }

    fn job(&self, id: &str) -> Result<Job> {
        self.state
            .lock()
            .unwrap()
            .config
            .jobs
            .iter()
            .find(|j| j.id == id)
            .cloned()
            .ok_or_else(|| "同步任务不存在".into())
    }

    pub(super) fn add_folder(
        &self,
        peer: &str,
        path: &Path,
        remote: Option<Remote>,
        write: bool,
    ) -> Result<()> {
        let dir = self.folder(path)?;
        let id = unique_id()?;
        self.update(|cfg| {
            if !cfg.enabled || !cfg.peers.iter().any(|p| p.id == peer) {
                return Err("设备未连接".into());
            }
            let overlaps = |other: &Path| dir.starts_with(other) || other.starts_with(&dir);
            if cfg.jobs.iter().any(|j| overlaps(&j.dir)) {
                return Err("此目录已参与同步，请使用独立目录".into());
            }
            if let Some(remote) = remote {
                if write && !remote.writable {
                    return Err("对方没有允许双向同步".into());
                }
                if cfg.shares.iter().any(|s| overlaps(&s.dir))
                    || cfg
                        .jobs
                        .iter()
                        .any(|j| j.peer == peer && j.remote == remote.id)
                {
                    return Err("此目录已共享或已订阅".into());
                }
                cfg.jobs.push(Job {
                    id,
                    peer: peer.into(),
                    remote: remote.id,
                    name: remote.name,
                    dir,
                    both: write,
                });
            } else {
                if cfg
                    .shares
                    .iter()
                    .any(|s| s.peer == peer && overlaps(&s.dir))
                {
                    return Err("此目录已共享给该设备".into());
                }
                cfg.shares.push(Share {
                    id,
                    peer: peer.into(),
                    dir,
                    writable: write,
                });
            }
            Ok(())
        })
    }

    fn execute(
        self: &Arc<Self>,
        app: &AppHandle,
        window: &Window,
        action: Action,
    ) -> Result<Value> {
        match action {
            Action::Enable { enabled } => {
                if enabled {
                    self.start()?
                } else {
                    self.stop()?
                }
            }
            Action::Rename { name } => {
                if !valid_name(&name) {
                    return Err("请输入 1–48 个字符的设备名".into());
                }
                self.update(|cfg| {
                    cfg.name = name.trim().into();
                    Ok(())
                })?;
            }
            Action::Pair { ip, id } => {
                // Decisions arrive in separate IPC calls on *both* computers.
                self.pair(ip, id.as_deref())?;
            }
            Action::Confirm { code, accept } => {
                let mut state = self.state.lock().unwrap();
                let pending = state
                    .pending
                    .as_mut()
                    .filter(|p| p.code == code)
                    .ok_or("配对已过期")?;
                if pending.waiting {
                    return Err("已确认配对".into());
                }
                pending
                    .decision
                    .try_send(accept)
                    .map_err(|_| "配对已结束")?;
                pending.waiting = true;
            }
            Action::Share { peer, writable } => {
                self.peer(&peer)?;
                let Some(path) = pick(app, window, true)? else {
                    return Ok(Value::Null);
                };
                self.add_folder(&peer, &path, None, writable)?;
            }
            Action::Subscribe { peer, root, both } => {
                let remote = self
                    .roots(&peer)?
                    .into_iter()
                    .find(|r| r.id == root)
                    .ok_or("共享已取消")?;
                let Some(path) = pick(app, window, true)? else {
                    return Ok(Value::Null);
                };
                self.add_folder(&peer, &path, Some(remote), both)?;
            }
            Action::Unshare { id } => {
                let _guard = self.writes.lock().unwrap();
                self.update(|cfg| {
                    cfg.shares.retain(|s| s.id != id);
                    Ok(())
                })?;
            }
            Action::Forget { .. } | Action::Unsubscribe { .. } => {
                let _guard = self.writes.lock().unwrap();
                let mut removed = Vec::new();
                self.update(|cfg| {
                    if let Action::Forget { peer } = &action {
                        cfg.peers.retain(|p| p.id != *peer);
                        cfg.shares.retain(|s| s.peer != *peer);
                    }
                    cfg.jobs.retain(|j| {
                        let remove = match &action {
                            Action::Forget { peer } => j.peer == *peer,
                            Action::Unsubscribe { id } => j.id == *id,
                            _ => false,
                        };
                        if remove {
                            removed.push(j.id.clone());
                        }
                        !remove
                    });
                    Ok(())
                })?;
                if let Action::Forget { peer } = &action {
                    self.state.lock().unwrap().disconnect(Some(peer));
                }
                for id in removed {
                    self.state.lock().unwrap().reports.remove(&id);
                    let _ = std::fs::remove_file(self.data.join(format!("sync-{id}.json")));
                }
            }
            Action::Sync { id } => {
                self.run_job(self.epoch.load(Ordering::Acquire), &self.job(&id)?)?
            }
            Action::Send { peer, source } => {
                self.peer(&peer)?;
                let Some((name, bytes)) = source_bytes(app, window, source)? else {
                    return Ok(Value::Null);
                };
                if bytes.len() > storage::LIMIT {
                    return Err("文件超过 16 MiB".into());
                }
                if !matches!(
                    self.connect(&peer)?
                        .request(Request::Send { name }, Some(&bytes))?,
                    Reply::Ok
                ) {
                    return Err("未收到接收确认".into());
                }
            }
            Action::Browse { peer, root, dir } => {
                if let Some(root) = root {
                    let Reply::List(entries) = self
                        .connect(&peer)?
                        .request(Request::List { root, dir }, None)?
                    else {
                        return Err("无法读取目录".into());
                    };
                    return Ok(json!(entries));
                }
                return Ok(json!(self.roots(&peer)?));
            }
            Action::Download { peer, root, path } => {
                storage::validate(&path, true)?;
                let bytes = self.connect(&peer)?.download(&root, &path)?;
                return Ok(json!(self.receive(
                    &peer,
                    path.rsplit('/').next().unwrap(),
                    &bytes
                )?));
            }
            Action::Open { file } => {
                let path = self.receipt(&file)?;
                let store = app.state::<FileStore>();
                let mut service = store.lock().map_err(|_| "文件服务不可用")?;
                service.set_owner(window.label());
                return Ok(serde_json::to_value(service.open_selected(path, None)?)?);
            }
            Action::SaveAs { file } => {
                let source = self.receipt(&file)?;
                let mut dialog = app
                    .dialog()
                    .file()
                    .set_parent(window)
                    .set_title("另存为")
                    .set_file_name(&file);
                if let Some(ext) = source.extension().and_then(|e| e.to_str()) {
                    if ext.chars().all(|c| c.is_ascii_alphanumeric()) {
                        dialog = dialog.add_filter(format!("原文件类型 (*.{ext})"), &[ext]);
                    }
                }
                let Some(path) = dialog.blocking_save_file() else {
                    return Ok(Value::Null);
                };
                self.copy_receipt(&file, path.into_path()?, &app.state::<FileStore>())?;
            }
            Action::Reveal { file, job } => {
                let path = if let Some(id) = job {
                    storage::root(&self.job(&id)?.dir)?
                } else if let Some(file) = file {
                    self.receipt(&file)?
                } else {
                    std::fs::create_dir_all(self.inbox())?;
                    storage::root(&self.inbox())?
                };
                reveal_path(&path)?;
            }
        }
        Ok(Value::Bool(true))
    }
}
