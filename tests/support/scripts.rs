//! Executable scripts for tests that start them by path or name. Shared by the integration tests
//! and the library's unit tests (`crate::test_scripts`).
//!
//! macOS checks every new executable file before its first start, one at a time for the whole
//! machine: a script a test just wrote took 0.6 s to start, up to 1.5 s with other tests running,
//! and anything else new on that Mac waited behind it. So what is started here is always the same
//! file, a launcher checked once and hard-linked wherever a script is needed. It reads the
//! script's text from `<path>.body` beside it.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Make `path` a script with this `text`, whose first line is `#!/bin/sh` or `#!/bin/bash`. For one
/// started where it is: copied, packed or started through a symlink it would lack its text.
pub fn script(path: &Path, text: impl AsRef<str>) {
    let text = text.as_ref();
    let shell = text.lines().next().and_then(|l| l.strip_prefix("#!"));
    launcher(path, shell.expect("a #! line"));
    let mut body = path.as_os_str().to_owned();
    body.push(".body");
    std::fs::write(body, text).unwrap();
}

/// Link the launcher for `shell` to `path`, replacing what is there.
pub fn launcher(path: &Path, shell: &str) {
    let _ = std::fs::remove_file(path);
    let from = shared(shell);
    // Another file system than the temporary folder's: a copy does.
    if std::fs::hard_link(&from, path).is_err() {
        std::fs::copy(&from, path).unwrap();
    }
}

/// The launcher every test of this user links to, made if it is missing or not as it should be (a
/// test wrote to a link of it, or changed its mode).
fn shared(shell: &str) -> PathBuf {
    assert!(["/bin/sh", "/bin/bash"].contains(&shell), "{shell}");
    let text = format!("#!{shell}\n. \"$0.body\"\n");
    let name = shell.trim_start_matches("/bin/");
    // SAFETY: getuid has no preconditions and never fails.
    let uid = unsafe { libc::getuid() };
    let at = std::env::temp_dir().join(format!("pooltime-test-launcher-{uid}-{name}"));
    let good = std::fs::read_to_string(&at).is_ok_and(|t| t == text)
        && std::fs::metadata(&at).is_ok_and(|m| m.permissions().mode() & 0o777 == 0o555);
    if !good {
        let mut new = tempfile::NamedTempFile::new_in(std::env::temp_dir()).unwrap();
        new.write_all(text.as_bytes()).unwrap();
        let mode = std::fs::Permissions::from_mode(0o555);
        new.as_file().set_permissions(mode).unwrap();
        // Closed before it is renamed: a file open for writing can't be started on Linux.
        new.into_temp_path().persist(&at).unwrap();
    }
    at
}
