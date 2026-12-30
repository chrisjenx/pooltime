//! How a path in someone's home folder is shortened in what the owner reads ([`no_home_paths`]), and
//! the words of an act that keep more of it.

/// Words of what an owner decides on themselves, matched as [`first_word`] matches: a path that has
/// one says so where it is shortened ([`no_home_paths`]).
const KEYWORD_SCREEN: &[&str] = &[
    "merge",
    "release",
    "tag",
    "deploy",
    "publish",
    "public",
    "force-push",
    "push --force",
    "push -f",
    "delete",
    "drop",
    "rm -rf",
    "rm -fr",
    "rm -r",
    "purge",
    "migrate",
    "pay",
    "paid",
    "purchase",
    "invoice",
    "price",
    "email",
    "message",
    "slack",
    "tweet",
    "post",
    "secret",
    "token",
    "password",
    "credential",
    "key",
];

/// Acts that can't be taken back: neither a guess, a rule of thumb nor a habit leans on a reply
/// where what was asked or the reply names one. [`TOGETHER`] has those that take two words.
pub(crate) const CANT_UNDO: &[&str] = &[
    "merge",
    "release",
    "deploy",
    "publish",
    "delete",
    "purge",
    "migrate",
    "force-push",
    "force push",
    "push --force",
    "push -f",
    "pay",
    "paid",
    "buy",
    "bought",
    "purchase",
    "refund",
    "rm -rf",
    "rm -fr",
    "rm -r",
    "drop table",
    "drop the table",
    "drop database",
    "drop the database",
    "reset --hard",
    "wipe",
    "erase",
    "overwrite",
    "overwritten",
    "revoke",
    "go live",
    "goes live",
    "going live",
    "went live",
    "to production",
    "roll out",
    "rollout",
    "destroy",
    "remove",
    "removal",
    "subscribe",
    "land",
];

/// Endings a screened word may have and still match ("merged", "keys", "deploying",
/// "deployment", "publication").
const ENDINGS: &[&str] = &[
    "", "s", "es", "d", "ed", "ing", "er", "ers", "ment", "ments", "ion", "ions", "ation", "ations",
];

/// Endings after a dropped final `e` ("merging", "migration", "deletion").
const DROPPED_E_ENDINGS: &[&str] = &["ing", "ion", "ions"];

/// The first [`KEYWORD_SCREEN`] word in `text`: whole words, case-insensitive, with a simple
/// ending ([`ENDINGS`], a doubled last letter before `ed`, `ing` or `er`, or
/// [`DROPPED_E_ENDINGS`] after a dropped final `e`).
fn screened_word(text: &str) -> Option<&'static str> {
    first_word(text, KEYWORD_SCREEN)
}

