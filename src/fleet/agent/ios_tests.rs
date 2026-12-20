//! Tests of [`super::ios`], with Xcode's tools faked by shell scripts.

use super::fake::{booted, zip, Entry, FakeXcode, LIST};
use super::*;
use std::time::{Duration, Instant};

fn quick() -> Timing {
    Timing {
        boot: Duration::from_secs(10),
        poll: Duration::from_millis(50),
        call: Duration::from_secs(10),
        install: Duration::from_secs(10),
    }
}

#[test]
fn names_that_reach_a_command_are_plain() {
    for ok in ["com.example.app", "com.example.My-App", "a.b.c1", "App"] {
        assert!(valid_bundle_id(ok), "{ok}");
    }
    for bad in [
        "",
        "-com.x",
        ".com.x",
        "com..x",
        "com.x;reboot",
        "com.x $(id)",
        "com.x\nrm",
        "com/x",
        "com_x",
        &"a".repeat(256),
    ] {
        assert!(!valid_bundle_id(bad), "{bad:?}");
    }
    for ok in ["6C7A1A2B-0000-4C1D-9E8F-0123456789AB", "abcdef01"] {
        assert!(valid_udid(ok), "{ok}");
    }
    for bad in ["", "-x", "6C7A;id", "G123", "a b"] {
        assert!(!valid_udid(bad), "{bad:?}");
    }
}

#[test]
fn simulators_are_read_from_simctl() {
    let d = devices(LIST).unwrap();
    // iOS only, available only.
    let names: Vec<&str> = d.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["iPhone 15", "iPhone 16", "iPad Air 11-inch (M2)"]);
    assert_eq!(d[1].runtime, vec![18, 2]);
    assert!(!d[1].booted);
    assert!(devices("not json").unwrap_err().contains("simctl"));
}

#[test]
fn a_booted_iphone_is_used_else_the_configured_one_else_the_newest() {
    let mut d = devices(LIST).unwrap();
    // None booted: the newest iPhone (newest runtime), to be booted.
    let (dev, boot) = choose(&d, "").unwrap();
    assert_eq!((dev.name.as_str(), boot), ("iPhone 16", true));
    // Configured by name or UDID (any case), even an older one or an iPad.
    let (dev, boot) = choose(&d, "iPhone 15").unwrap();
    assert_eq!((dev.name.as_str(), boot), ("iPhone 15", true));
    let (dev, _) = choose(&d, "bbbb0000-0000-0000-0000-000000000003").unwrap();
    assert_eq!(dev.name, "iPad Air 11-inch (M2)");
    // A booted iPhone wins over both.
    d[0].booted = true;
    let (dev, boot) = choose(&d, "").unwrap();
    assert_eq!((dev.name.as_str(), boot), ("iPhone 15", false));
    let (dev, boot) = choose(&d, "iPhone 16").unwrap();
    assert_eq!((dev.name.as_str(), boot), ("iPhone 15", false));
}

#[test]
fn no_simulator_to_use_is_said() {
    let d = devices(LIST).unwrap();
    let e = choose(&d, "iPhone 99").unwrap_err();
    assert!(
        e.contains("[actions] ios_device") && e.contains("iPhone 99"),
        "{e}"
    );
    let ipads: Vec<Device> = d
        .into_iter()
        .filter(|d| d.name.starts_with("iPad"))
        .collect();
    let e = choose(&ipads, "").unwrap_err();
    assert!(e.contains("no iPhone simulator"), "{e}");
}

fn archive(entries: &[Entry]) -> (tempfile::TempDir, PathBuf) {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("a.zip");
    std::fs::write(&p, zip(entries)).unwrap();
    (d, p)
}

#[test]
fn an_archive_of_one_app_passes() {
    let (_d, p) = archive(&[
        Entry::Dir("My App.app/"),
        Entry::File("My App.app/Info.plist", b"plist"),
        Entry::Dir("My App.app/Frameworks/"),
        Entry::Link("My App.app/Current", "Frameworks"),
        Entry::Link("My App.app/Frameworks/up", "../Info.plist"),
        Entry::DeflatedLink("My App.app/Frameworks/up2", "./../Info.plist"),
    ]);
    assert_eq!(check_archive(&p).unwrap(), "My App.app");
}

