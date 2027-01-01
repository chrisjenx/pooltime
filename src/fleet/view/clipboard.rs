//! Images from the clipboard for Ctrl+V, as Claude Code reads them: AppleScript on macOS,
//! `wl-paste` or `xclip` on Linux. Saved as a PNG in a private folder for the prompt to send.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use base64::Engine;

use crate::fleet::proto::PastedImage;

/// Largest image sent (the agent takes up to the same).
pub const MAX_IMAGE: u64 = 25 << 20;

/// Where clipboard images are saved.
pub fn dir() -> PathBuf {
    std::env::temp_dir().join("pooltime-view-images")
}

/// The clipboard's image saved as a PNG under `dir`, or `None` when it holds no image (or it
/// can't be read here).
pub fn read_image(dir: &Path) -> Option<PathBuf> {
    // Shared /tmp on Linux: only a folder that is ours alone, so nobody can read or swap images.
    if !crate::fsutil::ensure_private_dir(dir) {
        return None;
    }
    let path = dir.join(format!("{}.png", crate::util::random_hex(8)));
    let ok = if cfg!(target_os = "macos") {
        let script = format!(
            "set d to (the clipboard as «class PNGf»)\n\
             set f to open for access (POSIX file \"{}\") with write permission\n\
             write d to f\nclose access f",
            path.display()
        );
        quiet(Command::new("osascript").args(["-e", &script]))
    } else {
        save_stdout(&["wl-paste", "--no-newline", "--type", "image/png"], &path)
            || save_stdout(
                &["xclip", "-selection", "clipboard", "-t", "image/png", "-o"],
                &path,
            )
    };
    let png = std::fs::read(&path)
        .ok()
        .filter(|b| b.starts_with(b"\x89PNG"));
    if ok && png.is_some() {
        Some(path)
    } else {
        let _ = std::fs::remove_file(&path);
        None
    }
}

/// Put `text` on the clipboard of the computer the terminal is on: true when it is there, false when
/// the terminal was asked, which doesn't say whether it did.
pub fn copy(text: &str) -> Option<bool> {
    use std::io::Write;
    // Over ssh this machine's own clipboard is not the owner's: their terminal takes it (OSC 52).
    let here = std::env::var_os("SSH_CONNECTION").is_none();
    let tools: &[&[&str]] = match cfg!(target_os = "macos") {
        true => &[&["pbcopy"]],
        false => &[&["wl-copy"], &["xclip", "-selection", "clipboard"]],
    };
    if here && tools.iter().any(|argv| pipe(argv, text)) {
        return Some(true);
    }
    let data = base64::engine::general_purpose::STANDARD.encode(text);
    let mut out = std::io::stdout();
    let asked = write!(out, "\x1b]52;c;{data}\x1b\\").and_then(|()| out.flush());
    asked.is_ok().then_some(false)
}

fn pipe(argv: &[&str], text: &str) -> bool {
    use std::io::Write;
    let mut cmd = Command::new(argv[0]);
    cmd.args(&argv[1..]).stdin(Stdio::piped());
    let child = cmd.stdout(Stdio::null()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let wrote = child.stdin.take().map(|mut i| i.write_all(text.as_bytes()));
    child.wait().is_ok_and(|s| s.success()) && matches!(wrote, Some(Ok(())))
}

fn quiet(cmd: &mut Command) -> bool {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn save_stdout(argv: &[&str], path: &Path) -> bool {
    let Ok(out) = Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    out.status.success() && !out.stdout.is_empty() && std::fs::write(path, &out.stdout).is_ok()
}

/// That pasted image `id` is there and not too large to send; its type.
pub fn check(id: u32, path: &Path) -> anyhow::Result<String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| anyhow::anyhow!("image #{id} ({}): {e}", path.display()))?;
    if meta.len() > MAX_IMAGE {
        anyhow::bail!("image #{id} is over {} MB", MAX_IMAGE >> 20);
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("png");
    Ok(ext.to_ascii_lowercase())
}

/// The pasted images to send with a prompt or reply.
pub fn load(images: &[(u32, PathBuf)]) -> anyhow::Result<Vec<PastedImage>> {
    images
        .iter()
        .map(|(id, path)| {
            let ext = check(*id, path)?;
            let bytes = std::fs::read(path)?;
            Ok(PastedImage {
                id: *id,
                ext,
                data: base64::engine::general_purpose::STANDARD.encode(bytes),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_load_with_their_type_and_bytes() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.JPG");
        std::fs::write(&p, b"jpeg").unwrap();
        let got = load(&[(3, p)]).unwrap();
        assert_eq!(got[0].id, 3);
        assert_eq!(got[0].ext, "jpg");
        assert_eq!(got[0].data, "anBlZw==");
        assert!(load(&[(1, t.path().join("gone.png"))]).is_err());
    }
}
