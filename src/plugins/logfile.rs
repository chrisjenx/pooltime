//! `logs/plugin-<name>.log`: the plugin's stderr, its `log` notifications and the host's notes
//! about it, one timestamped and masked line each, rotated at 5 MiB keeping one `.1`.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use super::secrets::mask;

pub const MAX_BYTES: u64 = 5 << 20;

pub struct PluginLog {
    path: PathBuf,
    max: u64,
    /// Also print each line to stderr (`pooltime plugin run`).
    echo: bool,
    file: Mutex<Option<File>>,
}

impl PluginLog {
    pub fn new(path: PathBuf, echo: bool) -> PluginLog {
        Self::with_limit(path, echo, MAX_BYTES)
    }

    pub fn with_limit(path: PathBuf, echo: bool, max: u64) -> PluginLog {
        PluginLog {
            path,
            max,
            echo,
            file: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn open(&self) -> std::io::Result<File> {
        if let Some(dir) = self.path.parent() {
            crate::fsutil::create_private_dir(dir)?;
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&self.path)
    }

    /// Append `message` (masked; one line per line of it) tagged `tag` (`stderr`, `host`, or the
    /// plugin's log level).
    pub fn write(&self, tag: &str, message: &str) {
        let ts = OffsetDateTime::now_utc()
            .replace_nanosecond(0)
            .ok()
            .and_then(|t| t.format(&Rfc3339).ok())
            .unwrap_or_default();
        let mut text = String::new();
        for line in message.lines().filter(|l| !l.trim().is_empty()) {
            text.push_str(&format!("{ts} {tag}: {}\n", mask(line.trim_end())));
        }
        if text.is_empty() {
            return;
        }
        if self.echo {
            eprint!("{text}");
        }
        let mut slot = self.file.lock().unwrap_or_else(|e| e.into_inner());
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size > 0 && size + text.len() as u64 > self.max {
            *slot = None;
            let mut old = self.path.clone().into_os_string();
            old.push(".1");
            let _ = std::fs::rename(&self.path, old);
        }
        if slot.is_none() || !self.path.exists() {
            *slot = self.open().ok();
        }
        if let Some(f) = slot.as_mut() {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_timestamped_masked_and_rotated() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("logs/plugin-x.log");
        let log = PluginLog::with_limit(path.clone(), false, 200);
        log.write("stderr", "posting with xoxb-FAKE-1\n\nsecond line");
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[0].ends_with(" stderr: posting with xoxb-***"),
            "{text}"
        );
        assert!(lines[0].starts_with("20"), "{text}");
        assert!(!text.contains("FAKE"));
        for i in 0..10 {
            log.write("host", &format!("note {i}"));
        }
        let rotated = std::fs::read_to_string(d.path().join("logs/plugin-x.log.1")).unwrap();
        assert!(!rotated.is_empty());
        let current = std::fs::read_to_string(&path).unwrap();
        assert!(current.len() <= 200, "{}", current.len());
        assert!(current.contains("note 9"));
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
