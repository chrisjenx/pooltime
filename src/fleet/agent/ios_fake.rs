//! Fakes for [`super`]'s tests (and the agent's): Xcode's tools as shell scripts, and a small
//! zip writer.

use super::Tools;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// Fake `xcrun`, `plutil`, `ditto` and `open`: shell scripts logging their argv to `log` and
/// answering from files in `state`: `devices` (simctl's list), `plist-<key>` (an Info.plist
/// value), `noxcode`, `noboot`, `install` / `launch` (fail saying it), `zip` (what `ditto -c`
/// writes; `zip-size`: an empty one of that size), `unpack-name` / `unpack-escape` / `unpack-big` / `unpack-grow` (what `ditto -x` makes),
/// `boot-says-booted` (an older Xcode's answer to booting a booted simulator), `plist-broken`.
pub(crate) struct FakeXcode {
    dir: tempfile::TempDir,
}

impl FakeXcode {
    pub(crate) fn new() -> FakeXcode {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let st = root.join("state");
        std::fs::create_dir_all(&st).unwrap();
        let (s, log) = (st.display(), root.join("log"));
        let log = log.display();
        let xcrun = format!(
            r#"#!/bin/sh
echo "xcrun $*" >> "{log}"
if [ -f "{s}/noxcode" ]; then echo 'xcrun: error: unable to find utility "simctl", not a developer tool or in PATH' >&2; exit 72; fi
if [ "$1" = "--find" ]; then echo /Applications/Xcode.app/simctl; exit 0; fi
case "$2" in
  list) cat "{s}/devices" ;;
  boot)
    if [ -f "{s}/boot-says-booted" ]; then echo "An error was encountered processing the command (domain=com.apple.CoreSimulator.SimError, code=405):" >&2; echo "Unable to boot device in current state: Booted" >&2; exit 149; fi
    touch "{s}/booted-$3" ;;
  bootstatus)
    if [ -f "{s}/noboot" ]; then while :; do sleep 0.1; done; fi
    echo "Device already booted" ;;
  install) if [ -f "{s}/install" ]; then cat "{s}/install" >&2; exit 1; fi ;;
  launch)
    if [ -f "{s}/launch" ]; then cat "{s}/launch" >&2; exit 1; fi
    echo "$4: 4242" ;;
