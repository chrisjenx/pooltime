//! Masks the secrets a command or a script holds itself, before the shell check shows it to a
//! model. [`crate::redact`] knows tokens by their shape; here a value is masked for the name it is
//! given to, and too much rather than too little: `keyboard=…` goes too. What follows a value
//! stays, as it says what the command waits for.

const MARK: &str = "•••";

/// A name with one of these in it, in any case, may be given a secret.
const NAMES: [&str; 7] = ["key", "pass", "pwd", "token", "secret", "auth", "cred"];
/// How a name is given a value, or compared with one, the longer first.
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
    /// The end of the statement, or of the test it stands in.
    Statement,
    /// The end of the line, or of the quotes it stands in: a header.
    Line,
}

/// A quote, with the backslashes before it: `\"` is another than `"`, and opens a string in one.
type Quote = (usize, char);

/// The quote `text` starts with, and its length.
fn quote_at(text: &str) -> Option<(usize, Quote)> {
    let n = run(text, |c| c == '\\');
    let q = text[n..].chars().next().filter(|q| "'\"`".contains(*q))?;
    // Two backslashes are one, which the quote is not part of.
    Some((n + 1, (if n % 2 == 0 { 0 } else { n }, q)))
}

/// The length of what `text` starts with: a character, with the backslashes before it.
fn step(text: &str) -> usize {
    let mut chars = text.chars();
    match (quote_at(text), chars.next()) {
        (Some((n, _)), _) => n,
        (None, Some('\\')) => 1 + chars.next().map_or(0, char::len_utf8),
        (None, c) => c.map_or(0, char::len_utf8),
    }
}

/// The quotes that are open on a line, the innermost last. A quoted `$(…)` stands among them as a
/// `(`, as do brackets in it: quotes inside are its own.
#[derive(Clone, Default)]
struct Quotes(Vec<Quote>);

impl Quotes {
    /// Reads `text` from `from` to `to`.
    fn read(&mut self, text: &str, from: usize, to: usize) {
        let mut at = from;
        while at < to {
            if text[at..].starts_with('\n') {
                self.0.clear();
            }
            at += self.step(text, at);
        }
    }

    /// Reads the [`step`] at `at`, and returns its length.
    fn step(&mut self, text: &str, at: usize) -> usize {
        let rest = &text[at..];
        if let Some((_, q)) = quote_at(rest) {
            self.turn(q);
        } else if rest.starts_with('(') && self.opens(&text[..at]) {
            self.0.push((0, '('));
        } else if rest.starts_with(')') && self.in_command() {
            self.0.pop();
        }
        step(rest)
    }

    /// `q` closes the one it opened, and those left open inside, or opens one. Only a `'` closes
    /// one outside the `$(…)` it stands in: to a shell, all in `'…'` is text.
    fn turn(&mut self, q: Quote) {
        let own = match q.1 {
            '\'' => 0,
            _ => self.0.iter().rposition(|o| o.1 == '(').map_or(0, |i| i + 1),
        };
        match self.0[own..].iter().position(|o| *o == q) {
            Some(i) => self.0.truncate(own + i),
            None => self.0.push(q),
        }
    }

    /// Whether a `(` after `before` is one to keep. That of `\$(` is in `\"…\"`: another shell's.
    fn opens(&self, before: &str) -> bool {
        match self.0.last() {
            None | Some((_, '\'')) => false,
            Some((_, '(')) => true,
            Some((n, _)) => before.ends_with('$') && (*n > 0 || !before.ends_with("\\$")),
        }
    }

    /// Whether the innermost is a `$(…)`, or a bracket in one.
    fn in_command(&self) -> bool {
        self.0.last().is_some_and(|q| q.1 == '(')
    }
}

