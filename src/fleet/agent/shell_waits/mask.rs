//! Masks the secrets a command or a script holds itself, before the shell check shows it to a
//! model. [`crate::redact`] knows tokens by their shape; here a value is masked for the name it is
//! given to, and too much rather than too little: `keyboard=…` goes too.

const MARK: &str = "•••";

/// A name with one of these in it, in any case, may be given a secret.
const NAMES: [&str; 7] = ["key", "pass", "pwd", "token", "secret", "auth", "cred"];
/// How a name is given a value, the longer first.
const GIVES: [&str; 10] = ["===", "!==", "==", "!=", ":=", "+=", "?=", "=>", "=", ":"];

/// How far a value reaches.
#[derive(Clone, Copy, PartialEq)]
enum To {
    /// A word of a shell.
    Word,
    /// A string with a comma or bracket after it, as in JSON.
    Item,
    /// The next parameter of a URL.
    Parameter,
    /// The end of the statement.
    Statement,
    /// The end of the line, or of the quotes it stands in: a header.
    Line,
}

/// `text` with every value masked that is given to a name that may hold a secret (`DB_PASS=…`,
/// `accessToken = "…"`, `X-Api-Key: …`, `?key=…`) or to such an option (`--token …`), what follows
/// `curl -u`, and who signs in in a URL. A plain `$NAME` stays.
pub(super) fn values(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    // The quotes `at` stands in, on its line.
    let mut open = None;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let mut n = c.len_utf8();
        if let Some(host) = rest.strip_prefix("://") {
            let host = &host[..run(host, |c| !c.is_whitespace() && !"/'\"`\\".contains(c))];
            out.push_str("://");
            n = 3;
            if let Some(user) = host.rfind('@') {
                out.push_str(MARK);
                n += user;
            }
        } else if name_char(c) {
            n = run(rest, name_char);
            out.push_str(&rest[..n]);
            if let Some((from, to, quotes)) = value(text, at, at + n, open) {
                out.push_str(&text[at + n..from]);
                out.push_str(MARK);
                n = to - at;
                open = quotes;
            }
        } else {
            match c {
                '\\' => n += rest[1..].chars().next().map_or(0, char::len_utf8),
                '\n' => open = None,
                _ => open = after(open, c),
            }
            out.push_str(&rest[..n]);
        }
        at += n;
    }
    out
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || "_-.".contains(c)
}

/// The length of the start of `text` whose characters are all `of` a kind.
fn run(text: &str, of: impl Fn(char) -> bool) -> usize {
    text.find(|c| !of(c)).unwrap_or(text.len())
}

/// The quotes that are open after `c`.
fn after(open: Option<char>, c: char) -> Option<char> {
    match open {
        None if "'\"`".contains(c) => Some(c),
        Some(q) if q == c => None,
        _ => open,
    }
}

/// The secret given to the name from `start` to `end`, if there is one: where it starts and ends,
/// and the quotes open there.
fn value(
    text: &str,
    start: usize,
    end: usize,
    mut open: Option<char>,
) -> Option<(usize, usize, Option<char>)> {
    let name = text[start..end].to_lowercase();
    let user = ["--user", "--proxy-user"].contains(&name.as_str())
        || (name.starts_with('-') && !name.starts_with("--") && name.ends_with('u'));
    // `-ume:…`, and `-u"me:…"`.
    let joined = name.starts_with("-u") && text[end..].starts_with(':');
    if name == "-u" && text[end..].starts_with(['"', '\'']) {
        return reach(text, end, open, To::Word);
    }
    if !user && !joined && !NAMES.iter().any(|n| name.contains(n)) {
        return None;
    }
    // `${KEY:-…}`
    if text[..start].ends_with("${") {
        let from = start - 1;
        let to = from + closed(&text[from..], '{', '}');
        let to = to - usize::from(text[from..to].ends_with('}'));
        return (to > end).then_some((end, to, open));
    }
    // What closes around the name: `['API_KEY']`.
    let mut at = end;
    let mut quoted = false;
    while let Some(c) = text[at..]
        .chars()
        .next()
        .filter(|c| "'\"`)]}\\".contains(*c))
    {
        let escaped = text[..at].ends_with('\\');
        quoted |= "'\"`".contains(c);
        if !escaped {
            open = after(open, c);
        }
        at += 1;
    }
    let blank = |c: char| c == ' ' || c == '\t';
    let gap = run(&text[at..], blank);
    let rest = &text[at + gap..];
    let next = |at: usize| at + run(&text[at..], char::is_whitespace);
    let Some(gives) = GIVES.iter().find(|g| rest.starts_with(**g)) else {
        let comma = quoted && rest.starts_with(',');
        let from = match comma {
            true => next(at + gap + 1),
            false => at + gap,
        };
        let option = name.starts_with('-') && (comma || gap > 0);
        if !option && !comma {
            return None;
        }
        let (from, to, quotes) = reach(text, from, open, To::Item)?;
        let given = text[from..to].trim_start_matches(['"', '\'']);
        let signs_in = !user || given.contains(':');
        return (signs_in && !given.starts_with('-')).then_some((from, to, quotes));
    };
    let mut from = at + gap + gives.len();
    let spaced = run(&text[from..], blank);
    from += spaced;
    let is_quote = |at: usize| {
        let word = text[at..].trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let prefix = text.len() - at - word.len();
        let escaped = word.starts_with('\\');
        let q = word.trim_start_matches('\\').chars().next();
        prefix <= 2 && q.is_some_and(|q| "'\"`".contains(q) && (escaped || open != Some(q)))
    };
    if text[from..].starts_with(['\n', '\r']) {
        from = Some(next(from)).filter(|n| is_quote(*n))?;
    }
    let parameter = text[..start].ends_with(['?', '&']);
    let to = match *gives {
        _ if joined => To::Word,
        "=" if parameter => To::Parameter,
        ":" if is_quote(from) => To::Item,
        ":" => To::Line,
        _ if gap > 0 => To::Statement,
        _ => To::Word,
    };
    reach(text, from, open, to)
}

