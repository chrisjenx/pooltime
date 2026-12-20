//! `fleet_show_app` for the iOS Simulator: on the sending machine, check that a `.app` bundle is
//! built for the simulator and zip it ([`simulator_build`], [`zip_bundle`]); on the target, check
//! the zip's entries ([`check_archive`]), unpack it under the agent's own name ([`unpack`]), then
//! install it into a booted simulator (booting one when none is) and launch it ([`show`]).
//!
//! Every Xcode tool is run with an argv, never through a shell, with a time limit (its process
//! group is killed past it), through [`super::android`]'s runner. The bundle id and the device's
//! UDID are checked before they are passed on ([`valid_bundle_id`], [`valid_udid`]).

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub use super::android::Timing;
use super::android::{last_words, run, run_quiet, run_watched};
use crate::fleet::proto::ShowAppOutcome;

/// What a target without a working `xcrun simctl` says.
pub const XCODE_NEEDED: &str = "this machine can't run the iOS Simulator: it needs Xcode and its iOS Simulator runtime (install Xcode, then the iOS platform in Xcode's Settings > Components; if Xcode is installed, `sudo xcode-select -s /Applications/Xcode.app`)";

/// The most entries an app (its archive, its folder) may hold.
const MAX_ENTRIES: usize = 100_000;

/// The most an app may hold once unpacked (its files' sizes added up): what its archive's
/// directory says, what `ditto` writes, and what the sender zips.
pub const UNPACKED_MAX: u64 = 2 << 30;

/// How many links a link inside an app's archive may go through.
const MAX_HOPS: usize = 40;

/// The longest link target an app's archive may hold.
const MAX_LINK: u64 = 4096;

/// The tools this runs (macOS's own, outside tests).
#[derive(Clone, Debug)]
pub struct Tools {
    pub xcrun: PathBuf,
    pub plutil: PathBuf,
    pub ditto: PathBuf,
    pub open: PathBuf,
}

impl Tools {
    /// macOS's `/usr/bin` tools.
    pub fn system() -> Tools {
        Tools {
            xcrun: "/usr/bin/xcrun".into(),
            plutil: "/usr/bin/plutil".into(),
            ditto: "/usr/bin/ditto".into(),
            open: "/usr/bin/open".into(),
        }
    }
}

/// A bundle id as `simctl launch` takes it: letters, digits, `.` and `-`, dot-separated parts
/// that aren't empty, not starting with `-` (it is an argument).
pub fn valid_bundle_id(id: &str) -> bool {
    (1..=255).contains(&id.len())
        && !id.starts_with('-')
        && id.split('.').all(|p| !p.is_empty())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
}

/// A simulator's UDID: hex digits and `-`, not starting with `-`.
pub fn valid_udid(u: &str) -> bool {
    (1..=64).contains(&u.len())
        && !u.starts_with('-')
        && u.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
}

/// An available iOS simulator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub udid: String,
    pub name: String,
    pub booted: bool,
    /// Its runtime's iOS version (`[18, 2]`).
    pub runtime: Vec<u64>,
    /// Whether it is an iPhone: its `deviceTypeIdentifier` says so (a renamed iPhone still is),
    /// or, with none, its name starts with `iPhone`.
    pub iphone: bool,
    /// Its model's number (`iPhone-18-Pro` → 18), from the device type, else the name.
    pub model: Option<u64>,
}

