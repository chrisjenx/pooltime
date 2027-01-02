use super::*;

/// `config.toml` comes back to the byte (but for a missing last line end), whatever was in it,
/// unless its owner added to what was put there.
#[test]
fn the_pools_settings_come_back_as_they_were() {
    for was in [
        "",
        "port = 4000\n",
        "# mine\nport = 4000 # here\n\n[anthropic]\nusage_refresh = false\n",
        "[anthropic]\nusage_refresh = false\n\n\n# the end\n",
        "port = 4000",
    ] {
        for port in [3470, 4001] {
            let on = switch_on(was, port).unwrap();
            let cfg: Config = toml::from_str(&on).unwrap();
            assert!(cfg.fleet.enabled && cfg.fleet.bind.is_loopback(), "{on}");
            assert_eq!(cfg.fleet.port, port);
            assert_eq!(
                switch_off(&on).unwrap().trim_end_matches('\n'),
                was.trim_end_matches('\n'),
                "{was:?}"
            );
            if was.ends_with('\n') {
                assert_eq!(switch_off(&on).unwrap(), was);
            }
        }
    }
    let more = switch_on("", 3470).unwrap() + "start_on = \"any\"\n";
    let off: Config = toml::from_str(&switch_off(&more).unwrap()).unwrap();
    assert!(!off.fleet.enabled);
    assert_eq!(off.fleet.start_on.as_str(), "any");
}

#[test]
fn a_profiles_file_comes_back_to_the_byte_unless_it_was_changed_since() {
    let d = tempfile::tempdir().unwrap();
    let (f, fleet) = (d.path().join("settings.json"), d.path().join("fleet"));
    std::fs::create_dir_all(&fleet).unwrap();
    let odd = "{ \"a\":1 }";
    for (was, left, is) in [
        (None, "{}\n", None),
        (None, "{\"b\": 2}\n", Some("{\"b\": 2}\n")),
        (
            Some("{\n  \"a\": 1\n}\n"),
            "{\n  \"a\": 1\n}\n",
            Some("{\n  \"a\": 1\n}\n"),
        ),
        (
            Some(odd),
            "{\n  \"a\": 1,\n  \"mcpServers\": {}\n}\n",
            Some(odd),
        ),
        (Some(odd), "{\n  \"a\": 2\n}\n", Some("{\n  \"a\": 2\n}\n")),
    ] {
        match was {
            Some(t) => std::fs::write(&f, t).unwrap(),
            None => drop(std::fs::remove_file(&f)),
        }
        let (_, before) = as_it_is(&f, &fleet, "kept.json").unwrap();
        std::fs::write(&f, left).unwrap();
        // Twice: a try that stopped after it is done again.
        for _ in 0..2 {
            as_it_was(&f, &before, &fleet).unwrap();
            assert_eq!(
                std::fs::read_to_string(&f).ok().as_deref(),
                is,
                "{was:?} {left:?}"
            );
        }
        assert!(!fleet.join("kept.json").exists());
    }
    std::fs::write(&f, "{half").unwrap();
    assert!(as_it_is(&f, &fleet, "kept.json").is_err());
}

#[test]
fn what_goes_and_what_stays_names_whom_it_is_about() {
    let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
    let one = what_goes("default", &s(&["shop"]), &[]);
    assert!(
        one.contains("and your assistant for shop with it."),
        "{one}"
    );
    assert!(one.contains("(profile: default)\nStays"), "{one}");
    let more = what_goes(
        "default",
        &s(&["shop", "site", "app"]),
        &s(&["mini-1", "phone"]),
    );
    assert!(more.contains("assistants for shop, site and app"), "{more}");
    assert!(
        more.contains("mini-1 and phone can't reach this Mac's sessions any more"),
        "{more}"
    );
    assert!(!what_goes("default", &[], &[]).contains("assistant"));
}

#[test]
fn the_folder_beside_the_repository_is_offered_but_never_the_home_folder() {
    let d = tempfile::tempdir().unwrap();
    let home = d.path().canonicalize().unwrap();
    let repo = |p: &str| {
        let r = home.join(p);
        std::fs::create_dir_all(r.join("src")).unwrap();
        assert!(crate::fleet::git::git(&r, &["init", "-q"])
            .unwrap()
            .status
            .success());
        r
    };
    let (shop, app) = (repo("git/shop"), repo("app"));
    assert_eq!(
        place(&shop.join("src"), &home),
        Some((None, home.join("git")))
    );
    assert_eq!(place(&app, &home), Some((Some("app".into()), app.clone())));
    assert_eq!(place(&home.join("git"), &home), None);
    assert_eq!(repo_name(&shop.join("src")).as_deref(), Some("shop"));
}

#[test]
fn two_ports_are_read_and_nothing_else() {
    assert_eq!(
        "4001,4002".parse(),
        Ok(Ports {
            server: 4001,
            relay: 4002
        })
    );
    for no in ["4001", "4001,4001", "0,1", "a,b", ""] {
        assert!(no.parse::<Ports>().is_err(), "{no}");
    }
}

#[test]
fn a_name_the_server_takes() {
    assert_eq!(machine_name("mini-1"), "mini-1");
    for odd in ["", "a b", "x.pooltime", &"a".repeat(64)] {
        assert_eq!(machine_name(odd), "this-mac");
    }
}
