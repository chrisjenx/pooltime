//! PATH shims standing in for system tools in tests that run the binary.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Stateful `launchctl` and `systemctl` shims in `root/shims`: they append their arguments to
/// `root/calls.log` and track "loaded"/"active" in `root/loaded`, like the real tools'
/// observable behaviour, reporting a loaded service as running. Returns the shim dir and the log.
pub fn service_shims(root: &Path) -> (PathBuf, PathBuf) {
    let dir = root.join("shims");
    fs::create_dir_all(&dir).unwrap();
    let log = root.join("calls.log");
    let state = root.join("loaded");
    let scripts = [
        (
            "launchctl",
            r#"case "$1" in
  bootstrap) touch "$STATE" ;;
  bootout) if [ -f "$STATE" ]; then rm "$STATE"; else echo "Could not find service" >&2; exit 113; fi ;;
  print) if [ -f "$STATE" ]; then echo "	state = running"; else exit 113; fi ;;
esac
exit 0"#,
        ),
        (
            "systemctl",
            r#"case "$2" in
  enable) touch "$STATE" ;;
  disable) rm -f "$STATE" ;;
  is-active|status) if [ -f "$STATE" ]; then echo active; else echo inactive; exit 3; fi ;;
esac
exit 0"#,
        ),
    ];
    for (tool, body) in scripts {
        let script = dir.join(tool);
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nSTATE=\"{}\"\necho \"{tool} $*\" >> \"{}\"\n{body}\n",
                state.display(),
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    (dir, log)
}
