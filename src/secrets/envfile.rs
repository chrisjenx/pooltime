//! Shell-style env files (`~/.infra.env`, `.env`): `NAME=value` lines, optionally `export`ed,
//! that sessions `source` or read. The keys of a moved checkout's env file are restored on the target
//! ([`merge`]), never by copying the file; `pooltime secrets add` reads values out of one on the
//! owner's machine ([`values`]). Names are never secret; values are only ever held as
//! [`Secret`]s and never shown.

use std::collections::{BTreeMap, BTreeSet};

use super::{valid_name, Secret};

/// The `NAME` of a line `[export ]NAME=…`, else `None` (blank, comment or anything else).
fn name_of(line: &str) -> Option<(&str, &str)> {
    let l = line.trim_start();
    let l = l.strip_prefix("export ").map_or(l, str::trim_start);
    let (name, rest) = l.split_once('=')?;
    valid_name(name).then_some((name, rest))
}

/// Whether `text` reads as an env file: at least one `NAME=` line, and every other line blank
/// or a comment (a script with commands or functions is not one).
pub fn is_env_file(text: &str) -> bool {
    let mut any = false;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if name_of(line).is_none() {
            return false;
        }
        any = true;
    }
    any
}

/// The names `text` defines, in order, once each.
pub fn names(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some((n, _)) = name_of(line) {
            if !out.iter().any(|o| o == n) {
                out.push(n.to_owned());
            }
        }
    }
    out
}

/// A value as a shell reads it: quoted parts joined (`'…'` literally, `"…"` with `\"`, `\\`,
/// `\$` and `` \` `` unescaped, a backslash outside quotes taking the next character as it is),
/// up to unquoted white space (and a ` #` comment after it). Whether it ends on this line too:
/// `false` when a quote is still open, or a last backslash joins the next line to it.
fn unquote(raw: &str) -> (String, bool) {
    let mut out = String::new();
    let mut ends = true;
    let mut chars = raw.trim().chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                ends = false;
                for n in chars.by_ref() {
                    if n == '\'' {
                        ends = true;
                        break;
                    }
                    out.push(n);
                }
            }
            '"' => {
                ends = false;
                while let Some(n) = chars.next() {
                    match n {
                        '"' => {
                            ends = true;
                            break;
                        }
                        '\\' => match chars.next() {
                            Some(e @ ('"' | '\\' | '$' | '`')) => out.push(e),
                            Some(e) => {
                                out.push('\\');
                                out.push(e);
                            }
                            None => out.push('\\'),
                        },
                        n => out.push(n),
                    }
                }
            }
            '\\' => match chars.next() {
                Some(n) => out.push(n),
                None => ends = false,
            },
            c if c.is_whitespace() => break,
            c => out.push(c),
        }
    }
    (out, ends)
}

/// The names with a value that goes on past its line (a key in quotes, say), of which
/// [`values`] reads the first line only.
pub fn unfinished(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter_map(name_of)
        .filter(|(_, rest)| !unquote(rest).1)
        .map(|(n, _)| n.to_owned())
        .collect()
}

/// Every name's value (the last line wins, as when the file is sourced). One line each: see
/// [`unfinished`].
pub fn values(text: &str) -> BTreeMap<String, Secret> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        if let Some((n, rest)) = name_of(line) {
            out.insert(n.to_owned(), Secret::new(unquote(rest).0));
        }
    }
    out
}

/// `value` as it is written: bare when it has only plain characters, else single-quoted.
fn quoted(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c));
    if plain {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', r"'\''"))
    }
}

fn begin_marker(tag: &str) -> String {
    format!("# added by pooltime ({tag}) from Bitwarden's Deploy collection")
}

/// The begin marker when the file's last line had no line end: [`unmerge`] takes the one
/// [`merge`] added out again.
fn begin_marker_nl(tag: &str) -> String {
    format!("{} after a line end it added", begin_marker(tag))
}

fn end_marker(tag: &str) -> String {
    format!("# end of what pooltime ({tag}) added")
}

/// `existing` (the file's text, `None` when there is none) with the keys of `add` it lacks
/// appended in one block marked with `tag` (a move's id); its other lines are kept as they are.
/// The names added, in order, and the new text (`None` when nothing was missing). Lines are
/// `export`ed when the file has no lines yet or its own are.
pub fn merge(
    existing: Option<&str>,
    add: &BTreeMap<String, Secret>,
    tag: &str,
) -> (Vec<String>, Option<String>) {
    let have = existing.map(names).unwrap_or_default();
    let missing: Vec<(&String, &Secret)> = add.iter().filter(|(n, _)| !have.contains(n)).collect();
    if missing.is_empty() {
        return (Vec::new(), None);
    }
    let text = existing.unwrap_or("");
    let export = text
        .lines()
        .filter(|l| name_of(l).is_some())
        .all(|l| l.trim_start().starts_with("export "));
    let mut out = text.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
        out.push_str(&begin_marker_nl(tag));
    } else {
        out.push_str(&begin_marker(tag));
    }
    out.push('\n');
    for (n, v) in &missing {
        if export {
            out.push_str("export ");
        }
        out.push_str(&format!("{n}={}\n", quoted(v.expose())));
    }
    out.push_str(&end_marker(tag));
    out.push('\n');
    (
        missing.into_iter().map(|(n, _)| n.clone()).collect(),
        Some(out),
    )
}