/// The available iOS simulators in `xcrun simctl list devices available --json`'s answer, in its
/// order.
pub fn devices(json: &str) -> Result<Vec<Device>, String> {
    let bad = || "couldn't read the answer of `xcrun simctl list devices`".to_owned();
    let v: serde_json::Value = serde_json::from_str(json).map_err(|_| bad())?;
    let by_runtime = v["devices"].as_object().ok_or_else(bad)?;
    let mut out = Vec::new();
    for (runtime, list) in by_runtime {
        let Some((_, version)) = runtime.split_once("SimRuntime.iOS-") else {
            continue;
        };
        let runtime: Vec<u64> = version.split('-').filter_map(|n| n.parse().ok()).collect();
        for d in list.as_array().into_iter().flatten() {
            if d["isAvailable"].as_bool() == Some(false) {
                continue;
            }
            let (Some(udid), Some(name)) = (d["udid"].as_str(), d["name"].as_str()) else {
                continue;
            };
            let first_number = |s: &str| -> Option<u64> {
                s.split(|ch: char| !ch.is_ascii_digit())
                    .find_map(|n| n.parse().ok())
            };
            let kind = d["deviceTypeIdentifier"]
                .as_str()
                .and_then(|t| t.split_once("SimDeviceType."))
                .map(|(_, k)| k);
            let (iphone, model) = match kind {
                Some(k) => (
                    k.starts_with("iPhone"),
                    first_number(k).or_else(|| first_number(name)),
                ),
                None => (name.starts_with("iPhone"), first_number(name)),
            };
            out.push(Device {
                udid: udid.to_owned(),
                name: name.to_owned(),
                booted: d["state"].as_str() == Some("Booted"),
                runtime: runtime.clone(),
                iphone,
                model,
            });
        }
    }
    Ok(out)
}

/// The simulator to show an app in, and whether it must be booted first: a booted one that
/// `configured` names (`[actions] ios_device`, a name or UDID), else a booted iPhone, else the one
/// `configured` names (the newest runtime's), else the newest iPhone.
pub fn choose(devices: &[Device], configured: &str) -> Result<(Device, bool), String> {
    let c = configured.trim();
    let named = |d: &&Device| !c.is_empty() && (d.udid.eq_ignore_ascii_case(c) || d.name == c);
    let iphone = |d: &&Device| d.iphone;
    let booted = devices
        .iter()
        .filter(|d| d.booted)
        .find(named)
        .or_else(|| devices.iter().filter(|d| d.booted).find(iphone));
    if let Some(d) = booted {
        return Ok((d.clone(), false));
    }
    let mut best: Option<&Device> = None;
    for d in devices
        .iter()
        .filter(|d| if c.is_empty() { iphone(d) } else { named(d) })
    {
        let newer = best.is_none_or(|b| (&d.runtime, d.model) > (&b.runtime, b.model));
        if newer {
            best = Some(d);
        }
    }
    match best {
        Some(d) => Ok((d.clone(), true)),
        None if !c.is_empty() => Err(format!(
            "[actions] ios_device names {c}, which `xcrun simctl list devices available` doesn't list; name an available iOS simulator (or its UDID)"
        )),
        None => Err(
            "no iPhone simulator is set up on this machine; add one in Xcode (Window > Devices and Simulators), with an iOS Simulator runtime installed".into(),
        ),
    }
}

/// The name of the one `.app` the zip at `zip` holds, once every entry is checked:
///
/// - a plain relative path (no `/` start, `..`, `.`, `\` or control characters) under that
///   `.app` folder, never inside an entry that is a link;
/// - a file, folder or link, not encrypted; every link, followed through the archive's other
///   links, ending inside the app;
/// - its local header (what `ditto` unpacks by) agreeing with the directory read here: name,
///   method, flags, and sizes (or none, with a data descriptor);
/// - at most [`MAX_ENTRIES`] entries, unpacking to at most [`UNPACKED_MAX`] bytes by the
///   directory (a data descriptor may lie, so [`unpack`] caps what is written too).
///
/// Errors start `the app's archive`.
pub fn check_archive(zip: &Path) -> Result<String, String> {
    check_archive_capped(zip, UNPACKED_MAX, MAX_ENTRIES)
}