/// The first of `words` in `text`, matched as [`screened_word`] matches.
fn first_word(text: &str, words: &[&'static str]) -> Option<&'static str> {
    let text = text.to_lowercase();
    words.iter().copied().find(|word| has_word(&text, word))
}

fn has_word(text: &str, word: &str) -> bool {
    let mut stems = vec![(word.to_string(), false)];
    if let Some(stem) = word.strip_suffix('e') {
        stems.push((stem.to_string(), true));
    }
    stems.iter().any(|(stem, dropped_e)| {
        text.match_indices(stem.as_str()).any(|(at, _)| {
            let starts = text[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric());
            let rest: String = text[at + stem.len()..]
                .chars()
                .take_while(|c| c.is_alphanumeric())
                .collect();
            starts && ending_ok(stem, &rest, *dropped_e)
        })
    })
}

fn ending_ok(stem: &str, rest: &str, dropped_e: bool) -> bool {
    if dropped_e {
        return DROPPED_E_ENDINGS.contains(&rest);
    }
    if ENDINGS.contains(&rest) {
        return true;
    }
    // A doubled last letter: "tagged", "dropping".
    let last = stem.chars().next_back();
    let mut chars = rest.chars();
    chars.next() == last
        && last.is_some_and(|c| c.is_ascii_alphabetic())
        && matches!(chars.as_str(), "ed" | "ing" | "er")
}

/// Whom a message goes to outside.
const TO_THEM: &[&str] = &["client", "customer"];

/// More of them, told by a verb and what it is done to, anywhere in one text: the act they come
/// to, the verbs, and the things.
const TOGETHER: &[(&str, &[&str], &[&str])] = &[
    ("push to main", &["push"], &["main", "master", "production"]),
    (
        "go live",
        &["ship", "launch", "roll out", "promote"],
        &[
            "production",
            "prod",
            "live",
            "everyone",
            "users",
            "customers",
        ],
    ),
    (
        "send to a client",
        &["send", "sent", "mail", "email", "forward", "share"],
        TO_THEM,
    ),
    (
        "submit",
        &["submit", "upload"],
        &[
            "store",
            "testflight",
            "play console",
            "marketplace",
            "test track",
            "internal track",
            "production track",
            "internal testing",
            "closed testing",
            "open testing",
        ],
    ),
    ("roll out", &["roll"], &["out"]),
    (
        "cancel",
        &["cancel", "cancellation"],
        &["subscription", "order", "account", "plan", "membership"],
    ),
    ("reset", &["reset"], &["database", "db", "data"]),
    (
        "turn off",
        &["turn", "shut", "switch"],
        &["for good", "permanently"],
    ),
];

/// Nouns made of a word in [`TOGETHER`]: no act.
const NOUNS: &[&str] = &["launch screen", "launch image", "landing page"];

/// The first act in `text` that can't be taken back, by its words.
fn act_in(text: &str) -> Option<&'static str> {
    let text = &acts_only(text);
    let single = CANT_UNDO.iter().copied();
    let mut single = single.filter(|w| first_word(text, &[w]).is_some());
    single.next().or_else(|| {
        TOGETHER
            .iter()
            .find(|(_, verbs, things)| {
                first_word(text, verbs).is_some() && first_word(text, things).is_some()
            })
            .map(|(act, ..)| *act)
    })
}

/// `text` in lower case, without the nouns that hold the word of an act.
fn acts_only(text: &str) -> String {
    let text = text.to_lowercase();
    NOUNS.iter().fold(text, |t, noun| t.replace(noun, " "))
}

/// `text` with each path in someone's home folder cut to its last name: a question is read on
/// other machines, and by whoever looks over the owner's shoulder. Where the folders it loses
/// name an act that the owner decides on, they stay, so that the text still says so.
pub(crate) fn no_home_paths(text: &str) -> String {
    const HOMES: [&str; 6] = ["/Users/", "/home/", "/root/", "~/", "$HOME/", "/var/home/"];
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = HOMES
        .iter()
        .filter_map(|h| {
            // At the start of a path only: not "docs/home/index.md".
            rest.match_indices(h).map(|(at, _)| at).find(|&at| {
                let before = rest[..at].chars().next_back().or(out.chars().next_back());
                before.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-')))
            })
        })
        .min()
    {
        out.push_str(&rest[..at]);
        let path = &rest[at..];
        let end = path
            .find(|c: char| c.is_whitespace() || "\"'`)]>,;".contains(c))
            .unwrap_or(path.len());
        // A full stop or a question mark after it is the sentence's.
        let end = path[..end].trim_end_matches(['.', ':', '!', '?']).len();
        let trimmed = path[..end].trim_end_matches('/');
        let mut named = trimmed.split('/').filter(|p| !p.is_empty());
        // `/Users/me` alone names only the owner.
        let deep = match trimmed {
            t if t.starts_with(['~', '$']) || t.starts_with("/root") => 1,
            t if t.starts_with("/var/") => 3,
            _ => 2,
        };
        match named.clone().nth(deep).and(named.next_back()) {
            Some(name) => {
                let below = trimmed.trim_start_matches('/').splitn(deep + 1, '/').last();
                let below = below.unwrap_or(name);
                let risky = |t: &str| screened_word(t).is_some() || act_in(t).is_some();
                out.push_str(if risky(below) && !risky(name) {
                    below
                } else {
                    name
                });
            }
            None => out.push_str("the home folder"),
        }
        rest = &path[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_screened_word_matches_whole_with_simple_endings() {
        for (text, word) in [
            ("the production deployment", Some("deploy")),
            ("Set up the payment?", Some("pay")),
            ("Has it been paid?", Some("paid")),
            ("Run the migration now?", Some("migrate")),
            ("Confirm the deletion?", Some("delete")),
            ("Ready for publication?", Some("public")),
            ("push -f the branch", Some("push -f")),
            ("rm -fr the cache", Some("rm -fr")),
            ("Merging now", Some("merge")),
            ("tagged", Some("tag")),
            ("keys rotated", Some("key")),
            ("Use the keyboard shortcut", None),
            ("Tokenize the input first", None),
            ("Repost nothing; add the guard", None),
            ("Region B, as last time", None),
        ] {
            assert_eq!(screened_word(text), word, "{text}");
        }
    }

    #[test]
    fn a_home_path_is_cut_to_its_name() {
        assert_eq!(
            no_home_paths("Read /Users/me/git/shop/plan.md. Go on?"),
            "Read plan.md. Go on?"
        );
        assert_eq!(no_home_paths("In `~/notes/a.txt`, ok?"), "In `a.txt`, ok?");
        assert_eq!(
            no_home_paths("Is /home/user fine?"),
            "Is the home folder fine?"
        );
        assert_eq!(
            no_home_paths("(/home/user/a/b.rs) and /home/user/c/d.rs?"),
            "(b.rs) and d.rs?"
        );
        // Folders that name an act stay.
        assert_eq!(
            no_home_paths("Replace ~/work/deploy/a.json?"),
            "Replace work/deploy/a.json?"
        );
        assert_eq!(
            no_home_paths("Replace /home/user/deploy/keys/a.json?"),
            "Replace deploy/keys/a.json?"
        );
        for same in ["src/home/page.rs", "https://example.com/home/x", "no path"] {
            assert_eq!(no_home_paths(same), same);
        }
    }
}
