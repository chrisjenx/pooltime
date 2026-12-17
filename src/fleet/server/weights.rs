//! Project weights for placement: `[fleet.weights]` in `config.toml`, read again whenever the
//! file changes (by hand, `pooltime server weights --set`, or an Apply from a view).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::SystemTime;

use serde::Deserialize;

use super::placement::Weights;
use crate::config::ProjectWeight;

/// `config.toml` as far as the weights go.
#[derive(Default, Deserialize)]
struct FileOnly {
    #[serde(default)]
    fleet: FleetOnly,
}

#[derive(Default, Deserialize)]
struct FleetOnly {
    #[serde(default)]
    weights: BTreeMap<String, ProjectWeight>,
}

/// `[fleet.weights]` of the config file text.
pub fn parse(text: &str) -> anyhow::Result<Weights> {
    let f: FileOnly = toml::from_str(text)?;
    Ok(crate::config::weight_map(&f.fleet.weights))
}

/// The weights from `config.toml`, re-read when its modification time changes. A file that
/// can't be read or parsed keeps the weights it last had.
pub struct WeightsFile {
    path: Option<PathBuf>,
    seen: Option<SystemTime>,
    weights: Weights,
}

impl WeightsFile {
    /// `weights` (from the config the server started with) until `path` changes.
    pub fn new(path: Option<PathBuf>, weights: Weights) -> WeightsFile {
        let seen = path
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok()?.modified().ok());
        WeightsFile {
            path,
            seen,
            weights,
        }
    }

    /// The current weights, and whether they changed since the last call.
    pub fn current(&mut self) -> (&Weights, bool) {
        let Some(path) = &self.path else {
            return (&self.weights, false);
        };
        let mtime = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
        if mtime == self.seen {
            return (&self.weights, false);
        }
        self.seen = mtime;
        let read = match std::fs::read_to_string(path) {
            Ok(text) => parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Weights::new()),
            Err(e) => Err(e.into()),
        };
        match read {
            Ok(w) if w != self.weights => {
                self.weights = w;
                (&self.weights, true)
            }
            Ok(_) => (&self.weights, false),
            Err(e) => {
                tracing::warn!(error = %format!("{e:#}"), "fleet weights: config.toml unreadable; keeping the last weights");
                (&self.weights, false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_classes_and_numbers_and_ignores_the_rest() {
        let w = parse(
            "port = 3460\n[fleet]\nenabled = true\n[fleet.weights]\n\"haynet-app\" = \"heavy\"\n\
             \"acme/rv-routing\" = 2\npooltime = \"light\"\nodd = 1.5\n",
        )
        .unwrap();
        assert_eq!(w["haynet-app"], 3.0);
        assert_eq!(w["acme/rv-routing"], 2.0);
        assert_eq!(w["pooltime"], 1.0);
        assert_eq!(w["odd"], 1.5);
        assert!(parse("[fleet.weights]\nx = \"huge\"\n").is_err());
        assert!(parse("[fleet.weights]\nx = 0\n").is_err());
        assert!(parse("[fleet.weights]\nx = 11\n").is_err());
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn rereads_the_file_when_it_changes_and_keeps_the_last_on_a_bad_one() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("config.toml");
        std::fs::write(&path, "[fleet.weights]\napp = \"heavy\"\n").unwrap();
        let mut f = WeightsFile::new(Some(path.clone()), Weights::from([("app".into(), 3.0)]));
        assert_eq!(f.current(), (&Weights::from([("app".into(), 3.0)]), false));
        let bump = |secs: u64| {
            let t = SystemTime::now() + std::time::Duration::from_secs(secs);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        std::fs::write(&path, "[fleet.weights]\napp = \"light\"\n").unwrap();
        bump(10);
        let (w, changed) = f.current();
        assert!(changed);
        assert_eq!(w["app"], 1.0);
        std::fs::write(&path, "[fleet.weights]\napp = \"nope\"\n").unwrap();
        bump(20);
        assert_eq!(
            f.current().0["app"],
            1.0,
            "a bad file keeps the last weights"
        );
        std::fs::remove_file(&path).unwrap();
        assert!(f.current().0.is_empty(), "no file: no weights");
        let mut none = WeightsFile::new(None, Weights::from([("x".into(), 2.0)]));
        assert_eq!(none.current().0["x"], 2.0);
    }
}