fn check_archive_capped(zip: &Path, max_bytes: u64, max_entries: usize) -> Result<String, String> {
    let bad = |why: &str| format!("the app's archive {why}; not installed");
    let mut f = std::fs::File::open(zip).map_err(|e| bad(&format!("can't be read ({e})")))?;
    let len = f.metadata().map_err(|_| bad("can't be read"))?.len();
    if len < 22 {
        return Err(bad("is not a zip"));
    }
    let tail_len = len.min(22 + 0xFFFF);
    let mut tail = vec![0; tail_len as usize];
    f.seek(SeekFrom::Start(len - tail_len))
        .and_then(|_| f.read_exact(&mut tail))
        .map_err(|_| bad("can't be read"))?;
    let eocd = (0..=tail.len() - 22)
        .rev()
        .find(|&i| {
            le32(&tail, i) == Some(0x06054b50)
                && le16(&tail, i + 20).is_some_and(|c| i + 22 + c as usize == tail.len())
        })
        .ok_or_else(|| bad("is not a zip"))?;
    let field16 = |o: usize| le16(&tail, eocd + o).unwrap_or(0);
    let field32 = |o: usize| le32(&tail, eocd + o).unwrap_or(0);
    let (total, cd_size, cd_off) = (field16(10), field32(12), field32(16));
    if total == 0xFFFF || cd_size == u32::MAX || cd_off == u32::MAX {
        return Err(bad("is in a form this machine doesn't read (zip64)"));
    }
    if u64::from(cd_off) + u64::from(cd_size) > len || cd_size > 64 << 20 {
        return Err(bad("is damaged"));
    }
    if total as usize > max_entries {
        return Err(bad("holds too many files"));
    }
    let mut cd = vec![0; cd_size as usize];
    f.seek(SeekFrom::Start(cd_off.into()))
        .and_then(|_| f.read_exact(&mut cd))
        .map_err(|_| bad("is damaged"))?;
    let mut top: Option<String> = None;
    let mut at = 0usize;
    let mut unpacked = 0u64;
    // Every entry's path (lowercase, as macOS's file system ignores case), and each link's target.
    let mut paths: Vec<Vec<String>> = Vec::new();
    let mut links: HashMap<String, String> = HashMap::new();
    for _ in 0..total {
        let field16 = |o: usize| le16(&cd, at + o).ok_or_else(|| bad("is damaged"));
        let field32 = |o: usize| le32(&cd, at + o).ok_or_else(|| bad("is damaged"));
        if field32(0)? != 0x02014b50 {
            return Err(bad("is damaged"));
        }
        let (made_by, flags, method) = (field16(4)?, field16(8)?, field16(10)?);
        let (csize, usize_) = (field32(20)?, field32(24)?);
        let (nlen, elen, clen) = (field16(28)? as usize, field16(30)?, field16(32)?);
        let (attr, local) = (field32(38)?, field32(42)?);
        let name = cd
            .get(at + 46..at + 46 + nlen)
            .ok_or_else(|| bad("is damaged"))?;
        at += 46 + nlen + elen as usize + clen as usize;
        if flags & 0x41 != 0 {
            return Err(bad("is encrypted"));
        }
        unpacked += u64::from(usize_);
        if unpacked > max_bytes {
            return Err(bad(&format!(
                "unpacks to more than {} MiB",
                max_bytes >> 20
            )));
        }
        let local_ok = local_agrees(&mut f, local.into(), name, flags, method, csize, usize_)
            .is_some_and(|end| end <= u64::from(cd_off));
        if !local_ok {
            return Err(bad("has local headers that disagree with its directory"));
        }
        let name = std::str::from_utf8(name).map_err(|_| bad("has a name that isn't UTF-8"))?;
        if name.starts_with('/') {
            return Err(bad("has an absolute path"));
        }
        let parts: Vec<&str> = name.trim_end_matches('/').split('/').collect();
        let plain = !name.is_empty()
            && !name.contains('\\')
            && !name.chars().any(char::is_control)
            && parts.iter().all(|p| !matches!(*p, "" | "." | ".."));
        if !plain {
            return Err(bad(
                "has a path that isn't plain (`..`, `.`, `\\` or empty parts)",
            ));
        }
        let mode = if made_by >> 8 == 3 { attr >> 16 } else { 0 };
        let kind = match mode & 0o170000 {
            0 if name.ends_with('/') => Kind::Dir,
            0 | 0o100000 => Kind::File,
            0o040000 => Kind::Dir,
            0o120000 => Kind::Link,
            _ => {
                return Err(bad(
                    "has an entry that is neither a file, a folder nor a link",
                ))
            }
        };
        let first = parts[0];
        let is_app = first.len() > 4
            && first.is_char_boundary(first.len() - 4)
            && first[first.len() - 4..].eq_ignore_ascii_case(".app");
        if !is_app || (parts.len() == 1 && kind != Kind::Dir) {
            return Err(bad("holds something other than one .app"));
        }
        match &top {
            Some(t) if t != first => return Err(bad("holds more than one app")),
            Some(_) => {}
            None => top = Some(first.to_owned()),
        }
        let lower: Vec<String> = parts.iter().map(|p| p.to_lowercase()).collect();
        if kind == Kind::Link {
            let target =
                link_target(&mut f, local.into(), method, csize.into()).map_err(|w| bad(&w))?;
            links.insert(lower.join("/"), target);
        }
        paths.push(lower);
    }
    let top = top.ok_or_else(|| bad("holds no .app"))?;
    for p in &paths {
        if (1..p.len()).any(|n| links.contains_key(&p[..n].join("/"))) {
            return Err(bad("has an entry inside a link"));
        }
    }
    for (link, target) in &links {
        let parts: Vec<String> = link.split('/').map(str::to_owned).collect();
        if !link_inside(&links, &parts, target) {
            return Err(bad("has a link out of the app"));
        }
    }
    Ok(top)
}