#[test]
fn unsafe_archive_entries_are_refused() {
    use Entry::*;
    let cases: Vec<(&str, Vec<Entry>)> = vec![
        (
            "absolute",
            vec![Dir("/My.app/"), File("/My.app/Info.plist", b"")],
        ),
        ("climbs", vec![Dir("My.app/"), File("My.app/../evil", b"")]),
        (
            "backslash",
            vec![Dir("My.app/"), File("My.app\\..\\evil", b"")],
        ),
        (
            "two apps",
            vec![File("A.app/Info.plist", b""), File("B.app/Info.plist", b"")],
        ),
        ("not an app", vec![File("My/Info.plist", b"")]),
        ("loose file", vec![File("Info.plist", b"")]),
        (
            "absolute link",
            vec![Dir("My.app/"), Link("My.app/out", "/etc/passwd")],
        ),
        (
            "link out",
            vec![Dir("My.app/"), Link("My.app/a/out", "../../x")],
        ),
        (
            "deflated link out",
            vec![Dir("My.app/"), DeflatedLink("My.app/out", "../x")],
        ),
        ("fifo", vec![Dir("My.app/"), Fifo("My.app/pipe")]),
        ("empty", vec![]),
    ];
    for (what, entries) in cases {
        let (_d, p) = archive(&entries);
        let e = check_archive(&p).unwrap_err();
        assert!(e.starts_with("the app's archive"), "{what}: {e}");
    }
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("x.zip");
    std::fs::write(&p, "not a zip at all").unwrap();
    assert!(check_archive(&p)
        .unwrap_err()
        .starts_with("the app's archive"));
}

/// The real `ditto` (macOS) makes archives the check takes, and unpacks them.
#[test]
fn a_real_ditto_archive_round_trips() {
    let ditto = Path::new("/usr/bin/ditto");
    if !ditto.is_file() {
        return;
    }
    let d = tempfile::tempdir().unwrap();
    let app = d.path().join("My.app");
    std::fs::create_dir_all(app.join("Frameworks")).unwrap();
    std::fs::write(app.join("Info.plist"), "plist").unwrap();
    std::fs::write(app.join("Frameworks/lib"), vec![7u8; 100_000]).unwrap();
    std::os::unix::fs::symlink("Frameworks/lib", app.join("link")).unwrap();
    // An extended attribute, which plain `ditto -c -k` would carry as a `._Info.plist` file.
    let _ = std::process::Command::new("/usr/bin/xattr")
        .args(["-w", "com.example.note", "x"])
        .arg(app.join("Info.plist"))
        .status();
    let tools = Tools {
        ditto: ditto.into(),
        ..Tools::system()
    };
    let z = d.path().join("My.app.zip");
    zip_bundle(&tools, &app, &z, &quick()).unwrap();
    assert_eq!(check_archive(&z).unwrap(), "My.app");
    let out = d.path().join("out");
    let unpacked = unpack(&tools, &z, &out, &quick()).unwrap();
    assert_eq!(unpacked, out.join("App.app"));
    assert_eq!(
        std::fs::read(unpacked.join("Info.plist")).unwrap(),
        b"plist"
    );
    assert_eq!(
        std::fs::read_link(unpacked.join("link")).unwrap(),
        Path::new("Frameworks/lib")
    );
    // No AppleDouble (`._*`) files come along.
    assert!(!unpacked.join("._Info.plist").exists());
}

#[test]
fn a_link_out_of_a_bundle_is_found() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let app = root.join("My.app");
    std::fs::create_dir_all(app.join("Frameworks")).unwrap();
    std::fs::write(app.join("Info.plist"), "p").unwrap();
    std::os::unix::fs::symlink("../Info.plist", app.join("Frameworks/ok")).unwrap();
    check_tree(&app).unwrap();
    std::fs::write(root.join("secret"), "s").unwrap();
    std::os::unix::fs::symlink("../../secret", app.join("Frameworks/out")).unwrap();
    let e = check_tree(&app).unwrap_err();
    assert!(e.contains("Frameworks/out") && e.contains("link"), "{e}");
    std::fs::remove_file(app.join("Frameworks/out")).unwrap();
    std::os::unix::fs::symlink("nowhere", app.join("dangling")).unwrap();
    assert!(check_tree(&app).unwrap_err().contains("dangling"));
    // The bundle itself must be a folder, not a link to one.
    std::fs::remove_file(app.join("dangling")).unwrap();
    std::os::unix::fs::symlink(&app, root.join("Link.app")).unwrap();
    assert!(check_tree(&root.join("Link.app")).is_err());
}

