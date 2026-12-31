//! Machine load sampling. Parsers are pure; `sample_load` runs the platform probes.

use std::time::Duration;

use tokio::process::Command;

use crate::fleet::proto::Load;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
pub struct LoadSampler {
    /// Command whose stdout is a single number (lower = more room); reported as `Load::custom`.
    pub custom_probe: Option<Vec<String>>,
}

impl LoadSampler {
    pub async fn sample(&self) -> Load {
        sample_load(self.custom_probe.as_deref()).await
    }
}

pub async fn sample_load(custom_probe: Option<&[String]>) -> Load {
    let mut load = platform_load().await;
    if let Some(argv) = custom_probe {
        load.custom = run(argv).await.and_then(|s| parse_probe(&s));
    }
    load
}

async fn run(argv: &[String]) -> Option<String> {
    let (program, args) = argv.split_first()?;
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let out = tokio::time::timeout(PROBE_TIMEOUT, cmd.output())
        .await
        .ok()?
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(target_os = "macos")]
async fn platform_load() -> Load {
    let sysctl = ["sysctl", "-n", "vm.loadavg", "vm.swapusage"].map(String::from);
    let vm_stat = ["vm_stat".to_owned()];
    let (sysctl, vm) = tokio::join!(run(&sysctl), run(&vm_stat));
    let (load1, swap_used_mb) = sysctl.as_deref().map_or((None, None), parse_macos_sysctl);
    Load {
        cores: macos_cores(),
        load1,
        mem_free: vm
            .as_deref()
            .zip(crate::fleet::agent::resources::mem_total())
            .and_then(|(vm, total)| parse_vm_stat(vm, total)),
        swap_used_mb,
        custom: None,
        mem_pressure: macos_pressure_level().map(macos_pressure),
        usage: None,
        starts: None,
    }
}