/// Where the value that starts at `from` ends, and the quotes open there. `None` for an empty one
/// and for a plain `$NAME`.
fn reach(
    text: &str,
    from: usize,
    mut open: Option<char>,
    mut to: To,
) -> Option<(usize, usize, Option<char>)> {
    let mut at = from;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let more = rest[c.len_utf8()..].chars().next();
        if open == Some(c) {
            // `'X-Key: '$KEY` goes on after the quotes.
            if more.is_none_or(|m| m.is_whitespace() || ";|&),]}\\".contains(m)) {
                break;
            }
            open = None;
            if to == To::Line {
                to = To::Word;
            }
            at += 1;
            continue;
        }
        let ends = match to {
            To::Line => c == '\n',
            To::Statement => c == '\n' || (open.is_none() && c == ';'),
            To::Parameter => c.is_whitespace() || "&#'\"`".contains(c),
            To::Item if at > from && ",)]}".contains(c) => true,
            To::Item | To::Word => c.is_whitespace() || (open.is_none() && ";|&)".contains(c)),
        };
        if ends {
            break;
        }
        at += match c {
            _ if to == To::Line => c.len_utf8(),
            // A string in a string: `\"…\"`.
            '\\' if more.is_some_and(|m| "'\"".contains(m)) && at == from => {
                let q = &rest[..2];
                rest[2..].find(q).map_or(rest.len(), |i| i + 4)
            }
            '\\' => 1 + more.map_or(0, char::len_utf8),
            '\'' | '"' | '`' => closed(rest, c, c),
            '(' => closed(rest, '(', ')'),
            '{' => closed(rest, '{', '}'),
            _ => c.len_utf8(),
        };
    }
    let value = text[from..at].trim_end();
    let plain = value.trim_matches('"').strip_prefix('$').is_some_and(|v| {
        let v = v
            .strip_prefix('{')
            .and_then(|v| v.strip_suffix('}'))
            .unwrap_or(v);
        !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || c == '_')
    });
    (!value.is_empty() && !plain).then_some((from, from + value.len(), open))
}