#[test]
fn only_a_simulator_build_is_sent() {
    let x = FakeXcode::new();
    let app = x.app();
    assert_eq!(
        simulator_build(&x.tools(), &app, "/x/My.app", &quick()).unwrap(),
        "com.example.app"
    );
    // A device build.
    x.set("plist-CFBundleSupportedPlatforms", "[\"iPhoneOS\"]");
    let e = simulator_build(&x.tools(), &app, "/x/My.app", &quick()).unwrap_err();
    assert!(
        e.contains("built for a device; build with -sdk iphonesimulator"),
        "{e}"
    );
    // No platforms list: the platform it was built with says.
    x.unset("plist-CFBundleSupportedPlatforms");
    assert!(simulator_build(&x.tools(), &app, "/x/My.app", &quick()).is_ok());
    x.set("plist-DTPlatformName", "iphoneos");
    let e = simulator_build(&x.tools(), &app, "/x/My.app", &quick()).unwrap_err();
    assert!(e.contains("built for a device"), "{e}");
    x.unset("plist-DTPlatformName");
    let e = simulator_build(&x.tools(), &app, "/x/My.app", &quick()).unwrap_err();
    assert!(e.contains("-sdk iphonesimulator"), "{e}");
    // No bundle id, or one that isn't plain.
    x.set("plist-CFBundleSupportedPlatforms", "[\"iPhoneSimulator\"]");
    x.unset("plist-CFBundleIdentifier");
    let e = simulator_build(&x.tools(), &app, "/x/My.app", &quick()).unwrap_err();
    assert!(
        e.starts_with("not sent:") && e.contains("CFBundleIdentifier"),
        "{e}"
    );
    x.set("plist-CFBundleIdentifier", "com.x;id");
    let e = simulator_build(&x.tools(), &app, "/x/My.app", &quick()).unwrap_err();
    assert!(e.contains("not a plain bundle id"), "{e}");
}

#[test]
fn an_app_goes_into_the_booted_simulator() {
    let x = FakeXcode::new();
    x.set("devices", &booted(LIST, "iPhone 15"));
    let app = x.app();
    let out = show(&x.tools(), &app, "", &quick()).unwrap();
    assert_eq!(
        out,
        ShowAppOutcome {
            package: "com.example.app".into(),
            device: "iPhone 15".into(),
            started_emulator: false,
        }
    );
    let udid = "AAAA0000-0000-0000-0000-000000000001";
    let log = x.log();
    let want = [
        format!(
            "plutil -extract CFBundleIdentifier raw -o - {}",
            app.join("Info.plist").display()
        ),
        "xcrun simctl list devices available --json".into(),
        "open -a Simulator".into(),
        format!("xcrun simctl install {udid} {}", app.display()),
        format!("xcrun simctl launch {udid} com.example.app"),
    ];
    assert_eq!(log, want);
}

#[test]
fn with_none_booted_one_boots_first() {
    let x = FakeXcode::new();
    let out = show(&x.tools(), &x.app(), "iPhone 15", &quick()).unwrap();
    assert!(out.started_emulator);
    assert_eq!(out.device, "iPhone 15");
    let udid = "AAAA0000-0000-0000-0000-000000000001";
    let log = x.log();
    let boot = log
        .iter()
        .position(|l| *l == format!("xcrun simctl boot {udid}"));
    let wait = log
        .iter()
        .position(|l| *l == format!("xcrun simctl bootstatus {udid} -b"));
    let install = log
        .iter()
        .position(|l| l.starts_with("xcrun simctl install"));
    assert!(boot < wait && wait < install && boot.is_some(), "{log:?}");
    // The newest iPhone when none is configured.
    let x = FakeXcode::new();
    show(&x.tools(), &x.app(), "", &quick()).unwrap();
    assert!(x
        .log()
        .contains(&"xcrun simctl boot BBBB0000-0000-0000-0000-000000000002".to_owned()));
}