/// Whether the local header at `local` agrees with its directory entry (`name`, `flags`,
/// `method`, and the sizes, which a data descriptor may leave 0 there); where its data ends.
fn local_agrees(
    f: &mut std::fs::File,
    local: u64,
    name: &[u8],
    flags: u16,
    method: u16,
    csize: u32,
    usize_: u32,
) -> Option<u64> {
    let mut header = [0u8; 30];
    f.seek(SeekFrom::Start(local)).ok()?;
    f.read_exact(&mut header).ok()?;
    let (nlen, elen) = (le16(&header, 26)? as usize, le16(&header, 28)?);
    if le32(&header, 0)? != 0x04034b50
        || le16(&header, 6)? != flags
        || le16(&header, 8)? != method
        || nlen != name.len()
    {
        return None;
    }
    let (lcs, lus) = (le32(&header, 18)?, le32(&header, 22)?);
    let sizes = (lcs == csize && lus == usize_) || (flags & 8 != 0 && lcs == 0 && lus == 0);
    let mut local_name = vec![0; nlen];
    f.read_exact(&mut local_name).ok()?;
    (sizes && local_name == name)
        .then(|| local + 30 + nlen as u64 + u64::from(elen) + u64::from(csize))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Link,
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The target of the link entry whose local header is at `local`, its data `csize` bytes stored
/// with `method` (0 stored, 8 deflated).
fn link_target(
    f: &mut std::fs::File,
    local: u64,
    method: u16,
    csize: u64,
) -> Result<String, String> {
    let damaged = || "is damaged".to_owned();
    if csize > MAX_LINK {
        return Err("has a link too long".into());
    }
    let mut header = [0u8; 30];
    f.seek(SeekFrom::Start(local))
        .and_then(|_| f.read_exact(&mut header))
        .map_err(|_| damaged())?;
    if le32(&header, 0) != Some(0x04034b50) {
        return Err(damaged());
    }
    let skip =
        u64::from(le16(&header, 26).unwrap_or(0)) + u64::from(le16(&header, 28).unwrap_or(0));
    let mut data = vec![0; csize as usize];
    f.seek(SeekFrom::Start(local + 30 + skip))
        .and_then(|_| f.read_exact(&mut data))
        .map_err(|_| damaged())?;
    let target = match method {
        0 => data,
        8 => {
            let mut out = Vec::new();
            flate2::read::DeflateDecoder::new(&data[..])
                .take(MAX_LINK + 1)
                .read_to_end(&mut out)
                .map_err(|_| damaged())?;
            if out.len() as u64 > MAX_LINK {
                return Err("has a link too long".into());
            }
            out
        }
        _ => return Err("has a link stored in a way this machine doesn't read".into()),
    };
    String::from_utf8(target).map_err(|_| "has a link that isn't UTF-8".into())
}

/// Whether link `target`, at archive path `parts` (lowercase, its first part the app's folder),
/// ends inside the app, following the archive's other `links` on the way (`a -> .` then
/// `b -> a/..` climbs out), for at most [`MAX_HOPS`] links.
fn link_inside(links: &HashMap<String, String>, parts: &[String], target: &str) -> bool {
    let plain = |t: &str| {
        !t.is_empty()
            && !t.starts_with('/')
            && !t.contains('\\')
            && !t.chars().any(char::is_control)
    };
    if !plain(target) {
        return false;
    }
    let mut at: Vec<String> = parts[..parts.len() - 1].to_vec();
    let mut queue: VecDeque<String> = target.split('/').map(str::to_lowercase).collect();
    let mut hops = 0;
    while let Some(p) = queue.pop_front() {
        match p.as_str() {
            "" | "." => {}
            ".." => {
                at.pop();
                if at.is_empty() {
                    return false;
                }
            }
            _ => {
                at.push(p);
                if let Some(next) = links.get(&at.join("/")) {
                    hops += 1;
                    if hops > MAX_HOPS || !plain(next) {
                        return false;
                    }
                    at.pop();
                    for q in next.split('/').rev() {
                        queue.push_front(q.to_lowercase());
                    }
                }
            }
        }
    }
    !at.is_empty()
}

/// Check the app folder at `app` (not a link): everything in it is a file, a folder, or a link
/// that resolves (fully, through any other links) inside it; at most [`MAX_ENTRIES`] entries
/// whose files add up to at most [`UNPACKED_MAX`] bytes.
pub fn check_tree(app: &Path) -> Result<(), String> {
    check_tree_capped(app, UNPACKED_MAX, MAX_ENTRIES)
}

fn check_tree_capped(app: &Path, max_bytes: u64, max_entries: usize) -> Result<(), String> {
    if !std::fs::symlink_metadata(app).is_ok_and(|m| m.is_dir()) {
        return Err(format!("{} is not an app folder", app.display()));
    }
    let real = app
        .canonicalize()
        .map_err(|e| format!("can't read {}: {e}", app.display()))?;
    let (mut dirs, mut seen, mut bytes) = (vec![app.to_path_buf()], 0usize, 0u64);
    while let Some(dir) = dirs.pop() {
        let entries =
            std::fs::read_dir(&dir).map_err(|e| format!("can't read {}: {e}", dir.display()))?;
        for e in entries {
            let e = e.map_err(|e| format!("can't read {}: {e}", dir.display()))?;
            seen += 1;
            if seen > max_entries {
                return Err("the app holds too many files".into());
            }
            let path = e.path();
            let rel = path
                .strip_prefix(app)
                .unwrap_or(&path)
                .display()
                .to_string();
            let ft = e
                .file_type()
                .map_err(|e| format!("can't read {rel}: {e}"))?;
            if ft.is_dir() {
                dirs.push(path);
            } else if ft.is_symlink() {
                if !path.canonicalize().is_ok_and(|t| t.starts_with(&real)) {
                    return Err(format!(
                        "{rel} in the app is a link out of it (or to nothing)"
                    ));
                }
            } else if ft.is_file() {
                // The entry's own size (`DirEntry::metadata` never follows a link).
                bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                if bytes > max_bytes {
                    return Err(too_big(max_bytes));
                }
            } else {
                return Err(format!(
                    "{rel} in the app is neither a file, a folder nor a link"
                ));
            }
        }
    }
    Ok(())
}

fn too_big(max_bytes: u64) -> String {
    format!("the app holds more than {} MiB", max_bytes >> 20)
}

/// How many entries `dir` holds and its files' sizes added up, never following a link; stops
/// counting past `max_entries`.
fn tree_size(dir: &Path, max_entries: usize) -> (usize, u64) {
    let (mut dirs, mut seen, mut bytes) = (vec![dir.to_path_buf()], 0usize, 0u64);
    while let Some(d) = dirs.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            seen += 1;
            if seen > max_entries {
                return (seen, bytes);
            }
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t) if t.is_file() => bytes += e.metadata().map(|m| m.len()).unwrap_or(0),
                _ => {}
            }
        }
    }
    (seen, bytes)
}

