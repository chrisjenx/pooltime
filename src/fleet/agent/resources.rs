//! Cheap machine facts (disk, memory) and the expensive one (directory sizes, run off the async
//! threads).

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::OnceLock;

/// `(free, total)` bytes of the volume holding `path`; free is what an unprivileged user can
/// still write.
pub fn disk_usage(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    platform_disk_usage(&c)
}

// macOS' statvfs block counts are 32-bit and wrap on large volumes; statfs' are 64-bit.
#[cfg(target_os = "macos")]
fn platform_disk_usage(path: &std::ffi::CStr) -> Option<(u64, u64)> {
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `st` is a valid out-pointer.
    if unsafe { libc::statfs(path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let bsize = u64::from(st.f_bsize);
    Some((
        st.f_bavail.saturating_mul(bsize),
        st.f_blocks.saturating_mul(bsize),
    ))
}

#[cfg(not(target_os = "macos"))]
fn platform_disk_usage(path: &std::ffi::CStr) -> Option<(u64, u64)> {
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and `st` is a valid out-pointer.
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let frsize = st.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    Some((
        (st.f_bavail as u64).saturating_mul(frsize),
        (st.f_blocks as u64).saturating_mul(frsize),
    ))
}

/// Physical memory; read once.
pub fn mem_total() -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(platform_mem_total)
}

#[cfg(target_os = "macos")]
fn platform_mem_total() -> Option<u64> {
    let mut value: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    // SAFETY: the name is NUL-terminated; `value`/`len` describe a writable u64.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            (&mut value as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && value > 0).then_some(value)
}

#[cfg(not(target_os = "macos"))]
fn platform_mem_total() -> Option<u64> {
    parse_mem_total(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// `MemTotal:  16000000 kB` → bytes.
pub fn parse_mem_total(meminfo: &str) -> Option<u64> {
    let kb: u64 = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemTotal:"))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    (kb > 0).then(|| kb * 1024)
}

/// Disk space used under `path` like `du`: allocated blocks, symlinks not followed, hard links
/// counted once, unreadable entries skipped. Blocking and slow on big trees.
pub fn dir_size(path: &Path) -> u64 {
    let mut seen = HashSet::new();
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(p) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.nlink() > 1 && !meta.is_dir() && !seen.insert((meta.dev(), meta.ino())) {
            continue;
        }
        total = total.saturating_add(meta.blocks().saturating_mul(512));
        if meta.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
        }
    }
    total
}

/// `1536 MiB` → `1.5 GB` (binary units, short labels).
pub fn human_bytes(b: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut unit = 0;
    while v >= 1024.0 && unit < UNITS.len() - 1 {
        v /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_and_memory_are_known_here() {
        let (free, total) = disk_usage(Path::new("/")).unwrap();
        assert!(total > 0 && free <= total);
        assert!(mem_total().unwrap() > 0);
        assert_eq!(disk_usage(Path::new("/nonexistent/zz")), None);
    }

    #[test]
    fn meminfo_total() {
        assert_eq!(
            parse_mem_total("MemTotal:       16000000 kB\nMemFree: 1 kB\n"),
            Some(16_000_000 * 1024)
        );
        assert_eq!(parse_mem_total("MemFree: 1 kB"), None);
    }

    #[test]
    fn size_counts_files_once_and_does_not_follow_links() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("big"), vec![1u8; 1 << 20]).unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/a"), vec![1u8; 64 << 10]).unwrap();
        std::fs::hard_link(dir.path().join("sub/a"), dir.path().join("a2")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        let size = dir_size(dir.path());
        assert!(size >= 64 << 10, "{size}");
        assert!(size < 1 << 20, "followed a symlink: {size}");
        assert!(size < 128 << 10, "counted the hard link twice: {size}");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(1536 << 20), "1.5 GB");
    }
}
