//! Paths on the wire are always relative to a locally picked directory.
//! Never interpret a remote string as a native path or a shell command.
use super::Result;
use crate::{files, workspace::guard};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Instant, SystemTime},
};

pub const LIMIT: usize = 16 << 20;
const MAX_ENTRIES: usize = 10_000;

#[derive(Serialize, Deserialize, Debug)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    pub size: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub struct Manifest {
    pub files: BTreeMap<String, String>,
    pub skipped: usize,
}

pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn name(value: &str) -> Result<()> {
    guard::validate_name(value)?;
    if value.starts_with('.')
        || value.len() > 240
        || value.contains([
            '\u{202e}', '\u{202d}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ])
    {
        return Err("无效或隐藏的文件名".into());
    }
    Ok(())
}

// Synced trees may be writable by another computer. Restrict them to
// document/data formats. In particular, never install scripts or shortcuts.
fn document(filename: &str) -> bool {
    let Some((_, ext)) = filename.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "txt"
            | "md"
            | "markdown"
            | "mdown"
            | "mkd"
            | "log"
            | "csv"
            | "tsv"
            | "json"
            | "jsonl"
            | "yaml"
            | "yml"
            | "toml"
            | "xml"
            | "rst"
            | "tex"
            | "rtf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "odt"
            | "ods"
            | "pdf"
            | "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "bmp"
            | "webp"
            | "avif"
            | "svg"
            | "ico"
            | "heic"
    )
}

pub fn validate(relative: &str, is_file: bool) -> Result<()> {
    if relative.len() > 1024 || relative.split('/').count() > 32 {
        return Err("文件路径过长".into());
    }
    for part in relative.split('/') {
        name(part)?;
    }
    if is_file && !document(relative.rsplit('/').next().unwrap_or_default()) {
        return Err("该文件类型不支持目录同步".into());
    }
    Ok(())
}

pub fn root(path: &Path) -> Result<PathBuf> {
    if !path.is_absolute() || !path.is_dir() || path.parent().is_none() {
        return Err("请选择本地子文件夹".into());
    }
    #[cfg(windows)]
    if crate::display::display_path(path).starts_with(r"\\") {
        return Err("请选择本地目录".into());
    }
    Ok(guard::validate_under_root(path, path)?)
}

fn child(base: &Path, relative: &str, create: bool) -> Result<PathBuf> {
    validate(relative, false)?;
    let mut path = root(base)?;
    let mut components = relative.split('/').peekable();
    while let Some(part) = components.next() {
        path.push(part);
        if create && components.peek().is_some() && !path.try_exists()? {
            guard::validate_under_root(base, &path)?;
            fs::create_dir(&path)?;
        }
        let checked = guard::validate_under_root(base, &path)?;
        if path != checked {
            return Err("文件路径已变化或存在别名".into());
        }
    }
    Ok(path)
}

pub fn read(base: &Path, relative: &str) -> Result<Vec<u8>> {
    validate(relative, true)?;
    let path = child(base, relative, false)?;
    Ok(files::read_disk(&path)?.0)
}

pub fn put(base: &Path, relative: &str, expected: Option<&str>, bytes: &[u8]) -> Result<()> {
    validate(relative, true)?;
    if bytes.len() > LIMIT {
        return Err("文件超过 16 MiB".into());
    }
    let path = child(base, relative, true)?;
    let version = files::disk_version(&path)?;
    if version.as_deref().and_then(|v| v.split(':').next()) != expected {
        return Err(format!("同步期间文件已更改，稍后重试：{relative}").into());
    }
    files::atomic::write_conversion_checked(&path, bytes, version.as_deref(), || {
        if child(base, relative, false).ok().as_ref() != Some(&path) {
            return files::fail("scope", "写入前目录发生了变化");
        }
        Ok(())
    })?;
    Ok(())
}

// Incoming files and manual downloads are independent local copies. They are
// never used as an arbitrary destination for a peer, nor opened automatically.
pub fn receive(inbox: &Path, filename: &str, bytes: &[u8]) -> Result<String> {
    name(filename)?;
    if bytes.len() > LIMIT {
        return Err("文件超过 16 MiB".into());
    }
    fs::create_dir_all(inbox)?;
    let (stem, ext) = split_name(filename);
    for i in 0..1000 {
        let candidate = if i == 0 {
            filename.to_string()
        } else {
            format!("{stem} ({i}){ext}")
        };
        let path = child(inbox, &candidate, false)?;
        if path.try_exists()? {
            continue;
        }
        files::atomic::write_checked(&path, bytes, None)?;
        return Ok(candidate);
    }
    Err("同名文件过多，请先整理接收目录".into())
}

pub fn received(inbox: &Path, filename: &str) -> Result<PathBuf> {
    name(filename)?;
    let path = child(inbox, filename, false)?;
    if !path.is_file() {
        return Err("文件已移动或删除".into());
    }
    Ok(path)
}

pub fn split_name(filename: &str) -> (&str, &str) {
    filename.split_at(filename.rfind('.').unwrap_or(filename.len()))
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_symlink() || (meta.is_file() && meta.nlink() != 1)
    }
}