/// The value at `key` of the Info.plist at `plist`, as `plutil` prints it in `format` (`raw`,
/// `json`); none when it has none.
fn plist_value(
    tools: &Tools,
    plist: &Path,
    key: &str,
    format: &str,
    t: &Timing,
) -> Result<Option<String>, String> {
    let r = run(
        &tools.plutil,
        &[
            OsStr::new("-extract"),
            OsStr::new(key),
            OsStr::new(format),
            OsStr::new("-o"),
            OsStr::new("-"),
            plist.as_os_str(),
        ],
        t.call,
    )?;
    if r.ok {
        return Ok(Some(r.out.trim().to_owned()));
    }
    if r.text().contains("No value at that key path") {
        return Ok(None);
    }
    Err(format!(
        "plutil couldn't read {}: {}",
        plist.display(),
        last_words(&r.text())
    ))
}

/// The bundle id of the app folder at `app` (sent as `path`), once its Info.plist says it is
/// built for the iOS Simulator: `CFBundleSupportedPlatforms` has `iPhoneSimulator`, or with no
/// such list, `DTPlatformName` is `iphonesimulator`. Errors start `not sent:`.
pub fn simulator_build(
    tools: &Tools,
    app: &Path,
    path: &str,
    t: &Timing,
) -> Result<String, String> {
    let plist = app.join("Info.plist");
    let value = |key: &str, format: &str| {
        plist_value(tools, &plist, key, format, t).map_err(|e| {
            format!("not sent: can't read {path}'s Info.plist ({e}); iOS apps are sent from a Mac")
        })
    };
    let id = value("CFBundleIdentifier", "raw")?.ok_or_else(|| {
        format!(
            "not sent: {path} has no CFBundleIdentifier in its Info.plist; is it an app bundle?"
        )
    })?;
    if !valid_bundle_id(&id) {
        return Err(format!(
            "not sent: {path}'s bundle id {:?} is not a plain bundle id (letters, digits, . and -)",
            id.chars().take(80).collect::<String>()
        ));
    }
    let device =
        || format!("not sent: {path} is built for a device; build with -sdk iphonesimulator");
    match value("CFBundleSupportedPlatforms", "json")? {
        Some(list) => {
            let platforms: Vec<String> = serde_json::from_str(&list).unwrap_or_default();
            if !platforms.iter().any(|p| p == "iPhoneSimulator") {
                return Err(device());
            }
        }
        None => match value("DTPlatformName", "raw")?.as_deref() {
            Some("iphonesimulator") => {}
            Some(_) => return Err(device()),
            None => {
                return Err(format!(
                    "not sent: {path}'s Info.plist doesn't say it is built for the iOS Simulator; build with -sdk iphonesimulator"
                ))
            }
        },
    }
    Ok(id)
}