/// `text` with every value masked that is given to a name that may hold a secret (`DB_PASS=…`,
/// `accessToken = "…"`, `X-Api-Key: …`, `?key=…`) or to such an option (`--token …`), what follows
/// `curl -u`, and who signs in in a URL. A plain `$NAME` stays.
pub(super) fn values(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut quotes = Quotes::default();
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        // In `${KEY-…}` the name ends sooner.
        let expands = text[..at].ends_with("${");
        let named = |c: char| name_char(c) && !(expands && "-.".contains(c));
        let mut n = step(rest);
        if let Some(host) = rest.strip_prefix("://") {
            let host = &host[..run(host, |c| !c.is_whitespace() && !"/'\"`\\".contains(c))];
            out.push_str("://");
            n = 3;
            if let Some(user) = host.rfind('@') {
                out.push_str(MARK);
                n += user;
            }
        } else if named(c) {
            n = run(rest, named);
            out.push_str(&rest[..n]);
            if let Some((from, to)) = value(text, at, at + n, quotes.clone()) {
                out.push_str(&text[at + n..from]);
                out.push_str(MARK);
                quotes.read(text, at + n, to);
                n = to - at;
            }
        } else {
            out.push_str(&rest[..n]);
            quotes.read(text, at, at + n);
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

/// The length of the blanks `text` starts with, over a line that goes on in the next.
fn blanks(text: &str) -> usize {
    let n = run(text, |c| c == ' ' || c == '\t');
    match text[n..].strip_prefix("\\\n") {
        Some(more) => n + 2 + blanks(more),
        None => n,
    }
}

/// Where the secret given to the name from `start` to `end` starts and ends, if there is one.
/// `quotes` are those the name stands in.
fn value(text: &str, start: usize, end: usize, mut quotes: Quotes) -> Option<(usize, usize)> {
    let name = text[start..end].to_lowercase();
    let user = ["--user", "--proxy-user"].contains(&name.as_str())
        || (name.starts_with('-') && !name.starts_with("--") && name.ends_with('u'));
    // `-ume:…`, and `-u"me:…"`.
    let joined = name.starts_with("-u") && text[end..].starts_with(':');
    if name == "-u" && quote_at(&text[end..]).is_some() {
        return reach(text, end, quotes, To::Word);
    }
    if !user && !joined && !NAMES.iter().any(|n| name.contains(n)) {
        return None;
    }
    // `KEYS[0]`
    let mut at = end;
    if text[at..].starts_with('[') {
        at += closed(&text[at..], '[', ']');
    }
    // `${KEY:-…}`
    if text[..start].ends_with("${") {
        let brace = start - 1 + closed(&text[start - 1..], '{', '}') - 1;
        return (brace > at).then_some((at, brace));
    }
    // What closes around the name: `['API_KEY']`.
    let mut quoted = false;
    loop {
        if quote_at(&text[at..]).is_some() {
            quoted = true;
        } else if !text[at..].starts_with([')', ']', '}']) {
            break;
        }
        at += quotes.step(text, at);
    }
    let gap = blanks(&text[at..]);
    at += gap;
    let Some(gives) = GIVES.iter().find(|g| text[at..].starts_with(**g)) else {
        let (from, to) = if quoted && text[at..].starts_with(',') {
            let from = at + 1;
            (from + run(&text[from..], char::is_whitespace), To::Item)
        } else if name.starts_with('-') && gap > 0 {
            (at, To::Word)
        } else {
            return None;
        };
        let (from, to) = reach(text, from, quotes, to)?;
        let given = text[from..to].trim_start_matches(['"', '\'']);
        let signs_in = !user || given.contains(':');
        return (signs_in && !given.starts_with('-')).then_some((from, to));
    };
    at += gives.len();
    // `-v $PWD:/app`, `$(pwd):/app` and `token::name` are no headers.
    let variable = text[..start].ends_with('$') || text[..start].ends_with("$(");
    let in_word =
        text[at..].starts_with(':') || (variable && !text[at..].starts_with(char::is_whitespace));
    let mut from = at + blanks(&text[at..]);
    let string = |at: usize| {
        // `f"…"`
        let prefix = run(&text[at..], |c| c.is_ascii_alphabetic());
        let quote = quote_at(&text[at + prefix..]);
        prefix <= 2 && quote.is_some_and(|(_, q)| quotes.0.last() != Some(&q))
    };
    if text[from..].starts_with(['\n', '\r']) {
        from += run(&text[from..], char::is_whitespace);
        if !string(from) {
            return None;
        }
    }
    let ends_word = |c: char| c.is_whitespace() || "'\"`".contains(c);
    let before = text[..start].rsplit(ends_word).next().unwrap_or_default();
    let to = match *gives {
        ":" if joined => To::Word,
        ":" if string(from) => To::Item,
        ":" if in_word => To::Word,
        ":" => To::Line,
        "=" if before.contains('?') => To::Parameter,
        "==" | "===" | "!=" | "!==" => To::Word,
        _ if gap > 0 => To::Statement,
        _ => To::Word,
    };
    reach(text, from, quotes, to)
}

/// Where the value that starts at `from` starts and ends. `None` for an empty one and for a plain
/// `$NAME`.
fn reach(text: &str, mut from: usize, mut quotes: Quotes, mut to: To) -> Option<(usize, usize)> {
    let ends = |c: char| c.is_whitespace() || ";|&),]}\\".contains(c);
    if to == To::Parameter {
        // `'…?key='hunter2` goes on after the quotes.
        let mut start = from;
        while let Some((n, _)) = quote_at(&text[start..]) {
            start += n;
        }
        if !text[start..].starts_with(ends) {
            from = start;
        }
    }
    let mut at = from;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        if let Some((n, q)) = quote_at(rest).filter(|_| to != To::Parameter) {
            if quotes.0.last() == Some(&q) {
                // `'X-Key: '$KEY` and `"Bearer " + key` go on after the quotes.
                let more = &rest[n..];
                if added(more) == 0 && (more.is_empty() || more.starts_with(ends)) {
                    break;
                }
                quotes.turn(q);
                if to == To::Line {
                    to = if added(more) > 0 { To::Item } else { To::Word };
                }
                at += n;
            } else if (to == To::Line && !quotes.in_command()) || (q.0 > 0 && quotes.0.is_empty()) {
                at += n;
            } else {
                at += string(rest);
            }
            continue;
        }
        let command = quotes.in_command();
        let free = command || quotes.0.is_empty();
        let ends = match to {
            To::Line | To::Statement if command && c == ')' => true,
            To::Line => c == '\n',
            To::Statement => {
                // `a || "b"` is a value and another for when it is missing.
                let or = rest.strip_prefix("||").or(rest.strip_prefix("&&"));
                let next = or.map(|next| quote_at(next.trim_start()));
                "\n;".contains(c) || rest.starts_with(" ]") || next.is_some_and(|q| q.is_none())
            }
            To::Parameter => c.is_whitespace() || "&#'\"`\\".contains(c),
            To::Item if at > from && ",)]}".contains(c) => true,
            To::Item | To::Word => c.is_whitespace() || (free && ";|&)".contains(c)),
        };
        at += match c {
            _ if ends => match added(rest) {
                n if n > 0 && to != To::Line && to != To::Parameter => n,
                _ => break,
            },
            '(' if to != To::Line || command => closed(rest, '(', ')'),
            '{' if to != To::Line => closed(rest, '{', '}'),
            _ => step(rest),
        };
    }
    let value = text[from..at].trim_end();
    let value = match to {
        To::Word => value.trim_end_matches(';'),
        _ => value,
    };
    let plain = value.trim_matches('"').strip_prefix('$').is_some_and(|v| {
        let inside = v.strip_prefix('{').and_then(|v| v.strip_suffix('}'));
        let name = inside.unwrap_or(v);
        !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
    });
    (!value.is_empty() && !plain).then_some((from, from + value.len()))
}

/// The length up to what is added to a value, where `text` after it goes on with a `+`; else 0.
fn added(text: &str) -> usize {
    let more = text.trim_start().strip_prefix('+').map(str::trim_start);
    more.map_or(0, |more| text.len() - more.len())
}

/// The length of the string `text` starts with; without an end, of its line.
fn string(text: &str) -> usize {
    let mut quotes = Quotes::default();
    let mut at = 0;
    while at < text.len() {
        at += quotes.step(text, at);
        if quotes.0.is_empty() {
            return at;
        }
    }
    run(text, |c| c != '\n')
}

/// The length of the start of `text`, which begins with `opens`, up to where `closes` closes it;
/// that of `opens` when nothing does.
fn closed(text: &str, opens: char, closes: char) -> usize {
    let mut depth = 0;
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        if quote_at(rest).is_some_and(|(_, q)| q.0 == 0) {
            at += string(rest);
            continue;
        }
        at += step(rest);
        if c == opens {
            depth += 1;
        } else if c == closes {
            depth -= 1;
            if depth == 0 {
                return at;
            }
        }
    }
    opens.len_utf8()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secrets_value_is_masked_in_every_form() {
        let cases = [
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
            ("[ \"$KEY\" = hunter2x ]; ls", "[ \"$KEY\" = ••• ]; ls"),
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
            ("x --password hun,ter2x -v", "x --password ••• -v"),
            ("curl -u me:hun,ter2x url", "curl -u ••• url"),
            ("x --token hun]ter2x -v", "x --token ••• -v"),
            ("x --token $PRE,hunter2x -v", "x --token ••• -v"),
            ("x --password \"$A\",b -v", "x --password ••• -v"),
            ("x --token \\\n hunter2x -v", "x --token \\\n ••• -v"),
            ("curl -u \\\n me:hunter2x url", "curl -u \\\n ••• url"),
            // What follows stays.
            (
                "until [ \"$KEY_OK\" = yes ] || ioreg -p IOUSB | grep -q iPhone; do",
                "until [ \"$KEY_OK\" = ••• ] || ioreg -p IOUSB | grep -q iPhone; do",
            ),
            (
                "bash -c 'until [ \"$KEY\" = yes ] && ./w.sh; do'",
                "bash -c 'until [ \"$KEY\" = ••• ] && ./w.sh; do'",
            ),
            ("test $KEY = yes && ./w.sh", "test $KEY = ••• && ./w.sh"),
            ("[[ $KEY == yes || -f x ]]", "[[ $KEY == ••• || -f x ]]"),
            ("if (key === 'hunter2x') wait()", "if (key === •••) wait()"),
            (
                "bash -c 'KEY=hunter2x; ./w.sh'",
                "bash -c 'KEY=•••; ./w.sh'",
            ),
            (
                "const key = env.KEY || 'hunter2x'; wait()",
                "const key = •••; wait()",
            ),
            ("cd x &&KEY='hunter2x' ls", "cd x &&KEY=••• ls"),
            ("KEYS[0]=hunter2x ls", "KEYS[0]=••• ls"),
            (
                "tokens[\"prod\"] = \"hunter2x\"\nls",
                "tokens[\"prod\"] = •••\nls",
            ),
            ("echo ${API_KEY-hunter2x} ls", "echo ${API_KEY•••} ls"),
            // Headers.
            (
                "timeout 3000 bash -c 'until curl -s -H \"Authorization: Bearer $TOKEN\" \
                 https://x/approvals/7 | grep -q approved; do sleep 5; done'",
                "timeout 3000 bash -c 'until curl -s -H \"Authorization: •••\" \
                 https://x/approvals/7 | grep -q approved; do sleep 5; done'",
            ),
            (
                "ssh host \"curl -H 'X-Api-Key: hunter2x' url | grep ok\"",
                "ssh host \"curl -H 'X-Api-Key: •••' url | grep ok\"",
            ),
            (
                r#"ssh host "curl -H \"Authorization: Bearer hunter2x\" url | grep ok""#,
                r#"ssh host "curl -H \"Authorization: •••\" url | grep ok""#,
            ),
            (
                r#"curl -H "Authorization: Digest username=\"me\", response=\"hunter2x\"" url"#,
                r#"curl -H "Authorization: •••" url"#,
            ),
            (
                "{'Authorization': 'Bearer ' + 'hunter2x'}",
                "{'Authorization': •••}",
            ),
            (
                "{'Authorization': 'Basic ' + btoa('me:hunter2x'), 'n': 1}",
                "{'Authorization': •••, 'n': 1}",
            ),
            (
                "f(\"Authorization: Bearer \" + 'hunter2x', url)",
                "f(\"Authorization: •••, url)",
            ),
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
            // Quotes in a quoted `$(…)` are its own.
            (
                r#"until [ "$(curl -s -H "Authorization: Bearer $TOKEN" https://x/approvals/7 | jq -r .status)" = approved ]; do sleep 10; done"#,
                r#"until [ "$(curl -s -H "Authorization: •••" https://x/approvals/7 | jq -r .status)" = approved ]; do sleep 10; done"#,
            ),
            (
                r#"s="$(curl -H "Authorization: Bearer hunter2x" https://x/y | jq .z)"; echo $s"#,
                r#"s="$(curl -H "Authorization: •••" https://x/y | jq .z)"; echo $s"#,
            ),
            (
                r#"[ "$(curl -u "$U:$P" https://x/y | jq -r .state)" == "SUCCESS" ]"#,
                r#"[ "$(curl -u ••• https://x/y | jq -r .state)" == "SUCCESS" ]"#,
            ),
            (
                r#"ssh h "[ \"\$(curl -H \"X-Key: hunter2x\" url)\" = ok ] && ./w.sh""#,
                r#"ssh h "[ \"\$(curl -H \"X-Key: •••\" url)\" = ok ] && ./w.sh""#,
            ),
            (
                r#"bash -c '[ "$(curl -H '\''X-Key: hunter2x'\'' url)" = ok ] && ./w.sh'"#,
                r#"bash -c '[ "$(curl -H '\''X-Key: •••'\'' url)" = ok ] && ./w.sh'"#,
            ),
            (
                r#"[ "$( (x); curl -H "X-Key: hunter2x" url)" = ok ] && ./w.sh"#,
                r#"[ "$( (x); curl -H "X-Key: •••" url)" = ok ] && ./w.sh"#,
            ),
            (
                r#"[ "$(echo token: $(x) hunter2x)" = "ok" ] && ./w.sh"#,
                r#"[ "$(echo token: •••)" = "ok" ] && ./w.sh"#,
            ),
            (
                r#"[ "$(x TOKEN)" = "hunter2x" ] && ./w.sh"#,
                r#"[ "$(x TOKEN)" = ••• ] && ./w.sh"#,
            ),
            (
                r#"TOKEN="$(curl -H "X: hun ter2x" url)" ./w.sh"#,
                "TOKEN=••• ./w.sh",
            ),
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
            (
                "curl 'https://x/a?token='hunter2x'&id=3'",
                "curl 'https://x/a?token='•••'&id=3'",
            ),
            (
                "curl 'https://x/a?key='hunter2x",
                "curl 'https://x/a?key='•••",
            ),
            (
                "curl https://h/x?token=\"hunter2x\"",
                "curl https://h/x?token=\"•••\"",
            ),
            ("curl -u$KEY:hunter2x url", "curl -u$KEY:••• url"),
            // A variable or a path before a colon is no header.
            (
                "docker run --rm -v $PWD:/app -w /app node:20 ./wait-for-phone.sh",
                "docker run --rm -v $PWD:••• -w /app node:20 ./wait-for-phone.sh",
            ),
            (
                "docker run -v \"$(pwd)\":/app node:20 ./w.sh",
                "docker run -v \"$(pwd)\":••• node:20 ./w.sh",
            ),
            (
                "echo \"$KEY:hunter2x\" | nc h 1",
                "echo \"$KEY:•••\" | nc h 1",
            ),
            (
                "cargo test token:: && ./w.sh",
                "cargo test token:••• && ./w.sh",
            ),
            ("PASS=\"hunter2x", "PASS=•••"),
        ];
        let wrong = cases.iter().filter(|(text, want)| values(text) != *want);
        let wrong: Vec<_> = wrong.map(|(text, want)| (values(text), want)).collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Any text comes through, and none of a secret's.
    #[test]
    fn odd_texts_do_no_harm() {
        const PARTS: [&str; 24] = [
            "KEY", "=", ":", " ", "\"", "'", "`", "\\", "\n", "é", "•", "$", "{", "}", "(", ")",
            "-u", "--token", "://", "@", "?", "&", ",", "[",
        ];
        let mut seed: u32 = 7;
        for _ in 0..100_000 {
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
            "for k in \"${KEYS[@]}\"; do ./wait.sh $k; done",
            "docker run -v ${PWD}:/app node:20 ./wait.sh",
            "PATH=$PWD:$PATH ./wait.sh",
            "curl 'https://x/a?token='; ./wait.sh",
            "curl 'https://x/a?token=';./wait.sh",
            "curl 'https://x/a?token='$TOKEN'&id=3' | grep ok",
        ] {
            assert_eq!(values(text), text);
        }
    }
}