/// `kern.memorystatus_vm_pressure_level`: 1 normal, 2 warn, 4 critical.
#[cfg(target_os = "macos")]
fn macos_pressure_level() -> Option<i32> {
    let mut value: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: the name is NUL-terminated; `value`/`len` describe a writable c_int.
    let rc = unsafe {
        libc::sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            (&mut value as *mut libc::c_int).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (rc == 0).then_some(value)
}

/// macOS' memory pressure level is warn (2) or critical (4).
pub fn macos_pressure(level: i32) -> bool {
    level >= 2
}

/// `/proc/pressure/memory`'s `some avg10` (the share of the last 10 s some task stalled on
/// memory) over this is pressure.
pub const PSI_SOME_AVG10_PRESSURE: f64 = 10.0;

/// `/proc/pressure/memory` → under pressure (`some avg10` over [`PSI_SOME_AVG10_PRESSURE`]).
pub fn parse_psi_memory(s: &str) -> Option<bool> {
    let some = s.lines().find_map(|l| l.strip_prefix("some "))?;
    let avg10: f64 = some
        .split_whitespace()
        .find_map(|kv| kv.strip_prefix("avg10="))?
        .parse()
        .ok()?;
    Some(avg10 > PSI_SOME_AVG10_PRESSURE)
}

/// `hw.ncpu`; read once.
#[cfg(target_os = "macos")]
fn macos_cores() -> u32 {
    static CORES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *CORES.get_or_init(|| {
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>();
        // SAFETY: the name is NUL-terminated; `value`/`len` describe a writable c_int.
        let rc = unsafe {
            libc::sysctlbyname(
                c"hw.ncpu".as_ptr(),
                (&mut value as *mut libc::c_int).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if rc == 0 {
            u32::try_from(value).unwrap_or(0)
        } else {
            0
        }
    })
}

#[cfg(not(target_os = "macos"))]
async fn platform_load() -> Load {
    let load1 = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| parse_proc_loadavg(&s));
    let mem = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| parse_meminfo(&s));
    Load {
        cores: std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(0),
        load1,
        mem_free: mem.map(|m| m.0),
        swap_used_mb: mem.map(|m| m.1),
        custom: None,
        mem_pressure: std::fs::read_to_string("/proc/pressure/memory")
            .ok()
            .and_then(|s| parse_psi_memory(&s)),
        usage: None,
        starts: None,
    }
}

/// `sysctl -n vm.loadavg vm.swapusage` prints `{ 1.52 1.80 1.90 }` then the swap line:
/// the 1-minute load and the swap used in MB.
pub fn parse_macos_sysctl(s: &str) -> (Option<f64>, Option<f64>) {
    let mut lines = s.lines();
    let load1 = lines.next().and_then(|l| {
        l.trim()
            .trim_start_matches('{')
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
    });
    let swap = lines.find_map(parse_swapusage);
    (load1, swap)
}

/// Available memory, from `vm_stat` and `hw.memsize` (bytes): what is not used by apps, wired
/// or held by the compressor (Activity Monitor's "Memory Used"). Cached files count as
/// available: macOS fills spare RAM with them and drops them as soon as memory is needed, so a
/// machine fresh off a big build reads nearly full by "Memory Free" while it has plenty of room.
/// This is the same measure as Linux's `MemAvailable`. `memory_pressure`'s "free percentage"
/// (`kern.memorystatus_level`) is not this: it counts every page that is not wired or compressed,
/// app memory included, so it reads far higher; how short of memory a machine is comes from the
/// kernel's pressure level ([`Load::mem_pressure`]) instead.
pub fn parse_vm_stat(s: &str, total_bytes: u64) -> Option<f64> {
    let page: u64 = s
        .split("page size of ")
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = |key: &str| -> Option<u64> {
        s.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?
            .trim()
            .trim_end_matches('.')
            .parse()
            .ok()
    };
    let purgeable = pages("Pages purgeable")?;
    let app = pages("Anonymous pages")?.saturating_sub(purgeable);
    let used = app + pages("Pages wired down")? + pages("Pages occupied by compressor")?;
    let total = total_bytes / page.max(1);
    (total > 0).then(|| (total.saturating_sub(used) as f64 / total as f64).clamp(0.0, 1.0))
}

/// `total = 2048.00M  used = 12.50M  free = ...` → used in MB.
pub fn parse_swapusage(s: &str) -> Option<f64> {
    let rest = s.split("used =").nth(1)?.split_whitespace().next()?;
    let (num, unit) = rest.split_at(rest.len().checked_sub(1)?);
    let n: f64 = num.parse().ok()?;
    match unit {
        "M" => Some(n),
        "G" => Some(n * 1024.0),
        "K" => Some(n / 1024.0),
        _ => None,
    }
}

pub fn parse_proc_loadavg(s: &str) -> Option<f64> {
    s.split_whitespace().next()?.parse().ok()
}

/// `/proc/meminfo` → (available fraction of total, swap used in MB).
pub fn parse_meminfo(s: &str) -> Option<(f64, f64)> {
    let kb = |key: &str| -> Option<f64> {
        s.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total = kb("MemTotal")?;
    if total <= 0.0 {
        return None;
    }
    let free = (kb("MemAvailable")? / total).clamp(0.0, 1.0);
    let swap = (kb("SwapTotal").unwrap_or(0.0) - kb("SwapFree").unwrap_or(0.0)).max(0.0) / 1024.0;
    Some((free, swap))
}

/// First whitespace-separated token of stdout, as a number.
pub fn parse_probe(s: &str) -> Option<f64> {
    s.split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_sysctl() {
        assert_eq!(
            parse_macos_sysctl(
                "{ 1.52 1.80 1.90 }\ntotal = 2048.00M  used = 12.50M  free = 2035.50M  (encrypted)\n"
            ),
            (Some(1.52), Some(12.5))
        );
        assert_eq!(parse_macos_sysctl("{ 0.5 0.4 0.3 }"), (Some(0.5), None));
        assert_eq!(parse_macos_sysctl("garbage"), (None, None));
    }

    #[test]
    fn vm_stat_available_counts_cached_files_as_available() {
        // A 128 GiB machine: about 63% used by apps, wired and compressed; the rest free or caching
        // files, all of it available.
        let out = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                   Pages free:                                  2073347.\n\
                   Pages wired down:                             390422.\n\
                   Pages purgeable:                               16906.\n\
                   File-backed pages:                            970725.\n\
                   Anonymous pages:                             3966706.\n\
                   Pages occupied by compressor:                 928414.\n";
        let free = parse_vm_stat(out, 128 << 30).unwrap();
        assert!((free - 0.372).abs() < 0.001, "{free}");
        // Mostly file cache (a 64 GiB mini after builds): 21% "free", 84% available.
        let cached = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                      Pages free:                                   829151.\n\
                      Pages wired down:                             123867.\n\
                      Pages purgeable:                                9218.\n\
                      File-backed pages:                           2654221.\n\
                      Anonymous pages:                              536507.\n\
                      Pages occupied by compressor:                    733.\n";
        let available = parse_vm_stat(cached, 64 << 30).unwrap();
        assert!((available - 0.845).abs() < 0.001, "{available}");
        assert_eq!(parse_vm_stat("nothing", 128 << 30), None);
        assert_eq!(parse_vm_stat(out, 0), None);
    }

    #[test]
    fn swapusage() {
        let idle = "total = 0.00M  used = 0.00M  free = 0.00M  (encrypted)";
        assert_eq!(parse_swapusage(idle), Some(0.0));
        assert_eq!(
            parse_swapusage("total = 3072.00M  used = 1536.50M  free = 1535.50M  (encrypted)"),
            Some(1536.5)
        );
        assert_eq!(
            parse_swapusage("total = 4.00G  used = 2.00G  free = 2.00G"),
            Some(2048.0)
        );
        assert_eq!(parse_swapusage("total = 1"), None);
    }

    #[test]
    fn linux_proc() {
        assert_eq!(
            parse_proc_loadavg("0.52 0.58 0.59 1/467 12345\n"),
            Some(0.52)
        );
        assert_eq!(parse_proc_loadavg(""), None);
        let meminfo = "MemTotal:       16000000 kB\nMemFree:         1000000 kB\n\
                       MemAvailable:    4000000 kB\nSwapTotal:       2097152 kB\nSwapFree:        1048576 kB\n";
        let (free, swap) = parse_meminfo(meminfo).unwrap();
        assert!((free - 0.25).abs() < 1e-9);
        assert!((swap - 1024.0).abs() < 1e-9);
        assert_eq!(parse_meminfo("MemTotal: 0 kB\nMemAvailable: 0 kB"), None);
        assert_eq!(parse_meminfo("MemFree: 1 kB"), None);
        let (_, swap) = parse_meminfo("MemTotal: 100 kB\nMemAvailable: 50 kB").unwrap();
        assert_eq!(swap, 0.0);
    }

    #[test]
    fn memory_pressure() {
        assert!(!macos_pressure(1));
        assert!(macos_pressure(2) && macos_pressure(4));
        let calm = "some avg10=0.00 avg60=0.10 avg300=0.00 total=123\n\
                    full avg10=0.00 avg60=0.00 avg300=0.00 total=0\n";
        assert_eq!(parse_psi_memory(calm), Some(false));
        let tight = "some avg10=23.51 avg60=8.00 avg300=1.00 total=99\nfull avg10=9.00 avg60=0 avg300=0 total=1\n";
        assert_eq!(parse_psi_memory(tight), Some(true));
        assert_eq!(parse_psi_memory("some avg10=10.00 avg60=0"), Some(false));
        assert_eq!(parse_psi_memory("garbage"), None);
    }

    #[test]
    fn probe_output() {
        assert_eq!(parse_probe("3.5\n"), Some(3.5));
        assert_eq!(parse_probe("  7 extra"), Some(7.0));
        assert_eq!(parse_probe("nan"), None);
        assert_eq!(parse_probe("abc"), None);
        assert_eq!(parse_probe(""), None);
    }

    #[tokio::test]
    async fn sample_reports_cores_and_custom_probe() {
        let probe = vec!["sh".into(), "-c".into(), "echo 4.25".into()];
        let load = sample_load(Some(&probe)).await;
        assert_eq!(load.custom, Some(4.25));
        assert!(load.cores > 0);
        let failing = vec!["sh".into(), "-c".into(), "exit 1".into()];
        assert_eq!(sample_load(Some(&failing)).await.custom, None);
        assert_eq!(sample_load(None).await.custom, None);
    }
}
