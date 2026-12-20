//! Shells on other fleet machines through the fleet server (`pooltime ssh`): an SSH server
//! inside each agent that never listens on a socket ([`host`]), reached over a websocket pair
//! the server splices (`src/fleet/server/ssh.rs`), and the client side: OpenSSH's
//! `ProxyCommand` ([`client`]) and the generated `~/.pooltime/ssh/config` ([`config`]). See
//! `docs/superpowers/specs/2026-12-20-fleet-ssh-design.md`.

pub mod client;
pub mod config;
pub mod host;
pub mod hostkey;

/// What the server calls a machine that asks for a shell, in `from`.
pub fn machine_label(name: &str) -> String {
    format!("machine {name}")
}

/// What the server calls an admin view that asks for a shell, in `from`.
pub fn view_label(name: &str) -> String {
    format!("view {name}")
}

/// Whether `from` (a [`machine_label`] or [`view_label`]) may open a shell on a machine whose
/// `[shell] allow_from` is `allow_from`: empty allows everyone; an entry `NAME` allows machine
/// `NAME`, and `view:NAME` the admin view `NAME`.
pub fn allows(allow_from: &[String], from: &str) -> bool {
    if allow_from.is_empty() {
        return true;
    }
    let wanted = if let Some(m) = from.strip_prefix("machine ") {
        // A machine name never has a colon (the server's own tokens do).
        if m.contains(':') {
            return false;
        }
        m.to_owned()
    } else if let Some(v) = from.strip_prefix("view ") {
        format!("view:{v}")
    } else {
        return false;
    };
    allow_from.iter().any(|a| a.trim() == wanted)
}

/// A `from` as the server sends it: `machine NAME` or `view NAME`, NAME plain (no spaces or
/// control characters), at most 128 bytes in all.
pub fn valid_from(from: &str) -> bool {
    let name = from
        .strip_prefix("machine ")
        .or_else(|| from.strip_prefix("view "));
    from.len() <= 128
        && name.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_graphic()))
}

/// A grant id as the server makes them: 32 lowercase hex digits.
pub fn valid_grant_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A machine name that would read as one of the generated aliases (`NAME.pooltime`).
pub fn alias_like(name: &str) -> bool {
    name.to_ascii_lowercase().ends_with(".pooltime")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_from_names_machines_and_views() {
        let none: Vec<String> = vec![];
        assert!(allows(&none, "machine mini-1"));
        assert!(allows(&none, "view owner"));
        let some = vec!["laptop".to_owned(), "view:owner".to_owned()];
        assert!(allows(&some, "machine laptop"));
        assert!(!allows(&some, "machine mini-2"));
        assert!(allows(&some, "view owner"));
        assert!(!allows(&some, "view laptop"));
        assert!(!allows(&some, "machine view:owner"));
        assert!(!allows(&some, "laptop"));
    }

    #[test]
    fn ids_and_askers_are_checked() {
        assert!(valid_grant_id("0123456789abcdef0123456789abcdef"));
        assert!(!valid_grant_id("0123456789ABCDEF0123456789abcdef"));
        assert!(!valid_grant_id("../../x"));
        assert!(!valid_grant_id(""));
        assert!(valid_from("machine mini-1"));
        assert!(valid_from("view owner"));
        assert!(!valid_from("machine "));
        assert!(!valid_from("machine a b"));
        assert!(!valid_from("machine a\nb"));
        assert!(!valid_from("root"));
        assert!(alias_like("mini.pooltime"));
        assert!(alias_like("Mini.POOLTIME"));
        assert!(!alias_like("pooltime"));
    }
}
