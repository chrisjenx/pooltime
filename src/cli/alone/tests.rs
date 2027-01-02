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
    let more = switch_on("", 4001).unwrap() + "start_on = \"any\"\n";
    let text = switch_off(&more).unwrap();
    let off: Config = toml::from_str(&text).unwrap();
    assert!(!off.fleet.enabled);
    assert_eq!(off.fleet.start_on.as_str(), "any");
    // What a view set stays, and keeps nobody from turning it on again.
    let d = tempfile::tempdir().unwrap();
    let paths = Paths::under(d.path());
    let ours = Record::default();
    assert!(!in_a_fleet(&paths, &off.fleet, Some(&ours), false));
    assert!(in_a_fleet(&paths, &off.fleet, None, false));
    let on: Config = toml::from_str(&switch_on(&text, 3470).unwrap()).unwrap();
    assert!(on.fleet.enabled && on.fleet.bind.is_loopback() && on.fleet.port == 3470);
    assert!(in_a_fleet(&paths, &on.fleet, Some(&ours), false));
    let open: Config = toml::from_str("[fleet]\nbind = \"0.0.0.0\"\n").unwrap();
    assert!(in_a_fleet(&paths, &open.fleet, Some(&ours), false));
}

#[test]
fn a_profiles_file_comes_back_to_the_byte_unless_it_was_changed_since() {
    let d = tempfile::tempdir().unwrap();
    let (f, copy) = (d.path().join("settings.json"), d.path().join("kept.json"));
    let odd = "{ \"a\":1 }";
    let (one, two) = ("{\n  \"a\": 1\n}\n", "{\n  \"a\": 2\n}\n");
    let empty = "{\n  \"a\": 1,\n  \"mcpServers\": {}\n}\n";
    let empty_two = "{\n  \"a\": 2,\n  \"mcpServers\": {}\n}\n";
    for (was, left, is) in [
        (None, "{}\n", None),
        (None, "{\n  \"mcpServers\": {}\n}\n", None),
        (None, empty, Some(one)),
        (Some(one), one, Some(one)),
        (Some(one), empty, Some(one)),
        (Some(one), empty_two, Some(two)),
        (Some(empty), empty_two, Some(empty_two)),
        (Some(odd), empty, Some(odd)),
        (Some(odd), two, Some(two)),
        (Some(odd), empty_two, Some(two)),
    ] {
        match was {
            Some(t) => std::fs::write(&f, t).unwrap(),
            None => drop(std::fs::remove_file(&f)),
        }
        let (before, bytes, _) = as_it_is(&f).unwrap();
        if before == Before::Kept {
            std::fs::write(&copy, bytes).unwrap();
        }
        std::fs::write(&f, left).unwrap();
        // Twice: a try that stopped after it is done again.
        for _ in 0..2 {
            as_it_was(&f, before, &copy).unwrap();
            let now = std::fs::read_to_string(&f).ok();
            assert_eq!(now.as_deref(), is, "{was:?} {left:?}");
        }
        assert!(!copy.exists());
    }
    for bad in ["{half", "", "[]"] {
        std::fs::write(&f, bad).unwrap();
        assert!(as_it_is(&f).is_err(), "{bad:?}");
    }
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

#[test]
fn a_fleet_joined_since_is_told_from_what_was_made_here() {
    let d = tempfile::tempdir().unwrap();
    let ours = Record {
        url: "https://127.0.0.1:3470".into(),
        ..Record::default()
    };
    let since = || ours.joined_since(d.path());
    let both = |agent, view| Since { agent, view };
    assert_eq!(since().unwrap(), both(false, false));
    let agent = |server: &str, alone| {
        let cert = d.path().join("agent-server.pem");
        let mut c = AgentConfig::new(server.into(), "t".into(), "mini-1".into(), cert);
        c.alone = alone;
        c.save(d.path()).unwrap();
    };
    for (server, alone, theirs) in [
        ("https://127.0.0.1:3470", true, false),
        // It stopped right after it joined.
        ("https://127.0.0.1:3470", false, false),
        ("https://fleet.example.com", true, true),
    ] {
        agent(server, alone);
        assert_eq!(since().unwrap(), both(theirs, false), "{server} {alone}");
    }
    agent(&ours.url, true);
    for (server, theirs) in [(&*ours.url, false), ("https://fleet.example.com", true)] {
        let view = format!("server = \"{server}\"\ntoken = \"t\"\nname = \"v\"\ncert = \"c\"\n");
        std::fs::write(d.path().join("view.toml"), view).unwrap();
        assert_eq!(since().unwrap(), both(false, theirs), "{server}");
    }
    std::fs::write(d.path().join("agent.toml"), "half = ").unwrap();
    assert!(since().is_err());
}