esac
"#
        );
        let plutil = format!(
            r#"#!/bin/sh
echo "plutil $*" >> "{log}"
if [ -f "{s}/plist-broken" ]; then echo "Info.plist: Property List error: Unexpected character b at line 1" >&2; exit 1; fi
if [ -f "{s}/plist-$2" ]; then cat "{s}/plist-$2"; echo; exit 0; fi
echo "Could not extract value, error: No value at that key path" >&2; exit 1
"#
        );
        let ditto = format!(
            r#"#!/bin/sh
echo "ditto $*" >> "{log}"
if [ "$1" = "-c" ]; then
  for a; do last="$a"; done
  if [ -f "{s}/zip-size" ]; then dd if=/dev/zero of="$last" bs=1 count=0 seek="$(cat "{s}/zip-size")" 2>/dev/null
  elif [ -f "{s}/zip" ]; then cp "{s}/zip" "$last"; else printf 'PK fake zip' > "$last"; fi
  exit 0
fi
for a; do last="$a"; done
name=My.app
if [ -f "{s}/unpack-name" ]; then name=$(cat "{s}/unpack-name"); fi
mkdir -p "$last/$name"
echo plist > "$last/$name/Info.plist"
if [ -f "{s}/unpack-escape" ]; then ln -s /etc "$last/$name/out"; fi
if [ -f "{s}/unpack-big" ]; then head -c 300000 /dev/zero > "$last/$name/big"; fi
if [ -f "{s}/unpack-grow" ]; then while :; do head -c 65536 /dev/zero >> "$last/$name/big"; sleep 0.05; done; fi
"#
        );
        let open = format!(
            r#"#!/bin/sh
echo "open $*" >> "{log}"
"#
        );
        for (name, text) in [
            ("xcrun", xcrun),
            ("plutil", plutil),
            ("ditto", ditto),
            ("open", open),
        ] {
            let p = root.join(name);
            std::fs::write(&p, text).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let f = FakeXcode { dir };
        f.set("devices", LIST);
        f.set("plist-CFBundleIdentifier", "com.example.app");
        f.set("plist-CFBundleSupportedPlatforms", "[\"iPhoneSimulator\"]");
        f.set("plist-DTPlatformName", "iphonesimulator");
        f
    }

    pub(crate) fn root(&self) -> PathBuf {
        self.dir.path().canonicalize().unwrap()
    }

    /// Text in the fake tools' command lines, to find any of their processes left running.
    pub(crate) fn marker(&self) -> String {
        self.root().display().to_string()
    }

    pub(crate) fn tools(&self) -> Tools {
        let r = self.root();
        Tools {
            xcrun: r.join("xcrun"),
            plutil: r.join("plutil"),
            ditto: r.join("ditto"),
            open: r.join("open"),
        }
    }

    pub(crate) fn set(&self, name: &str, text: &str) {
        std::fs::write(self.root().join("state").join(name), text).unwrap();
    }

    pub(crate) fn set_bytes(&self, name: &str, data: &[u8]) {
        std::fs::write(self.root().join("state").join(name), data).unwrap();
    }

    pub(crate) fn unset(&self, name: &str) {
        let _ = std::fs::remove_file(self.root().join("state").join(name));
    }

    pub(crate) fn log(&self) -> Vec<String> {
        std::fs::read_to_string(self.root().join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// An app bundle (just its Info.plist) to show.
    pub(crate) fn app(&self) -> PathBuf {
        let p = self.root().join("apps/My App.app");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("Info.plist"), "plist").unwrap();
        p
    }
}

/// What `xcrun simctl list devices available --json` says: no simulator booted.
pub(crate) const LIST: &str = r#"{
  "devices" : {
    "com.apple.CoreSimulator.SimRuntime.iOS-17-5" : [
      {
        "dataPath" : "/Users/me/Library/Developer/CoreSimulator/Devices/AAAA0000-0000-0000-0000-000000000001/data",
        "dataPathSize" : 18337792,
        "deviceTypeIdentifier" : "com.apple.CoreSimulator.SimDeviceType.iPhone-15",
        "isAvailable" : true,
        "lastUsedAt" : "2026-11-02T10:00:00Z",
        "logPath" : "/Users/me/Library/Logs/CoreSimulator/AAAA0000-0000-0000-0000-000000000001",
        "logPathSize" : 4096,
        "name" : "iPhone 15", "state" : "Shutdown",
        "udid" : "AAAA0000-0000-0000-0000-000000000001"
      }
    ],
    "com.apple.CoreSimulator.SimRuntime.iOS-16-4" : [],
    "com.apple.CoreSimulator.SimRuntime.iOS-18-2" : [
      {
        "dataPath" : "/Users/me/Library/Developer/CoreSimulator/Devices/BBBB0000-0000-0000-0000-000000000002/data",
        "dataPathSize" : 0,
        "deviceTypeIdentifier" : "com.apple.CoreSimulator.SimDeviceType.iPhone-16",
        "isAvailable" : true,
        "logPath" : "/Users/me/Library/Logs/CoreSimulator/BBBB0000-0000-0000-0000-000000000002",
        "name" : "iPhone 16", "state" : "Shutdown",
        "udid" : "BBBB0000-0000-0000-0000-000000000002"
      },
      {
        "dataPath" : "/Users/me/Library/Developer/CoreSimulator/Devices/BBBB0000-0000-0000-0000-000000000003/data",
        "dataPathSize" : 0,
        "deviceTypeIdentifier" : "com.apple.CoreSimulator.SimDeviceType.iPad-Air-11-inch-M2",
        "isAvailable" : true,
        "logPath" : "/Users/me/Library/Logs/CoreSimulator/BBBB0000-0000-0000-0000-000000000003",
        "name" : "iPad Air 11-inch (M2)", "state" : "Shutdown",
        "udid" : "BBBB0000-0000-0000-0000-000000000003"
      },
      {
        "dataPath" : "/Users/me/Library/Developer/CoreSimulator/Devices/BBBB0000-0000-0000-0000-000000000004/data",
        "dataPathSize" : 0,
        "deviceTypeIdentifier" : "com.apple.CoreSimulator.SimDeviceType.iPhone-17",
        "isAvailable" : false,
        "logPath" : "/Users/me/Library/Logs/CoreSimulator/BBBB0000-0000-0000-0000-000000000004",
        "name" : "iPhone 17", "state" : "Shutdown",
        "udid" : "BBBB0000-0000-0000-0000-000000000004"
      }
    ],
    "com.apple.CoreSimulator.SimRuntime.watchOS-11-2" : [
      {
        "dataPath" : "/Users/me/Library/Developer/CoreSimulator/Devices/CCCC0000-0000-0000-0000-000000000005/data",
        "dataPathSize" : 0,
        "deviceTypeIdentifier" : "com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-10-46mm",
        "isAvailable" : true,
        "logPath" : "/Users/me/Library/Logs/CoreSimulator/CCCC0000-0000-0000-0000-000000000005",
        "name" : "Apple Watch Series 10", "state" : "Booted",
        "udid" : "CCCC0000-0000-0000-0000-000000000005"
      }
    ]
  }
}"#;

