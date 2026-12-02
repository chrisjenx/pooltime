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
    let sysctl = run(&[
        "sysctl".into(),
        "-n".into(),
        "vm.loadavg".into(),
        "hw.ncpu".into(),
    ])
    .await;
    let (load1, cores) = match sysctl.as_deref().map(parse_macos_sysctl) {
        Some((l, c)) => (l, c),
        None => (None, None),
    };
    let vm = run(&["vm_stat".into()]).await;
    let memsize = run(&["sysctl".into(), "-n".into(), "hw.memsize".into()]).await;
    let swap = run(&["sysctl".into(), "-n".into(), "vm.swapusage".into()]).await;
    Load {
        cores: cores.unwrap_or(0),
        load1,
        mem_free: vm
            .as_deref()
            .zip(memsize.as_deref().and_then(|m| m.trim().parse().ok()))
            .and_then(|(vm, total)| parse_vm_stat(vm, total)),
        swap_used_mb: swap.as_deref().and_then(parse_swapusage),
        custom: None,
    }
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
    }
}

/// `sysctl -n vm.loadavg hw.ncpu` prints `{ 1.52 1.80 1.90 }` then the core count.
pub fn parse_macos_sysctl(s: &str) -> (Option<f64>, Option<u32>) {
    let mut lines = s.lines();
    let load1 = lines.next().and_then(|l| {
        l.trim()
            .trim_start_matches('{')
            .split_whitespace()
            .next()
            .and_then(|n| n.parse().ok())
    });
    let cores = lines.find_map(|l| l.trim().parse().ok());
    (load1, cores)
}

/// Free memory as Activity Monitor counts it, from `vm_stat` and `hw.memsize` (bytes): what is
/// neither used (app memory, wired, compressed) nor caching files. `memory_pressure`'s "free
/// percentage" counts most of that as reclaimable and reads far higher.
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
    let cached = pages("File-backed pages")? + purgeable;
    let total = total_bytes / page.max(1);
    (total > 0).then(|| (total.saturating_sub(used + cached) as f64 / total as f64).clamp(0.0, 1.0))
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
            parse_macos_sysctl("{ 1.52 1.80 1.90 }\n10\n"),
            (Some(1.52), Some(10))
        );
        assert_eq!(parse_macos_sysctl("{ 0.5 0.4 0.3 }"), (Some(0.5), None));
        assert_eq!(parse_macos_sysctl("garbage"), (None, None));
    }

    #[test]
    fn vm_stat_free_is_what_is_neither_used_nor_caching_files() {
        // A 128 GiB machine with about a quarter free (Activity Monitor's numbers).
        let out = "Mach Virtual Memory Statistics: (page size of 16384 bytes)\n\
                   Pages free:                                  2073347.\n\
                   Pages wired down:                             390422.\n\
                   Pages purgeable:                               16906.\n\
                   File-backed pages:                            970725.\n\
                   Anonymous pages:                             3966706.\n\
                   Pages occupied by compressor:                 928414.\n";
        let free = parse_vm_stat(out, 128 << 30).unwrap();
        assert!((free - 0.254).abs() < 0.001, "{free}");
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