#[test]
fn a_simulator_that_never_boots_is_given_up_in_time() {
    let x = FakeXcode::new();
    x.set("noboot", "");
    let t = Timing {
        boot: Duration::from_millis(500),
        ..quick()
    };
    let started = Instant::now();
    let e = show(&x.tools(), &x.app(), "", &t).unwrap_err();
    assert!(e.contains("didn't finish booting"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!x.log().iter().any(|l| l.contains("install")));
    // Its process group was killed: no `sleep` of it is left.
    let pids = std::process::Command::new("pgrep")
        .args(["-f", &x.marker()])
        .output()
        .unwrap();
    assert!(
        pids.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&pids.stdout)
    );
}

#[test]
fn without_xcode_it_says_what_is_needed() {
    let x = FakeXcode::new();
    x.set("noxcode", "");
    let e = xcode_ready(&x.tools(), &quick()).unwrap_err();
    assert!(e.contains("Xcode") && e.contains("iOS Simulator"), "{e}");
    let e = show(&x.tools(), &x.app(), "", &quick()).unwrap_err();
    assert!(e.contains("Xcode"), "{e}");
    let missing = Tools {
        xcrun: x.root().join("nope"),
        ..x.tools()
    };
    assert!(xcode_ready(&missing, &quick())
        .unwrap_err()
        .contains("Xcode"));
    let x = FakeXcode::new();
    xcode_ready(&x.tools(), &quick()).unwrap();
}

#[test]
fn a_bundle_id_that_isnt_plain_is_refused_before_install() {
    let x = FakeXcode::new();
    x.set("plist-CFBundleIdentifier", "-com.x");
    let e = show(&x.tools(), &x.app(), "", &quick()).unwrap_err();
    assert!(e.contains("not a plain bundle id"), "{e}");
    assert!(
        !x.log().iter().any(|l| l.starts_with("xcrun")),
        "{:?}",
        x.log()
    );
}

#[test]
fn a_failed_install_or_launch_says_why() {
    let x = FakeXcode::new();
    x.set(
        "install",
        "An error was encountered processing the command (code=22)",
    );
    let e = show(&x.tools(), &x.app(), "", &quick()).unwrap_err();
    assert!(e.contains("code=22"), "{e}");
    assert!(!x.log().iter().any(|l| l.contains("launch")));
    let x = FakeXcode::new();
    x.set("launch", "FBSOpenApplicationServiceErrorDomain");
    let e = show(&x.tools(), &x.app(), "", &quick()).unwrap_err();
    assert!(
        e.contains("couldn't launch it") && e.contains("FBSOpen"),
        "{e}"
    );
}

#[test]
fn an_archive_is_unpacked_under_our_own_name() {
    let x = FakeXcode::new();
    let d = tempfile::tempdir().unwrap();
    let z = d.path().join("in.zip");
    std::fs::write(
        &z,
        zip(&[
            Entry::Dir("Sender Name.app/"),
            Entry::File("Sender Name.app/Info.plist", b"p"),
        ]),
    )
    .unwrap();
    x.set("unpack-name", "Sender Name.app");
    let out = d.path().join("a1");
    let app = unpack(&x.tools(), &z, &out, &quick()).unwrap();
    assert_eq!(app, out.join("App.app"));
    assert!(app.join("Info.plist").is_file());
    assert!(!out.join("Sender Name.app").exists());
    // An unsafe archive never reaches ditto.
    std::fs::write(
        &z,
        zip(&[Entry::Dir("My.app/"), Entry::Link("My.app/x", "/etc")]),
    )
    .unwrap();
    let before = x.log().len();
    assert!(unpack(&x.tools(), &z, &d.path().join("a2"), &quick()).is_err());
    assert_eq!(x.log().len(), before);
    // A link out that turns up once unpacked is refused too.
    std::fs::write(
        &z,
        zip(&[
            Entry::Dir("My.app/"),
            Entry::File("My.app/Info.plist", b"p"),
        ]),
    )
    .unwrap();
    x.set("unpack-name", "My.app");
    x.set("unpack-escape", "");
    let e = unpack(&x.tools(), &z, &d.path().join("a3"), &quick()).unwrap_err();
    assert!(e.contains("link"), "{e}");
}

// Fix round: real simctl shapes, caps, mismatched headers, link chains.