fn entries(dir: &Path, skipped: &mut usize) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let Ok(filename) = item.file_name().into_string() else {
            *skipped += 1;
            continue;
        };
        if filename.starts_with('.') {
            continue;
        }
        let meta = fs::symlink_metadata(item.path())?;
        if linked(&meta)
            || name(&filename).is_err()
            || (!meta.is_dir()
                && (!meta.is_file() || !document(&filename) || meta.len() > LIMIT as u64))
        {
            *skipped += 1;
            continue;
        }
        if entries.len() >= MAX_ENTRIES {
            return Err("目录过大，请选择子目录".into());
        }
        entries.push(Entry {
            name: filename,
            folder: meta.is_dir(),
            size: meta.len(),
        });
    }
    entries.sort_by(|a, b| b.folder.cmp(&a.folder).then(a.name.cmp(&b.name)));
    Ok(entries)
}

pub fn list(base: &Path, relative: &str) -> Result<Vec<Entry>> {
    let dir = if relative.is_empty() {
        root(base)?
    } else {
        child(base, relative, false)?
    };
    entries(&dir, &mut 0)
}

struct Cached {
    size: u64,
    modified: SystemTime,
    at: Instant,
    hash: String,
}

#[derive(Default)]
pub struct Index(Mutex<HashMap<PathBuf, Cached>>);

impl Index {
    fn hash(&self, path: &Path) -> Result<String> {
        let meta = fs::symlink_metadata(path)?;
        let modified = meta.modified()?;
        if let Some(hit) = self.0.lock().unwrap().get(path) {
            if hit.size == meta.len()
                && hit.modified == modified
                && hit.at.elapsed().as_secs() < 120
            {
                return Ok(hit.hash.clone());
            }
        }
        let (_, version, _) = files::read_disk(path)?;
        let hash = version.split(':').next().unwrap().to_string();
        let mut cache = self.0.lock().unwrap();
        if cache.len() >= MAX_ENTRIES * 4 {
            cache.clear();
        }
        cache.insert(
            path.to_owned(),
            Cached {
                size: meta.len(),
                modified,
                at: Instant::now(),
                hash: hash.clone(),
            },
        );
        Ok(hash)
    }

    pub fn scan(&self, base: &Path) -> Result<Manifest> {
        let base = root(base)?;
        let mut pending = vec![(base.clone(), String::new())];
        let mut result = Manifest::default();
        let mut count = 0;
        while let Some((dir, prefix)) = pending.pop() {
            guard::validate_under_root(&base, &dir)?;
            for item in entries(&dir, &mut result.skipped)? {
                count += 1;
                if count > MAX_ENTRIES {
                    return Err("同步目录超过 10000 项，请选择子目录".into());
                }
                let relative = format!("{prefix}{}", item.name);
                if validate(&relative, !item.folder).is_err() {
                    result.skipped += 1;
                    continue;
                }
                let path = dir.join(item.name);
                if item.folder {
                    pending.push((path, format!("{relative}/")));
                } else {
                    let hash = self.hash(&path)?;
                    result.files.insert(relative, hash);
                }
            }
        }
        Ok(result)
    }
}
