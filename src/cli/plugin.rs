//! `pooltime plugin list|install|enable|disable|logs|run|exec`: manage plugins in `config.toml`
//! (the daemon picks changes up within seconds), read their logs, and run one in the foreground.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use clap::Subcommand;

use crate::config::{Config, Paths};
use crate::plugins::builtin::{self, builtins};
use crate::plugins::config::PluginEntry;
use crate::plugins::manifest::Manifest;
use crate::plugins::supervisor::{HostEnv, Running, Status, Timing};

#[derive(Debug, Subcommand)]
pub enum PluginCmd {
    /// Built-in and configured plugins: enabled, state, restarts, grant.
    List,
    /// Validate DIR/plugin.toml, show the capabilities it asks for and record it (disabled).
    Install {
        /// The plugin's directory (with plugin.toml).
        dir: PathBuf,
        /// Enable it too.
        #[arg(long)]
        enable: bool,
    },
    /// Enable a plugin (a built-in is granted the capabilities it asks for).
    Enable { name: String },
    /// Disable a plugin (the daemon stops it).
    Disable { name: String },
    /// Show a plugin's log.
    Logs {
        name: String,
        /// Keep printing new lines.
        #[arg(short = 'f', long)]
        follow: bool,
        /// Show the last N lines.
        #[arg(short = 'n', long, default_value_t = 50)]
        lines: usize,
    },
    /// Run one plugin in the foreground with this machine's session source (Ctrl-C stops it).
    Run { name: String },
    /// Run a built-in plugin's code on stdin/stdout (what the host spawns).
    #[command(hide = true)]
    Exec { name: String },
}

pub async fn run(paths: &Paths, cmd: PluginCmd) -> anyhow::Result<i32> {
    match cmd {
        PluginCmd::List => list(paths),
        PluginCmd::Install { dir, enable } => install(paths, &dir, enable),
        PluginCmd::Enable { name } => set_enabled(paths, &name, true),
        PluginCmd::Disable { name } => set_enabled(paths, &name, false),
        PluginCmd::Logs {
            name,
            follow,
            lines,
        } => logs(paths, &name, follow, lines).await,
        PluginCmd::Run { name } => run_one(paths, &name).await,
        PluginCmd::Exec { name } => exec(&name).await,
    }
}

const PICKED_UP: &str = "The running daemon picks this up within a few seconds.";

fn list(paths: &Paths) -> anyhow::Result<i32> {
    let cfg = Config::load(paths)?;
    let mut rows: Vec<[String; 6]> = Vec::new();
    let mut names: Vec<String> = builtins().iter().map(|b| b.name.to_owned()).collect();
    for n in cfg.plugins.entries.keys() {
        if !names.contains(n) {
            names.push(n.clone());
        }
    }
    if names.is_empty() {
        println!("No plugins. Install one with `pooltime plugin install DIR`.");
        return Ok(0);
    }
    for name in names {
        let entry = cfg.plugins.entries.get(&name);
        let kind = match entry.and_then(|e| e.path.as_ref()) {
            Some(p) => p.display().to_string(),
            None if builtin::find(builtins(), &name).is_some() => "built-in".into(),
            None => "(missing path)".into(),
        };
        let enabled = entry.is_some_and(|e| e.enabled);
        let status = Status::read(paths, &name);
        let state = match &status {
            Some(s) if s.state == "running" && !s.pid.is_some_and(alive) => "not running".into(),
            Some(s) => s.state.clone(),
            None => "-".into(),
        };
        let grant = entry
            .map(|e| e.grant.join(","))
            .filter(|g| !g.is_empty())
            .unwrap_or_else(|| "-".into());
        rows.push([
            name,
            if enabled { "yes" } else { "no" }.into(),
            state,
            status.map_or("-".into(), |s| s.restarts.to_string()),
            grant,
            kind,
        ]);
    }
    let head = ["NAME", "ENABLED", "STATE", "RESTARTS", "GRANT", "FROM"];
    let mut w = [0usize; 6];
    for r in rows
        .iter()
        .map(|r| r.each_ref().map(|s| s.as_str()))
        .chain([head])
    {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(c.chars().count());
        }
    }
    let line = |r: [&str; 6]| {
        let cells: Vec<String> = r
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{c:<width$}", width = w[i]))
            .collect();
        println!("{}", cells.join("  ").trim_end());
    };
    line(head);
    for r in &rows {
        line(r.each_ref().map(|s| s.as_str()));
    }
    for (name, _) in cfg.plugins.enabled() {
        if let Some(e) = Status::read(paths, name).and_then(|s| (s.state == "failed").then_some(s))
        {
            println!(
                "\n{name}: {}",
                e.last_error.unwrap_or_else(|| "failed".into())
            );
        }
    }
    Ok(0)
}

fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0 && unsafe { libc::kill(pid as i32, 0) } == 0
}

fn install(paths: &Paths, dir: &Path, enable: bool) -> anyhow::Result<i32> {
    let dir = dir
        .canonicalize()
        .with_context(|| format!("no directory {}", dir.display()))?;
    let m = Manifest::load(&dir)?;
    if builtin::find(builtins(), &m.name).is_some() {
        bail!(
            "{} is the name of a built-in plugin; rename the plugin in its plugin.toml",
            m.name
        );
    }
    let mut cfg = Config::load_file(paths)?;
    let entry = cfg.plugins.entries.entry(m.name.clone()).or_default();
    entry.path = Some(dir.clone());
    entry.grant = m.capabilities.clone();
    entry.enabled = enable || entry.enabled;
    let enabled = entry.enabled;
    cfg.save(paths)?;
    println!("{} {}: {}", m.name, m.version, m.description);
    print_capabilities(&m.capabilities);
    if enabled {
        println!("Installed and enabled {}. {PICKED_UP}", m.name);
    } else {
        println!(
            "Installed {} (disabled). Start it with `pooltime plugin enable {}`.",
            m.name, m.name
        );
    }
    Ok(0)
}

