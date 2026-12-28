// Temporary (#487): starts about N processes a second: half end at once, half live 20 ms.
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
fn main() {
    let rate: u32 = std::env::args().nth(1).unwrap().parse().unwrap();
    let threads = 32;
    for i in 0..threads {
        std::thread::spawn(move || {
            let every = Duration::from_secs(1) * threads / rate;
            let mut next = Instant::now() + every * i / threads;
            for n in 0u32.. {
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                next += every;
                let mut c = if n % 2 == 0 { Command::new("true") } else { Command::new("sleep") };
                if n % 2 == 1 { c.arg("0.02"); }
                let _ = c.stdout(Stdio::null()).status();
            }
        });
    }
    std::thread::sleep(Duration::from_secs(1200));
}