/// Zip the app folder at `app` into `out` (`ditto -c -k --norsrc --keepParent`: links kept as
/// links, no resource forks or extended attributes).
pub fn zip_bundle(tools: &Tools, app: &Path, out: &Path, t: &Timing) -> Result<(), String> {
    let r = run(
        &tools.ditto,
        &[
            OsStr::new("-c"),
            OsStr::new("-k"),
            OsStr::new("--norsrc"),
            OsStr::new("--keepParent"),
            app.as_os_str(),
            out.as_os_str(),
        ],
        t.install,
    )
    .map_err(|e| format!("couldn't zip the app: {e}"))?;
    if !r.ok || !out.is_file() {
        return Err(format!("couldn't zip the app: {}", last_words(&r.text())));
    }
    Ok(())
}

/// Whether Xcode's `simctl` runs here ([`XCODE_NEEDED`] when not).
pub fn xcode_ready(tools: &Tools, t: &Timing) -> Result<(), String> {
    if !tools.xcrun.is_file() {
        return Err(XCODE_NEEDED.into());
    }
    match run(&tools.xcrun, &["--find", "simctl"], t.call) {
        Ok(r) if r.ok => Ok(()),
        Ok(r) => Err(format!("{XCODE_NEEDED} ({})", last_words(&r.text()))),
        Err(e) => Err(format!("{XCODE_NEEDED} ({e})")),
    }
}