#[test]
fn iphones_are_told_by_their_device_type_so_a_renamed_one_counts() {
    let d = devices(LIST).unwrap();
    assert!(d[0].iphone && d[1].iphone && !d[2].iphone, "{d:?}");
    assert_eq!(d[1].model, Some(16));
    // A booted iPhone renamed by its owner is used, not another one booted.
    let renamed = booted(LIST, "iPhone 15").replace("\"iPhone 15\"", "\"MRE Demo iPhone\"");
    let d = devices(&renamed).unwrap();
    let (dev, boot) = choose(&d, "").unwrap();
    assert_eq!((dev.name.as_str(), boot), ("MRE Demo iPhone", false));
    // With no device type, the name says.
    let bare = r#"{"devices": {"com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
        {"udid": "DDDD0000-0000-0000-0000-000000000006", "isAvailable": true, "state": "Booted", "name": "iPhone X"},
        {"udid": "DDDD0000-0000-0000-0000-000000000007", "isAvailable": true, "state": "Booted", "name": "Tablet"}
    ], "com.apple.CoreSimulator.SimRuntime.iOS-17-0": []}}"#;
    let d = devices(bare).unwrap();
    assert!(d[0].iphone && !d[1].iphone);
    // An iPad named like an iPhone isn't one.
    let fake_name = LIST.replace("\"iPad Air 11-inch (M2)\"", "\"iPhone Look-alike\"");
    let d = devices(&fake_name).unwrap();
    assert!(!d[2].iphone);
}

#[test]
fn booting_a_simulator_that_is_already_booted_is_fine_either_way() {
    // An older Xcode says so and fails; a current one says nothing (the default stub).
    let x = FakeXcode::new();
    x.set("boot-says-booted", "");
    let out = show(&x.tools(), &x.app(), "", &quick()).unwrap();
    assert!(out.started_emulator);
    assert!(x.log().iter().any(|l| l.contains("simctl launch")));
}

#[test]
fn a_plutil_failure_is_not_taken_for_a_missing_key() {
    let x = FakeXcode::new();
    x.set("plist-broken", "");
    let e = simulator_build(&x.tools(), &x.app(), "/x/My.app", &quick()).unwrap_err();
    assert!(
        e.contains("plutil couldn't read") && e.contains("Unexpected character"),
        "{e}"
    );
    assert!(!e.contains("no CFBundleIdentifier"), "{e}");
}

#[test]
fn an_archive_that_unpacks_too_big_or_too_many_is_refused() {
    // By the directory: past 2 GiB in all.
    let (_d, p) = archive(&[
        Entry::Dir("My.app/"),
        Entry::Sized("My.app/a", 1 << 30),
        Entry::Sized("My.app/b", (1 << 30) + 1),
    ]);
    let e = check_archive(&p).unwrap_err();
    assert!(e.contains("unpacks to more than 2048 MiB"), "{e}");
    let (_d, p) = archive(&[Entry::Dir("My.app/"), Entry::Sized("My.app/a", 1 << 30)]);
    check_archive(&p).unwrap();
    // Too many entries.
    let (_d, p) = archive(&[
        Entry::Dir("My.app/"),
        Entry::File("My.app/a", b""),
        Entry::File("My.app/b", b""),
    ]);
    let e = check_archive_capped(&p, UNPACKED_MAX, 2).unwrap_err();
    assert!(e.contains("too many files"), "{e}");
}

/// Offsets of the local headers in `zip`.
fn locals(zip: &[u8]) -> Vec<usize> {
    let cd = zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    (0..cd)
        .filter(|&i| zip[i..].starts_with(b"PK\x03\x04"))
        .collect()
}

#[test]
fn local_headers_that_disagree_with_the_directory_are_refused() {
    let entries = [
        Entry::Dir("My.app/"),
        Entry::File("My.app/Info.plist", b"plist"),
    ];
    let check = |z: &[u8]| {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a.zip");
        std::fs::write(&p, z).unwrap();
        check_archive(&p)
    };
    check(&zip(&entries)).unwrap();
    // Another name in the local header (what ditto unpacks by).
    let mut z = zip(&entries);
    let at = locals(&z)[1] + 30;
    z[at..at + 2].copy_from_slice(b"Zz");
    let e = check(&z).unwrap_err();
    assert!(e.contains("disagree"), "{e}");
    // Another size there.
    let mut z = zip(&entries);
    let at = locals(&z)[1] + 22;
    z[at..at + 4].copy_from_slice(&999_999u32.to_le_bytes());
    assert!(check(&z).unwrap_err().contains("disagree"));
    // Encrypted (flag bit 0, in both).
    let mut z = zip(&entries);
    let cd = z.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
    z[cd + 8] |= 1;
    let at = locals(&z)[1] + 6;
    z[at] |= 1;
    assert!(check(&z).unwrap_err().contains("encrypted"));
}

