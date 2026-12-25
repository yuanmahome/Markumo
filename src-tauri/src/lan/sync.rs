use super::{
    save_json, storage,
    wire::{Reply, Request},
    Hub, Job, Progress, Result,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    sync::Arc,
    thread,
    time::Duration,
};

#[derive(Debug, PartialEq)]
enum Action {
    Keep,
    Pull,
    Push,
    Conflict,
}

// Use a common content baseline, never wall-clock ordering. An absent file
// cannot trigger a delete, including on the first scan after reconnecting.
fn decide(
    base: Option<&String>,
    local: Option<&String>,
    remote: Option<&String>,
    both: bool,
) -> Action {
    if local == remote {
        return Action::Keep;
    }
    if remote.is_none() || remote == base && local.is_some() {
        return if both { Action::Push } else { Action::Keep };
    }
    if local.is_none() || local == base {
        Action::Pull
    } else {
        Action::Conflict
    }
}

impl Hub {
    pub(super) fn scheduler(self: Arc<Self>, epoch: usize) {
        while self.active(epoch) {
            let jobs = self.state.lock().unwrap().config.jobs.clone();
            for job in jobs {
                if !self.active(epoch) {
                    return;
                }
                let _ = self.run_job(epoch, &job);
            }
            for _ in 0..16 {
                if !self.active(epoch) {
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }
        }
    }

    fn check_job(&self, epoch: usize, job: &Job) -> Result<()> {
        let state = self.state.lock().unwrap();
        if !self.active(epoch) || !state.config.jobs.iter().any(|j| j.id == job.id) {
            return Err("同步已停止".into());
        }
        Ok(())
    }

    pub(super) fn run_job(&self, epoch: usize, job: &Job) -> Result<()> {
        self.check_job(epoch, job)?;
        {
            let mut state = self.state.lock().unwrap();
            let report = state.reports.entry(job.id.clone()).or_default();
            if report.running {
                return Err("正在同步".into());
            }
            report.running = true;
        }
        let outcome = self.sync(epoch, job);
        let mut state = self.state.lock().unwrap();
        if self.active(epoch) && state.config.jobs.iter().any(|j| j.id == job.id) {
            let report = match &outcome {
                Ok(message) => Progress {
                    message: message.clone(),
                    ..Progress::default()
                },
                Err(e) => Progress {
                    message: e.to_string(),
                    failed: true,
                    running: false,
                },
            };
            state.reports.insert(job.id.clone(), report);
        }
        outcome.map(|_| ())
    }

    fn sync(&self, epoch: usize, job: &Job) -> Result<String> {
        let mut channel = self.connect(&job.peer)?;
        let index_file = self.data.join(format!("sync-{}.json", job.id));
        let mut base: BTreeMap<String, String> = if index_file.try_exists()? {
            serde_json::from_slice(&fs::read(&index_file)?)?
        } else {
            BTreeMap::new()
        };
        let original = base.clone();
        let local = self.index.scan(&job.dir)?;
        let Reply::Index(remote) = channel.request(
            Request::Index {
                root: job.remote.clone(),
            },
            None,
        )?
        else {
            return Err("无法读取对方的文件清单".into());
        };
        let skipped = remote.skipped.saturating_add(local.skipped);
        let paths: BTreeSet<_> = local.files.keys().chain(remote.files.keys()).collect();
        base.retain(|name, _| paths.contains(name));
        let mut conflicts = 0;
        let mut changes = 0;
        for path in paths {
            self.check_job(epoch, job)?;
            storage::validate(path, true)?;
            let here = local.files.get(path);
            let there = remote.files.get(path);
            let action = decide(base.get(path), here, there, job.both);
            let next = match action {
                Action::Keep => {
                    if here != there {
                        continue;
                    }
                    here.unwrap()
                }
                Action::Push => {
                    let bytes = storage::read(&job.dir, path)?;
                    if Some(&storage::digest(&bytes)) != here {
                        return Err("本机文件已变化，等待下次同步".into());
                    }
                    self.check_job(epoch, job)?;
                    let reply = channel.request(
                        Request::Put {
                            root: job.remote.clone(),
                            path: path.clone(),
                            expected: there.cloned(),
                        },
                        Some(&bytes),
                    )?;
                    if !matches!(reply, Reply::Ok) {
                        return Err("对方未确认写入".into());
                    }
                    changes += 1;
                    here.unwrap()
                }
                Action::Pull | Action::Conflict => {
                    let bytes = channel.download(&job.remote, path)?;
                    if Some(&storage::digest(&bytes)) != there {
                        return Err("对方文件已变化，等待下次同步".into());
                    }
                    let _guard = self.writes.lock().unwrap();
                    self.check_job(epoch, job)?;
                    if action == Action::Conflict {
                        let old = storage::read(&job.dir, path)?;
                        let hash = storage::digest(&old);
                        if Some(&hash) != here {
                            return Err("本机文件已更改，已停止覆盖".into());
                        }
                        let (stem, ext) = storage::split_name(path);
                        let copy = format!("{stem} (冲突-{}){ext}", &hash[..10]);
                        // Preserve a verified copy first, including when resuming
                        // after a crash between these two conditional writes.
                        if !storage::read(&job.dir, &copy).is_ok_and(|saved| saved == old) {
                            storage::put(&job.dir, &copy, None, &old)?;
                        }
                        conflicts += 1;
                        self.notice(&format!("已保留本机冲突副本：{copy}"));
                    }
                    storage::put(&job.dir, path, here.map(String::as_str), &bytes)?;
                    changes += 1;
                    there.unwrap()
                }
            };
            base.insert(path.clone(), next.clone());
        }
        if base != original {
            let _guard = self.writes.lock().unwrap();
            self.check_job(epoch, job)?;
            save_json(&index_file, &base)?;
        }
        let mut message = if changes == 0 {
            "已同步".to_string()
        } else {
            format!("已同步 {changes} 项")
        };
        if conflicts > 0 {
            message.push_str(&format!("，保留 {conflicts} 份冲突副本"));
        }
        if skipped > 0 {
            message.push_str(&format!("，跳过 {skipped} 项"));
        }
        Ok(message)
    }
}

#[test]
fn decisions_do_not_depend_on_timestamps() {
    let (a, b, c) = ("a".to_owned(), "b".to_owned(), "c".to_owned());
    let (a, b, c) = (Some(&a), Some(&b), Some(&c));
    assert_eq!(decide(None, a, b, true), Action::Conflict);
    assert_eq!(decide(a, b, c, false), Action::Conflict);
    assert_eq!(decide(a, b, a, true), Action::Push);
    assert_eq!(decide(a, b, a, false), Action::Keep);
    assert_eq!(decide(a, a, b, true), Action::Pull);
    assert_eq!(decide(a, a, None, false), Action::Keep);
    assert_eq!(decide(a, None, b, true), Action::Pull);
}