/// Unpack the app's zip at `zip` into the new folder `dest` once [`check_archive`] passes it,
/// as `dest/App.app` (never the sender's name), and check what came out ([`check_tree`]).
/// `ditto` is stopped once what it wrote passes [`UNPACKED_MAX`] or [`MAX_ENTRIES`]. On any
/// failure `dest` is deleted.
pub fn unpack(tools: &Tools, zip: &Path, dest: &Path, t: &Timing) -> Result<PathBuf, String> {
    unpack_capped(tools, zip, dest, t, UNPACKED_MAX, MAX_ENTRIES)
}

fn unpack_capped(
    tools: &Tools,
    zip: &Path,
    dest: &Path,
    t: &Timing,
    max_bytes: u64,
    max_entries: usize,
) -> Result<PathBuf, String> {
    let top = check_archive_capped(zip, max_bytes, max_entries)?;
    std::fs::create_dir(dest).map_err(|e| format!("can't make {}: {e}", dest.display()))?;
    let unpacked = unpack_into(tools, zip, dest, &top, t, max_bytes, max_entries);
    if unpacked.is_err() {
        // Never follows a link inside.
        let _ = std::fs::remove_dir_all(dest);
    }
    unpacked
}

fn unpack_into(
    tools: &Tools,
    zip: &Path,
    dest: &Path,
    top: &str,
    t: &Timing,
    max_bytes: u64,
    max_entries: usize,
) -> Result<PathBuf, String> {
    let mut watch = || {
        let (entries, bytes) = tree_size(dest, max_entries);
        if entries > max_entries || bytes > max_bytes {
            return Err(format!(
                "the app's archive unpacks to more than {} MiB or {max_entries} files; stopped, not installed",
                max_bytes >> 20
            ));
        }
        Ok(())
    };
    let r = run_watched(
        &tools.ditto,
        &[
            OsStr::new("-x"),
            OsStr::new("-k"),
            OsStr::new("--norsrc"),
            zip.as_os_str(),
            dest.as_os_str(),
        ],
        t.install,
        &mut watch,
    )
    .map_err(|e| {
        if e.starts_with("the app's archive") {
            e
        } else {
            format!("couldn't unpack the app: {e}")
        }
    })?;
    if !r.ok {
        return Err(format!(
            "couldn't unpack the app: {}",
            last_words(&r.text())
        ));
    }
    let names: Vec<_> = std::fs::read_dir(dest)
        .map_err(|e| format!("can't read {}: {e}", dest.display()))?
        .flatten()
        .map(|e| e.file_name())
        .collect();
    let src = dest.join(top);
    if names.len() != 1 || !std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_dir()) {
        return Err("the app's archive didn't unpack into one app folder; not installed".into());
    }
    let app = dest.join("App.app");
    if top != "App.app" {
        std::fs::rename(&src, &app).map_err(|e| format!("can't rename the app: {e}"))?;
    }
    check_tree_capped(&app, max_bytes, max_entries)
        .map_err(|e| format!("the app is refused: {e}; not installed"))?;
    Ok(app)
}