fn print_capabilities(caps: &[String]) {
    if caps.is_empty() {
        println!("It asks for no capabilities.");
    } else {
        println!("Granted the capabilities it asks for: {}", caps.join(", "));
    }
}

fn set_enabled(paths: &Paths, name: &str, on: bool) -> anyhow::Result<i32> {
    let mut cfg = Config::load_file(paths)?;
    let known = || {
        let b: Vec<&str> = builtins().iter().map(|b| b.name).collect();
        let b = if b.is_empty() {
            "none".to_string()
        } else {
            b.join(", ")
        };
        format!("no plugin {name}: install it with `pooltime plugin install DIR` (built-ins: {b})")
    };
    if !on {
        let Some(e) = cfg.plugins.entries.get_mut(name) else {
            bail!(known());
        };
        e.enabled = false;
        cfg.save(paths)?;
        println!("Disabled {name}. {PICKED_UP}");
        return Ok(0);
    }
    let path = cfg.plugins.entries.get(name).and_then(|e| e.path.clone());
    let caps = match (&path, builtin::find(builtins(), name)) {
        (Some(dir), _) => Manifest::load(dir)?.capabilities,
        (None, Some(b)) => b.capability_list(),
        (None, None) => bail!(known()),
    };
    let entry = cfg
        .plugins
        .entries
        .entry(name.to_owned())
        .or_insert_with(PluginEntry::default);
    let added: Vec<String> = caps
        .iter()
        .filter(|c| !entry.grant.contains(c))
        .cloned()
        .collect();
    entry.grant = caps.clone();
    entry.enabled = true;
    cfg.save(paths)?;
    if !added.is_empty() && path.is_some() {
        println!("It now asks for {} too.", added.join(", "));
    }
    print_capabilities(&caps);
    println!("Enabled {name}. {PICKED_UP}");
    Ok(0)
}

/// The last `n` lines of `text`.
fn tail(text: &str, n: usize) -> Vec<&str> {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

async fn logs(paths: &Paths, name: &str, follow: bool, n: usize) -> anyhow::Result<i32> {
    let path = crate::plugins::log_path(paths, name);
    if !path.exists() && builtin::find(builtins(), name).is_none() {
        // A plugin that was taken out of the config keeps its log.
        if !Config::load(paths)?.plugins.entries.contains_key(name) {
            bail!("no plugin {name} (see `pooltime plugin list`)");
        }
    }
    let text = match std::fs::read(&path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(_) if follow => String::new(),
        Err(_) => {
            eprintln!("No log for {name} yet ({}).", path.display());
            return Ok(0);
        }
    };
    let mut out = std::io::stdout();
    for l in tail(&text, n) {
        writeln!(out, "{l}")?;
    }
    if !follow {
        return Ok(0);
    }
    let mut pos = text.len() as u64;
    loop {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let Ok(mut f) = std::fs::File::open(&path) else {
            continue;
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len < pos {
            // Rotated: start over at the new file.
            pos = 0;
        }
        if len > pos {
            f.seek(SeekFrom::Start(pos))?;
            let mut buf = Vec::new();
            f.read_to_end(&mut buf)?;
            pos += buf.len() as u64;
            out.write_all(&buf)?;
            out.flush()?;
        }
    }
}

async fn run_one(paths: &Paths, name: &str) -> anyhow::Result<i32> {
    let cfg = Config::load(paths)?;
    let Some(entry) = cfg.plugins.entries.get(name).cloned() else {
        if builtin::find(builtins(), name).is_some() {
            bail!("{name} is not configured: `pooltime plugin enable {name}` grants it first");
        }
        bail!("no plugin {name}: `pooltime plugin install DIR` first");
    };
    paths.ensure()?;
    let server = crate::plugins::source::select::FleetServerRef::configured(paths, &cfg);
    let opened = crate::plugins::source::open(
        cfg.plugins.source,
        paths,
        server.as_ref(),
        &format!("plugins:run-{name}"),
    )?;
    eprintln!(
        "Running {name} (session source: {}); Ctrl-C stops it. Log: {}",
        opened.kind,
        crate::plugins::log_path(paths, name).display()
    );
    let timing = Timing::default();
    let env = Arc::new(HostEnv {
        paths: paths.clone(),
        hub: crate::plugins::hub::Hub::new(opened.source),
        services: Arc::new(crate::plugins::conn::SystemServices {
            paths: paths.clone(),
        }),
        timing: timing.clone(),
        exe: std::env::current_exe().context("find the pooltime binary")?,
        builtins: builtins(),
        echo: true,
    });
    let running = Running::spawn(env, name.to_owned(), entry);
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
    eprintln!("Stopping {name}...");
    running.stop(&timing).await;
    Ok(0)
}

async fn exec(name: &str) -> anyhow::Result<i32> {
    let b =
        builtin::find(builtins(), name).with_context(|| format!("no built-in plugin {name}"))?;
    (b.run)().await?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_keeps_the_last_lines() {
        assert_eq!(tail("a\nb\nc\n", 2), ["b", "c"]);
        assert_eq!(tail("a", 5), ["a"]);
        assert!(tail("", 3).is_empty());
    }
}
