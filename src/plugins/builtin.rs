//! Plugins compiled into the pooltime binary. A built-in runs like any other plugin: the host
//! spawns `<pooltime> plugin exec <name>`, which runs [`Builtin::run`] on stdio, so it too can
//! use only the public protocol.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use super::manifest::Manifest;

pub type RunFn = fn() -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

pub struct Builtin {
    pub name: &'static str,
    pub version: &'static str,
    pub description: &'static str,
    pub capabilities: &'static [&'static str],
    /// The plugin's code, talking the protocol on stdin/stdout.
    pub run: RunFn,
}

impl Builtin {
    /// Its manifest: `exe plugin exec <name>`, run in `dir`.
    pub fn manifest(&self, exe: &Path, dir: &Path) -> Manifest {
        Manifest {
            name: self.name.into(),
            version: self.version.into(),
            description: self.description.into(),
            protocol: pooltime_plugin::PROTOCOL_VERSION,
            command: vec![
                exe.to_string_lossy().into_owned(),
                "plugin".into(),
                "exec".into(),
                self.name.into(),
            ],
            capabilities: self.capabilities.iter().map(|c| c.to_string()).collect(),
            dir: dir.to_path_buf(),
        }
    }

    pub fn capability_list(&self) -> Vec<String> {
        self.capabilities.iter().map(|c| c.to_string()).collect()
    }
}

/// Every built-in plugin.
pub fn builtins() -> &'static [Builtin] {
    &[Builtin {
        name: pooltime_plugin_slack::NAME,
        version: pooltime_plugin_slack::VERSION,
        description: pooltime_plugin_slack::DESCRIPTION,
        capabilities: pooltime_plugin_slack::CAPABILITIES,
        run: run_slack,
    }]
}

/// Claude Jobs: waiting sessions as Slack DMs (`docs/plugins-slack.md`).
fn run_slack() -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
    Box::pin(pooltime_plugin_slack::main_stdio())
}

/// The built-in called `name` in `list`.
pub fn find<'a>(list: &'a [Builtin], name: &str) -> Option<&'a Builtin> {
    list.iter().find(|b| b.name == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run() -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
        Box::pin(async { Ok(()) })
    }

    #[test]
    fn a_builtin_runs_as_pooltime_plugin_exec() {
        let b = Builtin {
            name: "demo",
            version: "1.0.0",
            description: "d",
            capabilities: &["sessions:read"],
            run,
        };
        let m = b.manifest(Path::new("/bin/pooltime"), Path::new("/data"));
        assert_eq!(m.command, ["/bin/pooltime", "plugin", "exec", "demo"]);
        assert_eq!(m.capabilities, ["sessions:read"]);
        assert!(find(std::slice::from_ref(&b), "demo").is_some());
        assert!(
            find(builtins(), "slack").is_some(),
            "Claude Jobs ships built in"
        );
        for b in builtins() {
            assert!(super::super::valid_name(b.name), "{}", b.name);
            for c in b.capabilities {
                assert!(pooltime_plugin::caps::ALL.contains(c), "{c}");
            }
        }
    }
}