/// The length of the start of `text`, which begins with `opens`, up to where `closes` closes it;
/// its first line when nothing does.
fn closed(text: &str, opens: char, closes: char) -> usize {
    let mut depth = 0;
    let mut chars = text.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == closes && depth > 0 {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        } else if c == opens {
            depth += 1;
        }
    }
    run(text, |c| c != '\n')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secrets_value_is_masked_in_every_form() {
        for (text, want) in [
            // Assigned to a name that says so.
            ("STRIPE_KEY=hunter2x ./w.sh", "STRIPE_KEY=••• ./w.sh"),
            (
                "export DB_PASS='hun ter2x'; make",
                "export DB_PASS=•••; make",
            ),
            ("PGPASSWORD=\"a\\\"hunter2x\" psql", "PGPASSWORD=••• psql"),
            ("DB_PWD=ab'hun ter2x'cd ls", "DB_PWD=••• ls"),
            ("my_secret=hunter\\ 2x ls", "my_secret=••• ls"),
            ("BASIC_AUTH=u:hunter2x\nls", "BASIC_AUTH=•••\nls"),
            ("CRED=$(echo hunter2x) ls", "CRED=••• ls"),
            ("TOKENS=(a hunter2x)\nls", "TOKENS=•••\nls"),
            ("K8S_TOKEN=${T:-hunter2x} ls", "K8S_TOKEN=••• ls"),
            ("echo ${API_KEY:-hunter2x} ls", "echo ${API_KEY•••} ls"),
            (
                "const accessToken = \"hunter2x\";",
                "const accessToken = •••;",
            ),
            ("let apiKey: string = 'hunter2x'\nls", "let apiKey: •••\nls"),
            (
                "accessToken =\n  \"hunter2x\"\nls",
                "accessToken =\n  •••\nls",
            ),
            (
                "os.environ['API_KEY'] = 'hunter2x'",
                "os.environ['API_KEY'] = •••",
            ),
            (
                "os.getenv(\"API_KEY\", \"hunter2x\")",
                "os.getenv(\"API_KEY\", •••)",
            ),
            ("password = hun ter2x\nport = 1", "password = •••\nport = 1"),
            ("key = \"\"\"hun\nter2x\"\"\"\nls", "key = •••\nls"),
            (
                "db.password: hun ter2x\nport: 1",
                "db.password: •••\nport: 1",
            ),
            (
                r#"{"apiKey": "hunter2x", "phase": "wait"}"#,
                r#"{"apiKey": •••, "phase": "wait"}"#,
            ),
            (
                r#"{"apiKey":"hunter2x","phase":"wait"}"#,
                r#"{"apiKey":•••,"phase":"wait"}"#,
            ),
            (
                r#"-d "{\"token\": \"hunter2x\", \"n\": 1}" url"#,
                r#"-d "{\"token\": •••, \"n\": 1}" url"#,
            ),
            ("[ \"$KEY\" = hunter2x ]; ls", "[ \"$KEY\" = •••; ls"),
            // Options.
            ("x --token hunter2x --port 1", "x --token ••• --port 1"),
            ("x --password=hunter2x -v", "x --password=••• -v"),
            ("x --api-key 'hun ter2x' -v", "x --api-key ••• -v"),
            ("x -storepass hunter2x -v", "x -storepass ••• -v"),
            (
                "[\"--token\", \"hunter2x\", \"-v\"]",
                "[\"--token\", •••, \"-v\"]",
            ),
            ("curl -u me:hunter2x url", "curl -u ••• url"),
            ("curl -sSu \"me:hun ter2x\" url", "curl -sSu ••• url"),
            ("curl -ume:hunter2x url", "curl -ume:••• url"),
            ("curl -u\"me:hunter2x\" url", "curl -u••• url"),
            ("curl --user me:hunter2x url", "curl --user ••• url"),
            ("curl --user=me:hunter2x url", "curl --user=••• url"),
            // Headers.
            (
                "curl -H \"Authorization: Digest a='hun', b=ter2x\" url",
                "curl -H \"Authorization: •••\" url",
            ),
            (
                "curl -H 'X-Api-Key: hun\"ter2x' url",
                "curl -H 'X-Api-Key: •••' url",
            ),
            (
                "curl -H 'X-Api-Key: 'hunter2x url",
                "curl -H 'X-Api-Key: ••• url",
            ),
            ("Authorization: hun ter2x\nls", "Authorization: •••\nls"),
            // URLs.
            (
                "psql postgres://me:hunter2x@db/x",
                "psql postgres://•••@db/x",
            ),
            (
                "get https://hunter2x@h.example/x",
                "get https://•••@h.example/x",
            ),
            ("postgres://me:hun#t?er2x@db/x", "postgres://•••@db/x"),
            (
                "curl \"https://h/x?access_token=hunter2x&phase=1\" -v",
                "curl \"https://h/x?access_token=•••&phase=1\" -v",
            ),
            (
                "curl https://h/x?a=1&key=hunter2x -v",
                "curl https://h/x?a=1&key=••• -v",
            ),
            ("PASS=\"hunter2x", "PASS=•••"),
        ] {
            assert_eq!(values(text), want, "{text}");
        }
    }

    /// Any text comes through, and none of a secret's.
    #[test]
    fn odd_texts_do_no_harm() {
        const PARTS: [&str; 24] = [
            "KEY", "=", ":", " ", "\"", "'", "`", "\\", "\n", "é", "•", "$", "{", "}", "(", ")",
            "-u", "--token", "://", "@", "?", "&", ",", "[",
        ];
        let mut seed: u32 = 7;
        for _ in 0..50_000 {
            let mut text = String::new();
            for _ in 0..12 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                text.push_str(PARTS[(seed >> 16) as usize % PARTS.len()]);
            }
            values(&text);
            assert!(
                !values(&format!("{text}\nMY_KEY=hunter2x")).contains("hunter2x"),
                "{text}"
            );
        }
    }

    #[test]
    fn what_a_command_waits_for_stays() {
        for text in [
            "until ioreg -p IOUSB | grep -q '\"USB Product Name\" = \"iPhone\"'; do sleep 15; done",
            "until pooltime secrets list shop | grep -q MAPS_API_KEY; do sleep 30; done",
            "TOKEN=$TOKEN ./wait.sh --token \"${TOKEN}\" --port 1",
            "export KEY=\"$1\"; ./wait.sh",
            "read -p \"Password: \" PASS",
            "docker run -u 1000 x && python -u wait.py",
            "x --no-password --wait",
            "curl https://h.example/a?phase=1&n=2 # don't",
            "echo é•ü \\",
            "KEY=\n./wait.sh",
        ] {
            assert_eq!(values(text), text);
        }
    }
}