/// Install the app folder at `app` into a booted iOS simulator, or one booted for it ([`choose`],
/// `configured` being `[actions] ios_device`), and launch it. Blocks for up to the [`Timing`]'s
/// limits.
pub fn show(
    tools: &Tools,
    app: &Path,
    configured: &str,
    t: &Timing,
) -> Result<ShowAppOutcome, String> {
    let id = plist_value(
        tools,
        &app.join("Info.plist"),
        "CFBundleIdentifier",
        "raw",
        t,
    )?
    .ok_or("the app has no CFBundleIdentifier in its Info.plist; not installed")?;
    if !valid_bundle_id(&id) {
        return Err(format!(
            "the app's bundle id {:?} is not a plain bundle id; not installed",
            id.chars().take(80).collect::<String>()
        ));
    }
    let simctl = |args: &[&OsStr], limit| {
        let mut argv = vec![OsStr::new("simctl")];
        argv.extend_from_slice(args);
        run(&tools.xcrun, &argv, limit)
    };
    let s = OsStr::new;
    let list = simctl(
        &[s("list"), s("devices"), s("available"), s("--json")],
        t.call,
    )
    .map_err(|e| format!("{XCODE_NEEDED} ({e})"))?;
    if !list.ok {
        return Err(format!("{XCODE_NEEDED} ({})", last_words(&list.text())));
    }
    let (device, boot) = choose(&devices(&list.out)?, configured)?;
    let (udid, name) = (device.udid.as_str(), device.name.as_str());
    if !valid_udid(udid) {
        return Err(format!(
            "simctl named a simulator {udid:?}, which is not a UDID"
        ));
    }
    if boot {
        let r = simctl(&[s("boot"), s(udid)], t.call)
            .map_err(|e| format!("couldn't boot the iOS Simulator {name}: {e}"))?;
        // Booted since the list: fine.
        if !r.ok && !r.text().contains("Booted") {
            return Err(format!(
                "couldn't boot the iOS Simulator {name}: {}",
                last_words(&r.text())
            ));
        }
        match simctl(&[s("bootstatus"), s(udid), s("-b")], t.boot) {
            Ok(r) if r.ok => {}
            Ok(r) => {
                return Err(format!(
                    "the iOS Simulator {name} didn't boot: {}",
                    last_words(&r.text())
                ))
            }
            Err(e) if e.contains("didn't finish") => {
                return Err(format!(
                    "the iOS Simulator {name} didn't finish booting in {} s; it is left booting: try again once it is up",
                    t.boot.as_secs()
                ))
            }
            Err(e) => return Err(format!("couldn't wait for the iOS Simulator {name}: {e}")),
        }
    }
    // Its window, so the app shows (best effort: the app is installed either way).
    let _ = run_quiet(&tools.open, &["-a", "Simulator"], t.call);
    let install = simctl(&[s("install"), s(udid), app.as_os_str()], t.install)?;
    if !install.ok {
        return Err(format!(
            "simctl install into the iOS Simulator {name} failed: {}",
            last_words(&install.text())
        ));
    }
    match simctl(&[s("launch"), s(udid), s(&id)], t.call) {
        Ok(r) if r.ok => {}
        Ok(r) => {
            return Err(format!(
                "installed {id} in the iOS Simulator {name}, but couldn't launch it: {}",
                last_words(&r.text())
            ))
        }
        Err(e) => {
            return Err(format!(
                "installed {id} in the iOS Simulator {name}, but couldn't launch it: {e}"
            ))
        }
    }
    Ok(ShowAppOutcome {
        package: id,
        device: device.name.clone(),
        started_emulator: boot,
    })
}

#[cfg(test)]
#[path = "ios_fake.rs"]
pub(crate) mod fake;

#[cfg(test)]
#[path = "ios_tests.rs"]
mod tests;
