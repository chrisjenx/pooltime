//! Images pasted into a new session's prompt or a reply in a view. They travel with the
//! command; the agent saves each one on this machine and points the text at it the way Claude
//! Code does for a pasted image: `[Image: source: <path>]` after the text, one per image.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use base64::Engine;

use crate::fleet::proto::PastedImage;

/// Largest image taken (a full-screen Retina screenshot is a few MB).
pub const MAX_IMAGE: usize = 25 << 20;
const EXTS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp"];

/// Where pasted images are kept: a private folder in the temp dir, which the system clears.
pub fn dir() -> PathBuf {
    std::env::temp_dir().join("pooltime-images")
}

/// `text` with a `[Image: source: <path>]` for each image, saved under `dir`.
pub fn attach(dir: &Path, text: &str, images: &[PastedImage]) -> anyhow::Result<String> {
    if images.is_empty() {
        return Ok(text.to_owned());
    }
    make_private(dir)?;
    let mut out = text.trim_end().to_owned();
    for img in images {
        let ext = img.ext.to_ascii_lowercase();
        if !EXTS.contains(&ext.as_str()) {
            bail!(
                "image #{} is a .{ext}; only png, jpg, gif and webp are taken",
                img.id
            );
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(img.data.as_bytes())
            .with_context(|| format!("image #{} is not base64", img.id))?;
        if bytes.len() > MAX_IMAGE {
            bail!("image #{} is over {} MB", img.id, MAX_IMAGE >> 20);
        }
        let name = format!(
            "{}-{}.{ext}",
            hex::encode(rand::random::<[u8; 8]>()),
            img.id
        );
        let path = dir.join(name);
        crate::fsutil::atomic_write(&path, &bytes, 0o600)
            .with_context(|| format!("save image #{}", img.id))?;
        out.push_str(&format!(" [Image: source: {}]", path.display()));
    }
    Ok(out)
}

fn make_private(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let _ = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir);
    let meta =
        std::fs::symlink_metadata(dir).with_context(|| format!("create {}", dir.display()))?;
    // SAFETY: getuid has no preconditions and cannot fail.
    let uid = unsafe { libc::getuid() };
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        bail!("{} is not a private folder of this user", dir.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(id: u32, ext: &str, bytes: &[u8]) -> PastedImage {
        PastedImage {
            id,
            ext: ext.into(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }
    }

    #[test]
    fn each_image_is_saved_and_pointed_at() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("img");
        let out = attach(
            &dir,
            "[Image #1] what is this? [Image #2]\n",
            &[img(1, "png", b"one"), img(2, "JPG", b"two")],
        )
        .unwrap();
        assert!(
            out.starts_with("[Image #1] what is this? [Image #2] [Image: source: "),
            "{out}"
        );
        let paths: Vec<&str> = out
            .split("[Image: source: ")
            .skip(1)
            .map(|p| p.trim_end_matches([']', ' ']))
            .collect();
        assert_eq!(paths.len(), 2);
        assert_eq!(std::fs::read(paths[0]).unwrap(), b"one");
        assert!(paths[1].ends_with("-2.jpg"));
        assert_eq!(std::fs::read(paths[1]).unwrap(), b"two");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(attach(&dir, "plain", &[]).unwrap(), "plain");
    }

    #[test]
    fn bad_images_are_refused() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("img");
        assert!(attach(&dir, "x", &[img(1, "sh", b"echo")]).is_err());
        let mut bad = img(1, "png", b"x");
        bad.data = "not base64!".into();
        assert!(attach(&dir, "x", &[bad]).is_err());
        let link = t.path().join("link");
        std::os::unix::fs::symlink(t.path(), &link).unwrap();
        assert!(
            attach(&link, "x", &[img(1, "png", b"x")]).is_err(),
            "a symlinked folder"
        );
    }
}
