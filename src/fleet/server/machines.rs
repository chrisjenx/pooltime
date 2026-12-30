//! `[fleet.machines."NAME"]` in the server's `config.toml`: what the server sets for one machine.
//! So far its cleanup times, which its agent takes from the answer to each report
//! ([`crate::fleet::proto::ReportAnswer::cleanup`]). Changed with `pooltime server cleanup`; a
//! running server reads the file again ([`super::weights::WeightsFile`]).

use anyhow::Context;

use crate::fleet::proto::CleanupTimes;

/// Change `machine`'s cleanup times in `paths`' `config.toml`: each key set, or with `None` left
/// to the machine again. The rest of the file stays as it is.
pub fn write_cleanup(
    paths: &crate::config::Paths,
    machine: &str,
    changes: &[(String, Option<u64>)],
) -> anyhow::Result<()> {
    let machine = machine.trim();
    anyhow::ensure!(!machine.is_empty(), "name a machine");
    // Every change is checked before any is written.
    let mut check = CleanupTimes::default();
    for (key, value) in changes {
        check.set(key, *value).map_err(anyhow::Error::msg)?;
    }
    super::weights::rewrite(paths, |text| edit_cleanup(text, machine, changes))
}

fn edit_cleanup(
    text: &str,
    machine: &str,
    changes: &[(String, Option<u64>)],
) -> anyhow::Result<String> {
    use toml_edit::{DocumentMut, Item, Table, TableLike};
    /// The table `name` in `t`, made when it isn't there. One that holds only tables gets no
    /// heading of its own.
    fn table<'a>(
        t: &'a mut dyn TableLike,
        name: &str,
        heading: bool,
    ) -> anyhow::Result<&'a mut dyn TableLike> {
        if t.get(name).is_none() {
            let mut new = Table::new();
            new.set_implicit(!heading);
            t.insert(name, Item::Table(new));
        }
        t.get_mut(name)
            .and_then(Item::as_table_like_mut)
            .with_context(|| format!("{name} is not a table"))
    }
    let mut doc: DocumentMut = text.parse()?;
    let fleet = table(doc.as_table_mut(), "fleet", false)?;
    let machines = table(fleet, "machines", false)?;
    let one = table(machines, machine, false)?;
    let times = table(one, "cleanup", true)?;
    for (key, value) in changes {
        match value {
            Some(v) => {
                times.insert(key, toml_edit::value(i64::try_from(*v)?));
            }
            None => {
                times.remove(key);
            }
        }
    }
    // What holds nothing any more goes too, unless a comment stands above it.
    drop_empty(one, "cleanup");
    drop_empty(machines, machine);
    drop_empty(fleet, "machines");
    Ok(doc.to_string())
}

fn drop_empty(t: &mut dyn toml_edit::TableLike, name: &str) {
    let Some(item) = t.get(name) else { return };
    let empty = item.as_table_like().is_some_and(|t| t.is_empty());
    let above = item.as_table().and_then(|t| t.decor().prefix());
    if empty && !above.is_some_and(|p| p.as_str().is_none_or(|p| p.contains('#'))) {
        t.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Paths};

    fn set(key: &str, v: u64) -> (String, Option<u64>) {
        (key.into(), Some(v))
    }

    fn times(paths: &Paths, machine: &str) -> Option<CleanupTimes> {
        let cfg = Config::load_file(paths).unwrap().fleet;
        cfg.machines.get(machine).map(|m| m.cleanup)
    }

    #[test]
    fn times_are_written_changed_and_cleared_and_the_rest_stays() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        let before = "# mine\nport = 3999\n\n[fleet]\nenabled = true # yes\n\n\
                      [fleet.weights]\napp = \"heavy\"\n";
        std::fs::write(&paths.config, before).unwrap();
        let first = [set("unclaimed_hours", 1), set("old_days", 1)];
        write_cleanup(&paths, "mini.a", &first).unwrap();
        write_cleanup(&paths, "mini-b", &[set("worktree_idle_hours", 4)]).unwrap();
        let text = std::fs::read_to_string(&paths.config).unwrap();
        assert!(text.starts_with(before), "{text}");
        assert!(
            text.contains("[fleet.machines.\"mini.a\".cleanup]\n"),
            "{text}"
        );
        let a = times(&paths, "mini.a").unwrap();
        assert_eq!(a.to_string(), "unclaimed_hours=1, old_days=1");
        assert_eq!(
            times(&paths, "mini-b").unwrap().worktree_idle_hours,
            Some(4)
        );
        let change = [("old_days".into(), None), set("unclaimed_hours", 2)];
        write_cleanup(&paths, "mini.a", &change).unwrap();
        let a = times(&paths, "mini.a").unwrap();
        assert_eq!(a.to_string(), "unclaimed_hours=2");
        for (machine, key) in [
            ("mini.a", "unclaimed_hours"),
            ("mini-b", "worktree_idle_hours"),
        ] {
            write_cleanup(&paths, machine, &[(key.into(), None)]).unwrap();
        }
        let text = std::fs::read_to_string(&paths.config).unwrap();
        assert_eq!(text.trim_end(), before.trim_end(), "nothing is left behind");
    }

    #[test]
    fn a_time_that_cant_be_meant_or_isnt_one_changes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        for (key, v) in [
            ("unclaimed_hours", 0),
            ("old_days", CleanupTimes::MAX + 1),
            ("enabled", 1),
        ] {
            let changes = [set("worktree_idle_hours", 4), set(key, v)];
            assert!(write_cleanup(&paths, "mini", &changes).is_err(), "{key}");
        }
        assert!(write_cleanup(&paths, " ", &[set("old_days", 1)]).is_err());
        assert!(!paths.config.exists());
        // Written by hand: what can't be meant is left to the machine.
        // One that is too long is the longest there is, not the machine's own shorter one.
        let odd = "[fleet.machines.mini.cleanup]\nunclaimed_hours = 0\nold_days = 100000\n";
        std::fs::write(&paths.config, odd).unwrap();
        let t = times(&paths, "mini").unwrap().valid();
        assert_eq!(t.to_string(), "old_days=8760");
        // Off is a setting for this one.
        write_cleanup(&paths, " mini ", &[set("build_output_hours", 0)]).unwrap();
        let t = times(&paths, "mini").unwrap().valid();
        assert_eq!(t.build_output_hours, Some(0));
    }

    #[test]
    fn comments_above_a_section_outlast_it() {
        let text = "[fleet]\nport = 1\n\n# later:\n# [fleet.push]\n\
                    [fleet.machines.mini.cleanup]\nold_days = 1\n";
        let left = edit_cleanup(text, "mini", &[("old_days".into(), None)]).unwrap();
        assert!(left.contains("# later:\n# [fleet.push]\n"), "{left}");
        assert!(!left.contains("old_days"));
        assert!(toml::from_str::<Config>(&left).is_ok());
    }
}
