//! `plugin.toml`: what a plugin is, how to run it and which capabilities it asks for.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use serde::Deserialize;

/// Protocol versions this host speaks.
pub const SUPPORTED_PROTOCOLS: &[u32] = &[pooltime_plugin::PROTOCOL_VERSION];

pub const FILE: &str = "plugin.toml";

/// A validated manifest. `command` is ready to spawn (relative paths resolved).
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub protocol: u32,
    pub command: Vec<String>,
    pub capabilities: Vec<String>,
    /// The plugin's directory (the child's working directory).
    pub dir: PathBuf,
}

#[derive(Deserialize)]
struct Raw {
    name: Option<String>,
    version: Option<String>,
    #[serde(default)]
    description: String,
    protocol: Option<u32>,
    command: Option<Vec<String>>,
    #[serde(default)]
    capabilities: Vec<String>,
}

impl Manifest {
    /// Read and validate `dir/plugin.toml`.
    pub fn load(dir: &Path) -> anyhow::Result<Manifest> {
        let path = dir.join(FILE);
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("read {} (a plugin directory has one)", path.display()))?;
        Self::parse(&text, dir).with_context(|| format!("invalid {}", path.display()))
    }

    /// Validate manifest `text` of the plugin in `dir`.
    pub fn parse(text: &str, dir: &Path) -> anyhow::Result<Manifest> {
        let raw: Raw = toml::from_str(text).context("not valid TOML")?;
        let name = raw.name.context("`name` is missing")?;
        if !super::valid_name(&name) {
            bail!("name {name:?} is invalid: use 1-32 characters of a-z, 0-9 and `-`");
        }
        let version = raw.version.context("`version` is missing")?;
        if version.trim().is_empty() {
            bail!("`version` is empty");
        }
        let protocol = raw.protocol.context("`protocol` is missing")?;
        if !SUPPORTED_PROTOCOLS.contains(&protocol) {
            bail!("protocol {protocol} is not supported by this pooltime (it speaks {SUPPORTED_PROTOCOLS:?}); update pooltime or the plugin");
        }
        let command = raw.command.context("`command` is missing")?;
        if command.first().is_none_or(|c| c.trim().is_empty()) {
            bail!("`command` must name a program, e.g. [\"python3\", \"plugin.py\"]");
        }
        let mut caps = Vec::new();
        for c in raw.capabilities {
            if !pooltime_plugin::caps::ALL.contains(&c.as_str()) {
                bail!(
                    "unknown capability {c:?} (known: {})",
                    pooltime_plugin::caps::ALL.join(", ")
                );
            }
            if !caps.contains(&c) {
                caps.push(c);
            }
        }
        Ok(Manifest {
            name,
            version,
            description: raw.description,
            protocol,
            command: resolve_command(&command, dir),
            capabilities: caps,
            dir: dir.to_path_buf(),
        })
    }

    /// Capabilities the manifest asks for that `grant` lacks.
    pub fn missing_from(&self, grant: &[String]) -> Vec<String> {
        self.capabilities
            .iter()
            .filter(|c| !grant.contains(c))
            .cloned()
            .collect()
    }
}

/// Relative paths resolve against the manifest's directory: the program when it names a path
/// (`./run`, `bin/run`) or a file in that directory, and arguments that start with `./` or `../`.
/// A bare program name not in the directory (`python3`) is looked up on `PATH`.
fn resolve_command(command: &[String], dir: &Path) -> Vec<String> {
    let join = |s: &str| dir.join(s).to_string_lossy().into_owned();
    command
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let rel = !Path::new(c).is_absolute();
            let program_path = i == 0 && (c.contains('/') || dir.join(c).is_file());
            let arg_path = i > 0 && (c.starts_with("./") || c.starts_with("../"));
            if rel && (program_path || arg_path) {
                join(c)
            } else {
                c.clone()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
name = "session-log"
version = "0.1.0"
description = "Logs waiting sessions"
protocol = 1
command = ["python3", "plugin.py", "./conf.json"]
capabilities = ["sessions:read", "sessions:peek"]
"#;

    #[test]
    fn parses_and_resolves_relative_paths() {
        let m = Manifest::parse(OK, Path::new("/opt/p")).unwrap();
        assert_eq!(m.name, "session-log");
        assert_eq!(m.capabilities, ["sessions:read", "sessions:peek"]);
        assert_eq!(m.command, ["python3", "plugin.py", "/opt/p/./conf.json"]);
        let m = Manifest::parse(
            &OK.replace(
                r#"["python3", "plugin.py", "./conf.json"]"#,
                r#"["bin/run"]"#,
            ),
            Path::new("/opt/p"),
        )
        .unwrap();
        assert_eq!(m.command, ["/opt/p/bin/run"]);
    }

    #[test]
    fn a_program_file_in_the_directory_is_used_over_path() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("run"), "").unwrap();
        let m = Manifest::parse(&OK.replace("\"python3\", ", "\"run\", "), d.path()).unwrap();
        assert_eq!(m.command[0], d.path().join("run").to_string_lossy());
    }

    #[test]
    fn errors_say_what_is_wrong() {
        for (from, to, want) in [
            ("name = \"session-log\"\n", "", "`name` is missing"),
            ("\"session-log\"", "\"Session Log\"", "invalid"),
            ("version = \"0.1.0\"\n", "", "`version` is missing"),
            (
                "protocol = 1",
                "protocol = 9",
                "protocol 9 is not supported",
            ),
            (
                r#"["python3", "plugin.py", "./conf.json"]"#,
                "[]",
                "must name a program",
            ),
            (
                "\"sessions:peek\"",
                "\"sessions:all\"",
                "unknown capability",
            ),
            ("name =", "name ==", "not valid TOML"),
        ] {
            let text = OK.replace(from, to);
            let e = format!("{:#}", Manifest::parse(&text, Path::new("/p")).unwrap_err());
            assert!(e.contains(want), "{want}: {e}");
        }
    }

    #[test]
    fn load_names_the_file() {
        let d = tempfile::tempdir().unwrap();
        let e = format!("{:#}", Manifest::load(d.path()).unwrap_err());
        assert!(e.contains("plugin.toml"), "{e}");
        std::fs::write(d.path().join(FILE), "name = 1").unwrap();
        let e = format!("{:#}", Manifest::load(d.path()).unwrap_err());
        assert!(e.contains("invalid") && e.contains("plugin.toml"), "{e}");
    }

    #[test]
    fn missing_capabilities_are_listed() {
        let m = Manifest::parse(OK, Path::new("/p")).unwrap();
        assert_eq!(m.missing_from(&["sessions:read".into()]), ["sessions:peek"]);
        assert!(m
            .missing_from(&["sessions:peek".into(), "sessions:read".into()])
            .is_empty());
    }
}
