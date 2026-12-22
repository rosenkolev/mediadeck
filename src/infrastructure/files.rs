//! JSON files in the data folder, written atomically.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// `Ok(None)`: no file yet. A file that is not valid JSON is kept as `<name>.bad-<time>` and
/// treated as missing, so it is never overwritten.
pub fn load<T: DeserializeOwned>(path: &Path) -> std::io::Result<Option<T>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    match serde_json::from_str(&text) {
        Ok(v) => Ok(Some(v)),
        Err(e) => {
            let bad = path.with_extension(format!("json.bad-{}", unix_secs()));
            log::error!("{} is invalid ({e}); kept as {}", path.display(), bad.display());
            let _ = std::fs::rename(path, bad);
            Ok(None)
        }
    }
}

/// Write a temporary file, flush it to disk, then rename it: a power cut leaves either the
/// old or the new file, never an empty one. Owner-only, the config holds passwords.
pub fn save<T: Serialize>(path: &Path, value: &T) -> bool {
    match serde_json::to_string_pretty(value) {
        Ok(text) => write_text(path, &text),
        Err(e) => {
            log::warn!("cannot save {}: {e}", path.display());
            false
        }
    }
}

/// Blocking file I/O: callers on the runtime thread use `spawn_blocking`. Each write has its
/// own temporary file, so two writers of one file never mix their contents.
pub fn write_text(path: &Path, text: &str) -> bool {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp{n}"));
    let res = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = path.parent().and_then(|d| std::fs::File::open(d).ok()) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if let Err(e) = &res {
        log::warn!("cannot save {}: {e}", path.display());
        let _ = std::fs::remove_file(&tmp);
    }
    res.is_ok()
}

fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