#[test]
fn link_chains_that_climb_out_are_refused_in_the_archive() {
    use Entry::*;
    let ok = [
        Dir("My.app/"),
        File("My.app/Info.plist", b"p"),
        Link("My.app/a", "."),
    ];
    let (_d, p) = archive(&ok);
    check_archive(&p).unwrap();
    for chain in [
        vec![
            Dir("My.app/"),
            Link("My.app/a", "."),
            Link("My.app/b", "a/.."),
        ],
        vec![
            Dir("My.app/"),
            Link("My.app/a", "."),
            Link("My.app/b", "a/.."),
            Link("My.app/c", "b/.."),
        ],
        // Case doesn't hide a link (macOS ignores it).
        vec![
            Dir("My.app/"),
            Link("My.app/A", "."),
            Link("My.app/b", "a/.."),
        ],
        // A loop.
        vec![Dir("My.app/"), Link("My.app/x", "y"), Link("My.app/y", "x")],
    ] {
        let (_d, p) = archive(&chain);
        let e = check_archive(&p).unwrap_err();
        assert!(e.contains("link out of the app"), "{e}");
    }
    // An entry under a link is never written through it.
    let (_d, p) = archive(&[
        Dir("My.app/"),
        Dir("My.app/Frameworks/"),
        Link("My.app/a", "Frameworks"),
        File("My.app/a/x", b"x"),
    ]);
    assert!(check_archive(&p).unwrap_err().contains("inside a link"));
}

#[test]
fn link_chains_that_climb_out_are_refused_on_disk() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().canonicalize().unwrap();
    let app = root.join("My.app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("Info.plist"), "p").unwrap();
    std::os::unix::fs::symlink(".", app.join("a")).unwrap();
    check_tree(&app).unwrap();
    std::os::unix::fs::symlink("a/..", app.join("b")).unwrap();
    let e = check_tree(&app).unwrap_err();
    assert!(e.contains('b') && e.contains("link out of it"), "{e}");
    std::fs::remove_file(app.join("b")).unwrap();
    std::fs::create_dir(app.join("sub")).unwrap();
    std::os::unix::fs::symlink("../a/..", app.join("sub/c")).unwrap();
    assert!(check_tree(&app).unwrap_err().contains("link out of it"));
}

#[test]
fn a_folder_over_the_cap_is_refused() {
    let d = tempfile::tempdir().unwrap();
    let app = d.path().join("My.app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("big"), vec![0u8; 5000]).unwrap();
    check_tree_capped(&app, 5000, 10).unwrap();
    let e = check_tree_capped(&app, 4999, 10).unwrap_err();
    assert!(e.contains("more than"), "{e}");
    std::fs::write(app.join("more"), "").unwrap();
    assert!(check_tree_capped(&app, 10_000, 1)
        .unwrap_err()
        .contains("too many"));
}

#[test]
fn unpacking_past_the_cap_is_stopped_and_cleaned_up() {
    let x = FakeXcode::new();
    let d = tempfile::tempdir().unwrap();
    let z = d.path().join("in.zip");
    std::fs::write(
        &z,
        zip(&[
            Entry::Dir("My.app/"),
            Entry::File("My.app/Info.plist", b"p"),
        ]),
    )
    .unwrap();
    // ditto keeps writing past what the directory said: stopped while it runs.
    x.set("unpack-grow", "");
    let out = d.path().join("a1");
    let started = Instant::now();
    let e = unpack_capped(&x.tools(), &z, &out, &quick(), 200_000, 1000).unwrap_err();
    assert!(e.contains("stopped"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!out.exists());
    let pids = std::process::Command::new("pgrep")
        .args(["-f", &x.marker()])
        .output()
        .unwrap();
    assert!(
        pids.stdout.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&pids.stdout)
    );
    // Done before a look: caught once unpacked.
    x.unset("unpack-grow");
    x.set("unpack-big", "");
    let out = d.path().join("a2");
    let e = unpack_capped(&x.tools(), &z, &out, &quick(), 200_000, 1000).unwrap_err();
    assert!(e.contains("more than"), "{e}");
    assert!(!out.exists());
}
