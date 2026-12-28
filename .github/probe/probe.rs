// Temporary (#487): what /proc says about processes that are ending.
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
fn state(d: &Path) -> String {
    match std::fs::read_to_string(d.join("stat")) {
        Err(e) => format!("gone({:?})", e.raw_os_error()),
        Ok(s) => {
            let rest = s[s.rfind(')').unwrap() + 2..].split(' ').collect::<Vec<_>>();
            let flags: u64 = rest[6].parse().unwrap();
            format!("{} exiting={}", rest[0], flags & 4 != 0)
        }
    }
}
fn read(d: &Path, what: &str) -> std::io::Result<()> {
    match what {
        "fd" => {
            for f in std::fs::read_dir(d.join("fd"))? {
                let p = f?.path();
                for r in [std::fs::read_link(&p).map(|_| ()), std::fs::metadata(&p).map(|_| ())] {
                    if let Err(e) = r { if e.raw_os_error() != Some(2) { return Err(e); } }
                }
            }
            Ok(())
        }
        "cwd" | "root" | "exe" => match std::fs::read_link(d.join(what)) {
            Err(e) if e.raw_os_error() != Some(2) => Err(e),
            _ => Ok(()),
        },
        _ => std::fs::read_to_string(d.join(what)).map(|_| ()),
    }
}
fn main() {
    let secs: u64 = std::env::args().nth(1).unwrap().parse().unwrap();
    let end = Instant::now() + Duration::from_secs(secs);
    let many: usize = std::env::args().nth(2).map_or(8, |n| n.parse().unwrap());
    for _ in 0..many {
        std::thread::spawn(move || while Instant::now() < end {
            let _ = Command::new("sh").args(["-c", "true | cat; ls / >/dev/null"]).stdout(Stdio::null()).status();
        });
    }
    let uid = std::fs::metadata("/proc/self").unwrap().uid();
    let mut n: BTreeMap<String, (u64, Duration)> = BTreeMap::new();
    let mut stuck = std::collections::BTreeSet::new();
    // Heavier ones: memory to give back, files to close.
    for _ in 0..2 {
        std::thread::spawn(move || while Instant::now() < end {
            let _ = Command::new("python3").args(["-c", "import tempfile\nb=bytearray(80<<20)\nf=[tempfile.TemporaryFile() for _ in range(200)]\nfor x in f: x.write(b'x'*9000); x.flush()"]).status();
        });
    }
    let mut scans = 0u64;
    let mut bad = BTreeMap::<&str, u64>::new();
    while Instant::now() < end {
        scans += 1;
        let mut hit = std::collections::BTreeSet::new();
        for e in std::fs::read_dir("/proc").unwrap() {
            let d = e.unwrap().path();
            if !d.file_name().unwrap().to_string_lossy().bytes().all(|b| b.is_ascii_digit()) { continue; }
            if stuck.contains(&d) { continue; }
            let ours = std::fs::metadata(&d).map(|m| m.uid() == uid).unwrap_or(false);
            for what in ["mountinfo", "cwd", "root", "exe", "fd", "maps"] {
                if what != "mountinfo" && !ours { continue; }
                let Err(e) = read(&d, what) else { continue };
                let s = state(&d);
                if s.starts_with(['Z', 'X', 'g']) { continue; }
                hit.insert(what);
                let t = Instant::now();
                let last = loop {
                    let s = state(&d);
                    if s.starts_with(['Z', 'X', 'g']) { break s[..1].to_string(); }
                    if read(&d, what).is_ok() { break "readable".into(); }
                    if t.elapsed() > Duration::from_secs(1) { stuck.insert(d.clone()); break "STUCK".into(); }
                };
                let k = n.entry(format!("{what} errno={:?} state={s} then={last}", e.raw_os_error())).or_default();
                k.0 += 1;
                k.1 = k.1.max(t.elapsed());
            }
        }
        for h in hit { *bad.entry(h).or_default() += 1; }
    }
    println!("PROBE scans={scans} scans-with-a-false-unknown={bad:?}");
    for (k, (c, d)) in n { println!("PROBE {c:6} x {k} longest={d:?}"); }
}