/// `list` with the simulator named `name` booted.
pub(crate) fn booted(list: &str, name: &str) -> String {
    let from = format!("\"name\" : \"{name}\", \"state\" : \"Shutdown\"");
    assert!(list.contains(&from), "{name}");
    list.replace(
        &from,
        &format!("\"name\" : \"{name}\", \"state\" : \"Booted\""),
    )
}

/// One entry of a [`zip`].
pub(crate) enum Entry<'a> {
    Dir(&'a str),
    File(&'a str, &'a [u8]),
    Link(&'a str, &'a str),
    /// A link whose target is stored deflated.
    DeflatedLink(&'a str, &'a str),
    Fifo(&'a str),
    /// An empty file that says it unpacks to this many bytes.
    Sized(&'a str, u32),
}

/// A zip of `entries`, as made on Unix (modes in the external attributes; no CRCs).
pub(crate) fn zip(entries: &[Entry]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    for e in entries {
        let (name, mode, method, data): (&str, u32, u16, Vec<u8>) = match e {
            Entry::Dir(n) => (n, 0o040755, 0, vec![]),
            Entry::File(n, d) => (n, 0o100644, 0, d.to_vec()),
            Entry::Link(n, t) => (n, 0o120755, 0, t.as_bytes().to_vec()),
            Entry::DeflatedLink(n, t) => {
                let mut enc =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                enc.write_all(t.as_bytes()).unwrap();
                (n, 0o120755, 8, enc.finish().unwrap())
            }
            Entry::Fifo(n) | Entry::Sized(n, _) => (
                n,
                if matches!(e, Entry::Fifo(_)) {
                    0o010644
                } else {
                    0o100644
                },
                0,
                vec![],
            ),
        };
        let offset = out.len() as u32;
        let size = data.len() as u32;
        let usize_ = match e {
            Entry::DeflatedLink(_, t) => t.len() as u32,
            Entry::Sized(_, n) => *n,
            _ => size,
        };
        out.extend_from_slice(&0x04034b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&[0; 8]); // time, date, crc
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&usize_.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&data);
        central.extend_from_slice(&0x02014b50u32.to_le_bytes());
        central.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&[0; 8]);
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&usize_.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attrs
        central.extend_from_slice(&(mode << 16).to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let (cd_offset, n) = (out.len() as u32, entries.len() as u16);
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x06054b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&(central.len() as u32).to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}