/// `text` without the block [`merge`] added with `tag` (and the line end it added before it,
/// when nothing follows it); `None` when it has none.
pub fn unmerge(text: &str, tag: &str) -> Option<String> {
    let (begin, begin_nl, end) = (begin_marker(tag), begin_marker_nl(tag), end_marker(tag));
    let mut out = String::new();
    let mut inside = false;
    let mut found = false;
    let mut added_nl = false;
    for line in text.split_inclusive('\n') {
        let t = line.trim_end_matches('\n');
        if !inside && (t == begin || t == begin_nl) {
            inside = true;
            found = true;
            added_nl = t == begin_nl;
            continue;
        }
        if !inside && added_nl && !line.is_empty() {
            // Something follows the block: the line end stays.
            added_nl = false;
        }
        if inside {
            if t == end {
                inside = false;
            }
            continue;
        }
        out.push_str(line);
    }
    if added_nl && out.ends_with('\n') {
        out.pop();
    }
    found.then_some(out)
}

/// Whether the file name `name` is an env file's by its name: `.env`, `*.env`, `.envrc` or
/// `.env.*` (not `.example`, `.sample` or `.template` ones).
pub fn env_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    let example = [".example", ".sample", ".template"]
        .iter()
        .any(|e| n.ends_with(e));
    !example && (n == ".env" || n == ".envrc" || n.ends_with(".env") || n.starts_with(".env."))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# infra\nexport A_TOKEN=abc123\nB_KEY='a b'\nC_URL=\"x \\\"y\\\" $z\" \n\nD=plain # note\nnot a line\n";

    #[test]
    fn a_value_that_goes_on_past_its_line_is_unfinished() {
        let text = "KEY=\"first\nsecond\"\nexport ONE='a\nb'\nJOIN=a\\\nb\nPLAIN=x\n\
                    QUOTED=\"it's\" # don't\nESC=\"a\\\"b\"\nJOINED='a'\"b\"\nEMPTY=\n";
        let got: Vec<String> = unfinished(text).into_iter().collect();
        assert_eq!(got, ["JOIN", "KEY", "ONE"]);
    }

    #[test]
    fn names_and_values() {
        assert_eq!(names(FILE), ["A_TOKEN", "B_KEY", "C_URL", "D"]);
        assert!(
            !is_env_file(FILE),
            "a line that is not NAME= makes it not one"
        );
        assert!(is_env_file("# c\nexport A=1\n\nB=2\n"));
        assert!(!is_env_file("# only a comment\n"));
        assert!(!is_env_file("nvm() {\n  x\n}\n"));
        let v = values(FILE);
        assert_eq!(v["A_TOKEN"].expose(), "abc123");
        assert_eq!(v["B_KEY"].expose(), "a b");
        assert_eq!(v["C_URL"].expose(), "x \"y\" $z");
        assert_eq!(v["D"].expose(), "plain");
    }

    #[test]
    fn merge_adds_only_missing_keys_and_unmerge_takes_them_out() {
        let add = BTreeMap::from([
            ("A".to_owned(), Secret::new("new-a")),
            ("B".to_owned(), Secret::new("with space'")),
        ]);
        let old = "export A=kept\nexport OTHER=x";
        let (added, text) = merge(Some(old), &add, "m1");
        assert_eq!(added, ["B"]);
        let text = text.unwrap();
        assert!(
            text.starts_with("export A=kept\nexport OTHER=x\n"),
            "{text}"
        );
        // Out again exactly as it was, without the line end merge added.
        assert_eq!(unmerge(&text, "m1").unwrap(), old);
        assert!(text.contains("export B='with space'\\'''\n"), "{text}");
        assert!(!text.contains("new-a"));
        assert_eq!(values(&text)["B"].expose(), "with space'");
        assert_eq!(unmerge(&text, "m2"), None);
        // A file that ended with a line end keeps it; lines added after the block stay.
        let old = "export A=kept\n";
        let text = merge(Some(old), &add, "m1").1.unwrap();
        assert_eq!(unmerge(&text, "m1").unwrap(), old);
        let after = format!(
            "{}export LATER=1\n",
            merge(Some("A=1"), &add, "m1").1.unwrap()
        );
        assert_eq!(unmerge(&after, "m1").unwrap(), "A=1\nexport LATER=1\n");
        // Nothing missing: nothing written.
        assert_eq!(merge(Some("A=1\nB=2\n"), &add, "m1"), (Vec::new(), None));
        // A new file: exported lines; a file of bare lines gets bare ones.
        let (_, t) = merge(None, &add, "m1");
        assert!(t.unwrap().contains("export A=new-a\n"));
        let (_, t) = merge(Some("X=1\n"), &add, "m1");
        assert!(t.unwrap().contains("\nA=new-a\n"));
    }

    #[test]
    fn env_file_names() {
        for ok in [".env", ".envrc", ".infra.env", "prod.env", ".env.local"] {
            assert!(env_name(ok), "{ok}");
        }
        for bad in [".env.example", "env", ".environment", "notes.md"] {
            assert!(!env_name(bad), "{bad}");
        }
    }
}
