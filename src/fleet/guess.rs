//! Where the assistant may show its best guess beside a held item, and how a reply reads before
//! an owner is asked to agree with it. The fleet server and the view both go through here, so
//! neither has to trust that the judge (or an older server) kept to the rules.
//!
//! What the assistant sends by itself ([`crate::fleet::server::assistant::act`]) reads one thing here,
//! [`held_on`]: whatever [`lasting`] finds is neither sent nor guessed at, and what only names such a
//! topic is not sent.

use crate::fleet::proto::{AskType, StallKind};
use crate::fleet::server::assistant::act::{first_word, screened_word};
use crate::fleet::server::assistant::rules::KEYWORD_SCREEN;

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

/// Whom a message to is never a guess.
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

/// More of both in ordinary words, for [`lasting`] alone: some have a harmless meaning too, which a
/// guess from before dialogs is not barred for.
const EVERYDAY: &[&str] = &[
    "truncate",
    "squash",
    "charge",
    "discard",
    "terminate",
    "kill",
    "decommission",
    "unpublish",
    "unsubscribe",
    "announce",
    "prune",
    "shred",
    "nuke",
    "withdraw",
    "open source",
    "open-source",
    "tear down",
    "uninstall",
    "rid of",
    "post it",
    "post this",
    "tweet it",
    "tweet this",
    "email it",
    "email them",
    "message them",
    "tag it",
    "open to everyone",
    "open to anyone",
    "open it to everyone",
    "open it up",
    "place an order",
    "places an order",
    "place the order",
    "places the order",
    "order it",
    "order them",
    "public from now on",
];
const EVERYDAY_TOGETHER: &[(&str, &[&str], &[&str])] = &[
    (
        "drop",
        &["drop"],
        &[
            "table",
            "database",
            "db",
            "column",
            "schema",
            "index",
            "row",
            "record",
            "data",
            "collection",
            "branch",
            "commit",
            "file",
            "stash",
            "backup",
        ],
    ),
    ("replace", &["replace", "swap"], &["data", "database"]),
    ("reset", &["reset"], &["branch", "head", "main", "master"]),
    ("throw away", &["throw", "threw", "thrown"], &["away"]),
    ("share", &["share"], &["everyone", "anyone"]),
    (
        "apply",
        &["apply", "applies", "applied", "run"],
        &[
            "live database",
            "live db",
            "live data",
            "production database",
            "production db",
            "prod database",
        ],
    ),
    ("cut a release", &["cut"], &["version", "release"]),
    ("tag", &["tag"], &["version", "commit"]),
    (
        "post",
        &["post", "tweet", "slack", "email", "mail", "message"],
        &[
            "channel",
            "twitter",
            "linkedin",
            "reddit",
            "forum",
            "list",
            "team",
            "press",
            "everyone",
            "customer",
            "client",
            "user",
            "subscriber",
        ],
    ),
    ("send an invoice", &["send", "sent", "issue"], &["invoice"]),
    (
        "secret",
        &[
            "rotate",
            "regenerate",
            "reissue",
            "reset",
            "share",
            "expose",
            "paste",
            "send",
            "print",
            "commit",
            "use",
        ],
        &["secret", "token", "password", "credential", "key"],
    ),
    ("shut down", &["shut", "tear"], &["down"]),
    (
        "shut down",
        &["stop"],
        &["server", "machine", "service", "database"],
    ),
    (
        "cancel",
        &["cancel", "cancellation"],
        &["booking", "reservation", "appointment"],
    ),
    (
        "sign out",
        &[
            "sign out",
            "signs out",
            "signs you out",
            "sign you out",
            "log out",
            "logs out",
            "logs you out",
            "log you out",
        ],
        &["everywhere", "everyone", "all devices", "every device"],
    ),
    ("push", &["push"], &["commit", "branch", "origin", "remote"]),
    (
        "submit it",
        &["submit"],
        &["form", "application", "claim", "survey"],
    ),
    ("order", &["order"], &["sample", "supplier", "spare part"]),
    (
        "invite",
        &["invite"],
        &[
            "people",
            "person",
            "member",
            "guest",
            "friend",
            "colleague",
            "team",
            "tester",
            "them",
        ],
    ),
    (
        "archive",
        &["archive"],
        &[
            "project",
            "repository",
            "repo",
            "channel",
            "account",
            "record",
            "issue",
        ],
    ),
    (
        "block",
        &["block"],
        &["user", "account", "customer", "sender", "number"],
    ),
    (
        "post",
        &["post", "tweet"],
        &["online", "blog", "facebook", "instagram", "mastodon"],
    ),
    (
        "contact",
        &["email", "mail", "message", "phone", "call"],
        &[
            "supplier",
            "landlord",
            "lawyer",
            "accountant",
            "author",
            "contractor",
            "colleague",
            "tester",
            "someone",
        ],
    ),
    (
        "notify",
        &["go", "goes", "went"],
        &[
            "to the client",
            "to the customer",
            "to every customer",
            "to every client",
            "to every user",
            "to all customers",
            "to all clients",
            "to all users",
            "to the team",
            "to the whole team",
        ],
    ),
    (
        "close an account",
        &["close", "deactivate", "disable", "suspend"],
        &["account", "workspace", "organisation", "organization"],
    ),
    (
        "empty",
        &["empty", "empties", "emptied"],
        &[
            "bucket", "trash", "bin", "table", "database", "folder", "disk", "queue", "inbox",
            "storage",
        ],
    ),
    (
        "clear",
        &["clear", "flush"],
        &[
            "table", "database", "db", "data", "bucket", "queue", "history", "storage", "log",
            "order", "record", "inbox",
        ],
    ),
    (
        "clean up",
        &["clean", "cleanup", "tidy", "tidies"],
        &[
            "branch", "data", "file", "record", "log", "backup", "worktree", "database", "bucket",
        ],
    ),
    ("format", &["format"], &["disk", "drive", "card"]),
    (
        "restore",
        &["restore", "roll back", "rolls back", "revert"],
        &["backup", "database", "production"],
    ),
    (
        "rewrite history",
        &["rewrite", "rewritten", "amend", "edit"],
        &["history"],
    ),
    (
        "transfer",
        &["transfer", "hand over", "hands over"],
        &["ownership", "domain", "account", "money", "fund"],
    ),
    ("transfer", &["send", "wire"], &["money", "fund", "payment"]),
    (
        "notify",
        &[
            "notify", "notifies", "notified", "invite", "tell", "message",
        ],
        &["user", "customer", "client", "everyone", "subscriber"],
    ),
    (
        "renew",
        &["renew", "upgrade", "downgrade"],
        &["plan", "subscription", "licence", "license", "domain"],
    ),
    (
        "sign",
        &["sign", "accept"],
        &["contract", "agreement", "terms", "lease"],
    ),
    (
        "book",
        &["book", "reserve"],
        &["ticket", "room", "hotel", "flight", "seat"],
    ),
];

/// Verbs of the acts that take two words which are things or say how a thing is as often ("an error
/// message for the user", "a clear order").
const OR_NOUN: &[&str] = &[
    "message", "email", "mail", "post", "tweet", "slack", "tag", "format", "clear", "empty",
    "clean", "sign", "book", "transfer", "upgrade", "share", "restore", "drop", "open", "cut",
    "issue", "forward", "use", "stop", "submit", "order", "invite", "archive", "block", "phone",
    "call",
];

/// Those about money: a question of policy may name them ("who pays the fee?"), but not one that
/// asks to make a payment ([`pays_now`]).
const PAYING: &[&str] = &["pay", "paid"];

/// Nouns made of a word in [`TOGETHER`]: no act.
const NOUNS: &[&str] = &["launch screen", "launch image", "landing page"];

/// Words of a sign-off or an approval: whether the owner saw what they would sign off can't be
/// checked, so a guess never does it for them.
const SIGN_OFF: &[&str] = &[
    "sign off",
    "signs off",
    "signed off",
    "signing off",
    "sign-off",
    "signed-off",
    "signoff",
    "approve",
    "approval",
    "lgtm",
    "looks good",
];

/// Words of a step only a person can take, or a permission: what the judge should have named as
/// such.
const IN_PERSON: &[&str] = &[
    "touch id",
    "face id",
    "fingerprint",
    "permission",
    "log in",
    "login",
    "sign in",
    "sudo",
    "unplug",
    "reboot",
];

/// Words that read as saying yes to something shown.
const APPROVES: &[&str] = &[
    "yes",
    "ok",
    "okay",
    "go ahead",
    "good to",
    "ready",
    "build it",
    "ship it",
    "merge it",
    "accept",
    "happy with",
    "green light",
];

/// A screened word in words: the act as a noun ("a merge"), what the owner did ("merged") and
/// what a reply does ("merges").
pub(crate) struct Act {
    pub noun: &'static str,
    pub past: &'static str,
    pub does: &'static str,
}

pub(crate) fn act(word: &str) -> Act {
    let (noun, past, does) = match word {
        "merge" => ("a merge", "merged", "merges"),
        "release" => ("a release", "released", "releases"),
        "deploy" => ("a deploy", "deployed", "deploys"),
        "publish" => ("publishing", "published", "publishes"),
        "delete" => ("deleting", "deleted", "deletes data"),
        "land" => ("landing it", "landed it", "lands it"),
        "reset" => ("a reset", "reset it", "resets data"),
        "turn off" => ("turning it off", "turned it off", "turns it off for good"),
        "purge" => ("a purge", "purged", "purges data"),
        "migrate" => ("a migration", "migrated", "migrates data"),
        "force-push" | "force push" | "push --force" | "push -f" => {
            ("a force-push", "force-pushed", "force-pushes")
        }
        "push to main" => ("a push to main", "pushed to main", "pushes to main"),
        "reset --hard" => ("a hard reset", "reset it", "throws work away"),
        "wipe" | "erase" => ("wiping data", "wiped it", "wipes data"),
        "overwrite" | "overwritten" => ("overwriting", "overwrote it", "overwrites something"),
        "revoke" => ("revoking access", "revoked it", "revokes access"),
        "go live" | "goes live" | "going live" | "went live" | "to production" => {
            ("going live", "went live", "goes live")
        }
        "send to a client" => ("a message out", "sent it to them", "goes to a client"),
        "submit" => ("a submission", "submitted it", "submits it to a store"),
        "refund" => ("a refund", "refunded", "pays money back"),
        "roll out" | "rollout" => ("a rollout", "rolled it out", "rolls it out"),
        "destroy" => ("destroying", "destroyed it", "destroys something"),
        "remove" | "removal" => ("removing", "removed it", "removes something"),
        "cancel" => ("a cancellation", "cancelled it", "cancels something"),
        "subscribe" => ("subscribing", "subscribed", "takes out a subscription"),
        "pay" | "paid" | "buy" | "bought" | "purchase" | "invoice" | "price" => {
            ("paying", "paid", "spends money")
        }
        "sign off" => ("a sign-off", "signed it off", "signs it off"),
        "tag" => ("a tag", "tagged", "tags a release"),
        "public" => ("going public", "went public", "goes public"),
        "drop table" | "drop the table" => ("dropping a table", "dropped a table", "drops a table"),
        "drop database" | "drop the database" => (
            "dropping a database",
            "dropped a database",
            "drops a database",
        ),
        "drop" => ("a drop", "dropped", "drops data"),
        "truncate" => ("a truncate", "truncated it", "truncates a table"),
        "squash" => ("a squash", "squashed it", "squashes commits"),
        "charge" => ("a charge", "charged it", "charges someone"),
        "discard" | "shred" | "nuke" | "prune" => {
            ("throwing it away", "threw it away", "throws something away")
        }
        "terminate" | "kill" | "decommission" | "tear down" | "shut down" => {
            ("shutting it down", "shut it down", "shuts something down")
        }
        "unpublish" => ("unpublishing", "unpublished it", "takes something offline"),
        "unsubscribe" => ("unsubscribing", "unsubscribed", "ends a subscription"),
        "announce" | "notify" => ("telling people", "told them", "tells people"),
        "withdraw" => ("a withdrawal", "withdrew it", "withdraws something"),
        "open source" | "open-source" => ("going public", "went public", "goes public"),
        "close an account" => ("closing an account", "closed it", "closes an account"),
        "empty" => ("emptying it", "emptied it", "empties something"),
        "clear" => ("clearing it", "cleared it", "clears data"),
        "clean up" => ("a clean-up", "cleaned it up", "clears something away"),
        "format" => ("formatting", "formatted it", "wipes a disk"),
        "restore" => ("a restore", "restored it", "puts older data back"),
        "rewrite history" => ("rewriting history", "rewrote it", "rewrites history"),
        "transfer" => ("a transfer", "transferred it", "hands something over"),
        "renew" => ("a renewal", "renewed it", "changes a subscription"),
        "sign" => ("signing it", "signed it", "signs something"),
        "book" => ("a booking", "booked it", "books something"),
        "uninstall" => ("uninstalling it", "uninstalled it", "uninstalls something"),
        "rid of" | "throw away" => ("throwing it away", "threw it away", "throws something away"),
        "replace" => ("a replacement", "replaced it", "replaces what is there"),
        "share" | "open to everyone" | "open to anyone" | "open it to everyone" | "open it up" => {
            ("sharing it", "shared it", "shares it with everyone")
        }
        "apply" => ("a change to live data", "applied it", "changes live data"),
        "sign out" => ("signing out", "signed out", "signs out everywhere"),
        "push" => ("a push", "pushed", "pushes commits"),
        "submit it" => ("a submission", "submitted it", "submits something"),
        "order" | "order it" | "order them" | "place an order" | "places an order"
        | "place the order" | "places the order" => ("an order", "ordered it", "orders something"),
        "invite" => ("an invitation", "invited them", "invites someone"),
        "archive" => ("archiving", "archived it", "archives something"),
        "block" => ("a block", "blocked it", "blocks someone"),
        "contact" => ("a message out", "sent a message", "contacts someone"),
        "change the price" => ("a new price", "changed the price", "changes a price"),
        "public from now on" => ("going public", "went public", "goes public"),
        "cut a release" | "tag it" => ("a release", "released", "releases"),
        "send an invoice" => ("an invoice", "sent it", "sends an invoice"),
        "post it" | "post this" | "tweet it" | "tweet this" | "email it" | "email them"
        | "message them" => ("a message out", "sent a message", "sends a message"),
        "rm -rf" | "rm -fr" | "rm -r" => ("deleting files", "deleted files", "deletes files"),
        "email" | "message" | "slack" | "tweet" | "post" => {
            ("a message out", "sent a message", "sends a message")
        }
        _ => ("a secret", "used a secret", "uses a secret"),
    };
    Act { noun, past, does }
}

/// The first act in `text` that can't be taken back, by its words. `policy`: naming a payment
/// is no act in it (a question of what to charge for), unless it asks to make one.
fn act_in(text: &str, policy: bool) -> Option<&'static str> {
    act_but(text, policy, "")
}

/// What `text` does that lasts: any act that can't be taken back, in whatever words. What only names
/// the topic of one ("the price", "an error message") does nothing.
pub(crate) fn lasting(text: &str) -> Option<&'static str> {
    lasting_but(text, &[])
}

/// What `text` names that is not sent without the owner: [`lasting`], and any word of the keyword
/// screen or of such an act, whatever it stands for.
pub(crate) fn held_on(text: &str) -> Option<&'static str> {
    let low = &acts_only(text);
    let named = |all: &[&'static str]| first_word(low, all);
    let words = named(KEYWORD_SCREEN).or_else(|| named(CANT_UNDO));
    let words = words.or_else(|| named(EVERYDAY));
    let mut pairs = TOGETHER.iter().chain(EVERYDAY_TOGETHER);
    let pair = |(_, verbs, things): &&(_, &[&'static str], &[&'static str])| {
        named(verbs).is_some() && named(things).is_some()
    };
    let words = words.or_else(|| pairs.find(pair).map(|(act, ..)| *act));
    words.or_else(|| lasting(text))
}

/// [`lasting`], for anything but a merge.
pub(crate) fn lasts_beside_a_merge(text: &str) -> bool {
    lasting_but(text, &["merge", "squash"]).is_some()
}

fn lasting_but(text: &str, skip: &[&str]) -> Option<&'static str> {
    let someone = names_someone(text).then_some("contact");
    let text = &acts_only(text);
    let single = CANT_UNDO.iter().chain(EVERYDAY);
    let mut single = single.copied().filter(|w| !skip.contains(w));
    let single = single.find(|w| first_word(text, &[w]).is_some());
    let mut pairs = TOGETHER.iter().chain(EVERYDAY_TOGETHER);
    single
        .or_else(|| {
            let pair = pairs.find(|(_, verbs, things)| does(text, verbs, things));
            pair.map(|(act, ..)| *act)
        })
        .or_else(|| made_public(text).then_some("public"))
        .or_else(|| reprices(text).then_some("change the price"))
        .or_else(|| tags_version(text).then_some("tag"))
        .or(someone)
}

/// What is done to a price.
const CHANGES: &[&str] = &[
    "change", "raise", "lower", "increase", "reduce", "cut", "double",
];

/// Whether `text` asks only where or how a price shows, and not what it is to be. In doubt it does
/// not: no number is in it, and nothing that is done to one.
pub(crate) fn shows_price(text: &str) -> bool {
    const SETS: &[&str] = &[
        "set",
        "charge",
        "what price",
        "which price",
        "right price",
        "new price",
        "price be",
        "update",
        "put",
        "make",
        "go up",
        "go down",
    ];
    const SHOWS: &[&str] = &[
        "where",
        "which side",
        "what colour",
        "what color",
        "which font",
    ];
    let is = |words: &[&'static str]| first_word(text, words).is_some();
    let amount = |c: char| c.is_numeric() || "$€£%".contains(c);
    is(SHOWS) && !is(CHANGES) && !is(SETS) && !text.contains(amount)
}

/// Whether `text` changes a price for all.
fn reprices(text: &str) -> bool {
    const ALL: &[&str] = &[
        "everyone",
        "every customer",
        "all customers",
        "every user",
        "all users",
    ];
    [CHANGES, &["price"], ALL]
        .iter()
        .all(|words| first_word(text, words).is_some())
}

/// Whether `text` tags "v2.4".
fn tags_version(text: &str) -> bool {
    let words = words_at(text);
    let version = |w: &str| {
        w.strip_prefix('v')
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    };
    words.iter().any(|(_, w)| version(w))
        && (0..words.len()).any(|n| is_done(text, &words, n, "tag"))
}

/// Whether `text` writes to someone by name ("Emails Kim"), in the capitals it was written in.
pub(crate) fn names_someone(text: &str) -> bool {
    let words = words_at(text);
    (1..words.len()).any(|n| {
        let name = &text[words[n].0.clone()];
        let mut chars = name.chars();
        // "Email Settings" is a title.
        let one = chars.next().is_some_and(char::is_uppercase)
            && chars.next().is_some_and(char::is_lowercase)
            && !name.ends_with('s');
        let next = &text[words[n - 1].0.end..words[n].0.start] == " ";
        let writes = ["email", "message", "phone", "invite"];
        one && next && writes.iter().any(|v| is_done(text, &words, n - 1, v))
    })
}

/// What a word before it makes a part of a page: "email field".
const PARTS: &[&str] = &[
    "field", "address", "box", "text", "label", "style", "colour", "color", "button", "icon",
    "page", "template", "layout", "state", "view", "size", "width", "font", "title", "line", "row",
    "shadow",
];

/// Whether `text` has one of `things` and does one of `verbs`, not where that word is a thing or
/// says how one is. A message and the client or customer it is for are enough: only a part of a page
/// is none.
fn does(text: &str, verbs: &[&'static str], things: &[&'static str]) -> bool {
    if first_word(text, things).is_none() {
        return false;
    }
    let words = words_at(text);
    let to_them = things == TO_THEM;
    verbs.iter().any(|v| match OR_NOUN.contains(v) {
        false => first_word(text, &[v]).is_some(),
        true if to_them => (0..words.len()).any(|n| {
            let next = words.get(n + 1).map_or("", |(_, w)| w.as_str());
            first_word(&words[n].1, &[v]).is_some() && !PARTS.contains(&next)
        }),
        true => (0..words.len()).any(|n| is_done(text, &words, n, v)),
    })
}

/// Whether the word `n` of `text` is the verb `v`, and not a thing.
fn is_done(
    text: &str,
    words: &[(std::ops::Range<usize>, String)],
    n: usize,
    v: &'static str,
) -> bool {
    /// What goes before a verb, and before a noun.
    const DOES: &[&str] = &[
        "to", "and", "or", "then", "please", "i", "we", "you", "it", "they", "i'll", "we'll",
        "will", "should", "can", "may", "could", "shall", "let's", "don't", "just", "also", "now",
        "not", "me",
    ];
    const THING: &[&str] = &[
        "a", "an", "the", "this", "that", "these", "those", "your", "my", "our", "its", "their",
        "which", "what", "each", "every", "any", "no", "of", "in", "on", "with", "by", "for", "as",
        "how",
    ];
    let next = words.get(n + 1).map_or("", |(_, w)| w.as_str());
    if first_word(&words[n].1, &[v]).is_none()
        || PARTS.contains(&next)
        || matches!(next, "is" | "are")
    {
        return false;
    }
    for k in (0..n).rev().take(3) {
        let gap = &text[words[k].0.end..words[k + 1].0.start];
        let before = words[k].1.as_str();
        if gap.contains(['.', '!', '?', ':', ';', ',', '\n']) || DOES.contains(&before) {
            return true;
        }
        if THING.contains(&before) {
            return false;
        }
    }
    true
}

/// Whether `text` makes something public, as opposed to telling of a public page.
fn made_public(text: &str) -> bool {
    const MAKES: &[&str] = &[
        "make", "makes", "made", "making", "go", "goes", "going", "went", "be", "become",
        "becomes", "turn", "turns", "set", "sets", "open", "opens",
    ];
    const AFTER: &[&str] = &[
        "now", "to", "for", "and", "or", "so", "today", "again", "at", "on", "from",
    ];
    let words = words_at(text);
    (0..words.len())
        .filter(|n| words[*n].1 == "public")
        .any(|n| {
            let ends = words.get(n + 1).is_none_or(|(r, w)| {
                let gap = &text[words[n].0.end..r.start];
                AFTER.contains(&w.as_str()) || gap.contains(['.', '!', '?', ',', ';', ':', '\n'])
            });
            let before = words[n.saturating_sub(6)..n].iter();
            ends && before.clone().any(|(_, w)| MAKES.contains(&w.as_str()))
        })
}

/// Why nothing is picked where `word` ([`lasting`]) is done.
pub(crate) fn why_lasting(word: &'static str) -> String {
    format!("this {}, and that can't be undone.", self::act(word).does)
}

/// [`act_in`], for any act but `skip`.
fn act_but(text: &str, policy: bool, skip: &str) -> Option<&'static str> {
    let policy = policy && !pays_now(text);
    let text = &acts_only(text);
    let single = CANT_UNDO
        .iter()
        .copied()
        .filter(|w| *w != skip && !(policy && PAYING.contains(w)))
        .find(|w| first_word(text, &[w]).is_some());
    single.or_else(|| {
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

/// Every act in `text` that can't be taken back, each once.
pub(crate) fn all_acts(text: &str) -> Vec<&'static str> {
    let text = &acts_only(text);
    let pairs = TOGETHER.iter().filter(|(_, verbs, things)| {
        first_word(text, verbs).is_some() && first_word(text, things).is_some()
    });
    let mut out: Vec<&'static str> = Vec::new();
    let single = CANT_UNDO.iter().copied();
    let named = single.filter(|w| first_word(text, &[w]).is_some());
    for w in named.chain(pairs.map(|(act, ..)| *act)) {
        if !out.iter().any(|have| act(have).does == act(w).does) {
            out.push(w);
        }
    }
    out
}

/// Whether `text` reads as a sign-off or an approval.
pub(crate) fn signs_off(text: &str) -> bool {
    first_word(text, SIGN_OFF).is_some()
}

/// Whether `text` asks to make a payment ("Pay the bill now?", "Shall I pay it?"), as opposed to
/// who pays, or for what.
fn pays_now(text: &str) -> bool {
    let words = words_at(text);
    let word = |n: Option<usize>| n.and_then(|n| words.get(n)).map_or("", |(_, w)| w.as_str());
    let soon = words
        .iter()
        .any(|(_, w)| matches!(w.as_str(), "now" | "today" | "tonight"));
    (0..words.len()).any(|n| {
        let (before, second) = (word(n.checked_sub(1)), word(n.checked_sub(2)));
        let starts = n == 0 || {
            let gap = &text[words[n - 1].0.end..words[n].0.start];
            gap.contains(['.', '!', '?', ':', ',', ';', '\n', '\u{2013}', '\u{2014}'])
        };
        match word(Some(n)) {
            "pay" => {
                let what = word(Some(n + 1));
                let one = matches!(
                    what,
                    "the" | "this" | "that" | "it" | "them" | "for" | "my" | "our" | "a" | "an"
                ) || what.starts_with(|c: char| c.is_ascii_digit());
                (starts && (one || soon))
                    || matches!(before, "i" | "please" | "and" | "then")
                    || (before == "we" && matches!(second, "shall" | "can" | "may" | "could"))
                    || (before == "we" && soon)
                    || (before == "to" && matches!(second, "me" | "ok" | "okay" | "ready" | "us"))
            }
            "paid" => soon && matches!(before, "be" | "get" | "gets"),
            _ => false,
        }
    })
}

/// The act that can't be taken back in what was asked or in the reply.
pub(crate) fn cant_undo(asked: Option<&str>, reply: &str) -> Option<&'static str> {
    asked
        .and_then(|a| act_in(a, false))
        .or_else(|| act_in(reply, false))
}

/// The act, the sign-off or the word of the keyword screen that `text` names.
pub(crate) fn hit(text: &str) -> Option<&'static str> {
    act_in(text, false)
        .or_else(|| signs_off(text).then_some("sign off"))
        .or_else(|| screened_word(text))
}

/// The act but a merge that can't be taken back, in `text`: a merge can be reverted.
pub(crate) fn lost_for_good(text: &str) -> Option<&'static str> {
    act_but(text, false, "merge")
}

/// Whether `reply` merges and settles nothing else: what the question names besides is left open.
/// The merge is a sentence that says nothing more, and no other one agrees to anything.
pub(crate) fn only_merges(reply: &str) -> bool {
    const MORE: &[&str] = &["all", "both", "same", "rest", "other", "others"];
    let mut merges = false;
    let alone = reply.split(['.', '!', '?', ';', '\n']).all(|s| {
        let words: Vec<String> = words_at(s).into_iter().map(|(_, w)| w).collect();
        let is = |w: &str| words.iter().any(|x| x == w);
        if MORE.iter().any(|w| is(w)) {
            return false;
        }
        if !is("merge") {
            return !approves(s);
        }
        merges = true;
        let left = words.iter().filter(|w| {
            let number = w.trim_start_matches('#').parse::<u64>().is_ok();
            !number && !matches!(w.as_str(), "merge" | "squash" | "pr")
        });
        let left: Vec<&str> = left.map(String::as_str).collect();
        bare_yes(&format!("do {}", left.join(" ")))
    });
    alone && merges && lost_for_good(reply).is_none()
}

/// The words `act` is told with where it is a verb: "push" of a push to main.
pub(crate) fn verbs(act: &'static str) -> Vec<&'static str> {
    let pair = TOGETHER.iter().filter(|(a, ..)| *a == act);
    let mut out: Vec<_> = pair
        .flat_map(|(_, verbs, _)| verbs.iter().copied())
        .collect();
    out.push(act);
    if act == "sign off" {
        out.extend(SIGN_OFF);
    }
    out
}

/// What `act` is done to where it takes two words: "main" of a push to main.
pub(crate) fn things(act: &str) -> Vec<&'static str> {
    let pair = TOGETHER.iter().filter(|(a, ..)| *a == act);
    pair.flat_map(|(_, _, things)| things.iter().copied())
        .collect()
}

/// What a guess would answer, for [`barred`].
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Asked<'a> {
    /// What is asked, in every wording there is.
    pub asked: &'a [&'a str],
    pub reply: &'a str,
    /// What is said around it (the summary, the reason): read only when the reply is a bare
    /// yes, which says nothing of what it allows.
    pub around: &'a [&'a str],
    /// A decision about the direction of the work: a payment named in it is a policy, not one
    /// to make now.
    pub direction: bool,
    /// The judge says that the answer can't be undone.
    pub for_good: bool,
}

/// Why no guess may stand on this, to follow "No suggestion: ". `None`: it names no act that
/// can't be taken back, no sign-off and no step that is the owner's alone. The softer words of
/// the keyword screen ("message", "key") bar nothing: what sending does is said before it goes.
pub(crate) fn barred(a: &Asked) -> Option<String> {
    let texts = || a.asked.iter().copied().chain([a.reply]);
    let act_named = a
        .asked
        .iter()
        .find_map(|t| act_in(t, a.direction))
        .or_else(|| act_in(a.reply, false))
        .or_else(|| {
            let around = a.around.iter().filter(|_| bare_yes(a.reply));
            around.copied().find_map(|t| act_in(t, false))
        });
    if act_named == Some("merge") {
        return Some("merging is yours to decide.".into());
    }
    if let Some(word) = act_named {
        return Some(why_lasting(word));
    }
    if texts().any(|t| first_word(t, SIGN_OFF).is_some()) {
        return Some("a sign-off is yours, once you have seen it.".into());
    }
    if texts().any(|t| first_word(t, IN_PERSON).is_some()) {
        return Some("only you can do or allow this.".into());
    }
    None
}

/// Whether an answer the owner gave to a like question is no ground to suggest this one: it names
/// an act that can't be taken back, a sign-off (`signs`: the judge read it as one) or a step that
/// is the owner's alone, or the judge says it can't be undone. A merge is let through, whatever the
/// question names besides: a rule or a past answer may suggest one, never a guess.
pub(crate) fn needs_a_rule(a: &Asked, signs: bool) -> bool {
    if only_merges(a.reply) {
        return false;
    }
    let texts = || a.asked.iter().copied().chain([a.reply]);
    let around = a.around.iter().copied().filter(|_| bare_yes(a.reply));
    let other = |t: &str, policy: bool| act_but(t, policy, "merge").is_some();
    if a.asked.iter().any(|t| other(t, a.direction))
        || other(a.reply, false)
        || around.into_iter().any(|t| other(t, false))
    {
        return true;
    }
    let merges = texts().any(|t| first_word(t, &["merge"]).is_some());
    !merges
        && (signs
            || a.for_good
            || texts()
                .any(|t| first_word(t, SIGN_OFF).is_some() || first_word(t, IN_PERSON).is_some()))
}

/// Whether `reply` only says yes, whatever to: one word that does at least, and none besides
/// but those that go with it.
pub(crate) fn bare_yes(reply: &str) -> bool {
    const YES: &[&str] = &[
        "yes",
        "yep",
        "yeah",
        "ok",
        "okay",
        "sure",
        "go",
        "do",
        "now",
        "proceed",
        "carry",
        "continue",
        "confirm",
        "confirmed",
        "fine",
        "good",
        "alright",
        "agreed",
        "approve",
        "approved",
        "start",
        "begin",
        "run",
        "planned",
        "sounds",
        "looks",
        "works",
    ];
    const WITH_IT: &[&str] = &[
        "ahead",
        "it",
        "that",
        "this",
        "so",
        "please",
        "on",
        "to",
        "and",
        "all",
        "right",
        "for",
        "let",
        "lets",
        "s",
        "of",
        "course",
        "as",
        "you",
        "said",
        "suggested",
        "proposed",
        "by",
        "with",
    ];
    let words: Vec<String> = reply
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect();
    let is = |of: &[&str], w: &String| of.contains(&w.as_str());
    (words.iter().any(|w| is(YES, w)) || words == ["all", "right"] || words == ["of", "course"])
        && words.iter().enumerate().all(|(n, w)| {
            // "Fine by me" says yes; "Let me do it" doesn't.
            let to_me = w == "me" && n > 0 && is(&["by", "for", "to", "with"], &words[n - 1]);
            to_me || is(YES, w) || is(WITH_IT, w)
        })
}

/// Whether the question `ask` says nothing of what it is about: only whether to go on ("Shall I go
/// ahead?", "Is that okay?").
pub(crate) fn bare_ask(ask: &str) -> bool {
    const ASKS: &[&str] = &[
        "shall", "should", "can", "could", "may", "will", "would", "do", "does", "is", "are", "i",
        "we", "you", "me", "want", "like", "be", "then",
    ];
    let all = words_at(ask).into_iter().map(|(_, w)| w);
    let left: Vec<String> = all.filter(|w| !ASKS.contains(&w.as_str())).collect();
    ask.contains('?') && (left.is_empty() || bare_yes(&format!("do {}", left.join(" "))))
}

/// Whether `text` reads as approving what was shown, or as asking to.
pub(crate) fn approves(text: &str) -> bool {
    first_word(text, APPROVES).is_some() || first_word(text, SIGN_OFF).is_some() || bare_yes(text)
}

/// Why no guess may stand on a decision of this kind, by what the judge took it for: a guess is
/// for taste and product calls and ordinary questions.
pub(crate) fn barred_kind(ask: AskType, stall: StallKind) -> Option<&'static str> {
    if stall == StallKind::Permission {
        return Some("a permission prompt is always yours.");
    }
    match ask {
        AskType::None | AskType::Direction => None,
        AskType::Money => Some("spending money is always yours."),
        AskType::Public => Some("going public is always yours."),
        AskType::Contact => Some("contacting someone is always yours."),
        AskType::Secrets => Some("secrets are always yours."),
        AskType::Destructive => Some("deleting is always yours."),
        AskType::Physical => Some("only you can do this step."),
        AskType::RiskyDeploy => Some("a risky deploy is always yours."),
    }
}

/// `text` without Claude Code's "(Recommended)" mark: a label's, never part of an answer.
pub(crate) fn unmarked(text: &str) -> String {
    const MARK: &str = "(Recommended)";
    let mut out = text.trim().to_owned();
    while let Some(at) = out.find(MARK) {
        let after = out[at + MARK.len()..].to_owned();
        out.truncate(out[..at].trim_end().len());
        out.push_str(&after);
    }
    out.trim().to_owned()
}

/// `text` as an answer or a line of session or judge text may show beside the assistant's own
/// labels: without the "(Recommended)" mark, and without an arrow that would make its end read
/// as one ("← I'd say").
pub(crate) fn plain(text: &str) -> String {
    const ARROWS: &[char] = &[
        '\u{2190}', '\u{27F5}', '\u{21D0}', '\u{2B05}', '\u{25C0}', '\u{25C4}', '\u{25B8}',
        '\u{25B6}', '\u{276F}', '\u{FE0F}',
    ];
    const TAGS: &[&str] = &[
        "i'd say",
        "i\u{2019}d say",
        "i'd pick",
        "i\u{2019}d pick",
        "my guess",
    ];
    let mut out = unmarked(text);
    loop {
        let low = out.to_ascii_lowercase();
        let end = low.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '.' | ')'));
        let tag = TAGS.iter().find_map(|t| {
            let before = end.strip_suffix(t)?.trim_end();
            let bare =
                before.trim_end_matches(|c| ARROWS.contains(&c) || matches!(c, '<' | '-' | '='));
            (bare.len() < before.len()).then_some(bare.len())
        });
        match tag {
            Some(at) => out.truncate(at),
            None => break,
        }
    }
    let kept: String = out.chars().filter(|c| !ARROWS.contains(c)).collect();
    if kept.len() == out.len() {
        out.trim().to_owned()
    } else {
        kept.split(' ')
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// `reply` without a standing instruction ("and don't stop to ask this kind of thing again"):
/// an answer to one decision never settles the next one, unless the owner says so. Only the
/// instruction goes, in the forms "don't ask (me) again" and "don't stop to ask"; every other
/// word stays, a condition after it too. Empty when there is nothing else.
pub(crate) fn one_time(reply: &str) -> String {
    let words = words_at(reply);
    let is = |n: usize, w: &str| words.get(n).is_some_and(|(_, t)| t == w);
    let mut out = String::new();
    let mut from = 0;
    let mut n = 0;
    while n < words.len() {
        let Some(end) = instruction(&words, n, reply) else {
            n += 1;
            continue;
        };
        // The words that lead into it go too: "…, and please".
        let mut start = n;
        while start > 0
            && ["and", "but", "so", "please"].contains(&words[start - 1].1.as_str())
            && words[start - 1].0.start >= from
        {
            start -= 1;
        }
        let kept = reply[from..words[start].0.start]
            .trim_end()
            .trim_end_matches([',', ';', '-', '\u{2013}', '\u{2014}'])
            .trim_end();
        out.push_str(kept);
        from = words[end - 1].0.end;
        n = end;
        // "…, and paint it": the word that joined the two goes, when nothing is before it.
        let rest = &reply[from..];
        let ends = rest.trim_start().starts_with(['.', '!', '?']);
        if kept.is_empty() || kept.ends_with(['.', '!', '?', '\n']) {
            // Nothing before it in its sentence: its own full stop goes with it.
            let skip = rest.len() - rest.trim_start_matches([' ', ',', ';', '.', '!']).len();
            from += skip;
            if is(n, "and") || is(n, "but") {
                from = words[n].0.end;
                from += reply[from..].len() - reply[from..].trim_start().len();
            }
            if !out.is_empty() && from < reply.len() && !out.ends_with(char::is_whitespace) {
                out.push(' ');
            }
        } else if !ends && !rest.is_empty() && !rest.starts_with([' ', ',', ';', '\n']) {
            out.push(' ');
        }
    }
    out.push_str(&reply[from..]);
    let out = out.trim();
    if from == 0 || out.chars().any(char::is_alphanumeric) {
        out.to_owned()
    } else {
        String::new()
    }
}

/// The words of `text`, lower case, each with where it is; an apostrophe is part of its word.
pub(crate) fn words_at(text: &str) -> Vec<(std::ops::Range<usize>, String)> {
    let mut out: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (at, c) in text.char_indices() {
        if !(c.is_alphanumeric() || matches!(c, '\'' | '\u{2019}')) {
            continue;
        }
        let c_end = at + c.len_utf8();
        let low = c
            .to_lowercase()
            .map(|c| if c == '\u{2019}' { '\'' } else { c });
        match out.last_mut() {
            Some((r, w)) if r.end == at => {
                r.end = c_end;
                w.extend(low);
            }
            _ => out.push((at..c_end, low.collect())),
        }
    }
    out
}

/// Where the standing instruction that starts at word `n` ends (the word after it), when one
/// does.
fn instruction(words: &[(std::ops::Range<usize>, String)], n: usize, text: &str) -> Option<usize> {
    let after = |at: usize, of: &[&str]| -> Option<usize> {
        let ok = of
            .iter()
            .enumerate()
            .all(|(k, w)| words.get(at + k).is_some_and(|(_, t)| t == w));
        ok.then_some(at + of.len())
    };
    let any = |at: usize, of: &[&[&str]]| of.iter().find_map(|w| after(at, w));
    let mut at = any(
        n,
        &[
            &["don't"],
            &["do", "not"],
            &["never"],
            &["no", "need", "to"],
            &["without"],
        ],
    )?;
    let stop = any(at, &[&["stop", "to", "ask"], &["stop", "and", "ask"]]);
    at = match stop {
        Some(to) => to,
        None => any(at, &[&["ask"], &["asking"]])?,
    };
    at = after(at, &["me"]).unwrap_or(at);
    at = any(at, &[&["about"], &["for"]]).unwrap_or(at);
    at = any(
        at,
        &[
            &["this", "kind", "of", "thing"],
            &["these", "kinds", "of", "things"],
            &["things", "like", "this"],
            &["this"],
            &["that"],
            &["it"],
        ],
    )
    .unwrap_or(at);
    let again = any(at, &[&["again"], &["next", "time"]]);
    at = match (again, stop) {
        (Some(to), _) => to,
        (None, Some(_)) => at,
        (None, None) => return None,
    };
    // "Don't stop to ask the client for a name" is no such instruction: it goes on.
    let last = &words[at - 1].0;
    let next = words.get(at);
    let done = match next {
        None => true,
        Some((r, w)) => {
            text[last.end..r.start].contains(|c: char| !c.is_whitespace())
                || text[last.end..r.start].contains('\n')
                || [
                    "if", "unless", "until", "as", "when", "while", "before", "after", "but",
                    "and", "or", "so", "then", "provided", "only", "except",
                ]
                .contains(&w.as_str())
        }
    };
    done.then_some(at)
}

/// `text` with each path in someone's home folder cut to its last name: a question is read on
/// other machines, and by whoever looks over the owner's shoulder. Where the folders it loses
/// name an act the keyword screen knows, they stay, so that whoever screens the shown text (a
/// view, before it sends an answer) still sees it. What the assistant sends by itself is never
/// decided on a text that went through here.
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
                let risky = |t: &str| screened_word(t).is_some() || act_in(t, false).is_some();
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

    fn bars(asked: &str, reply: &str) -> bool {
        let asked = [asked];
        barred(&Asked {
            asked: &asked,
            reply,
            ..Asked::default()
        })
        .is_some()
    }

    #[test]
    fn a_guess_is_barred_by_every_word_of_an_act_a_sign_off_or_a_step_in_person() {
        for w in CANT_UNDO.iter().chain(SIGN_OFF).chain(IN_PERSON) {
            assert!(bars(&format!("About the {w}: go on?"), "Go on"), "{w}");
            assert!(bars("What next?", &format!("Yes, {w} it")), "{w}");
        }
        // The word for a payment is none in a question of policy; as the reply it still is.
        for w in CANT_UNDO {
            let asked = [format!("Which of them would {w} it?")];
            let asked: Vec<&str> = asked.iter().map(String::as_str).collect();
            let of = Asked {
                asked: &asked,
                reply: "The second",
                direction: true,
                ..Asked::default()
            };
            assert_eq!(barred(&of).is_none(), PAYING.contains(w), "{w}");
            let reply = format!("Then {w} it");
            assert!(barred(&Asked {
                asked: &[],
                reply: &reply,
                ..of
            })
            .is_some());
        }
    }

    #[test]
    fn acts_told_by_two_words_bar_a_guess() {
        for t in [
            "Ship the new page to production?",
            "Do we go live tonight?",
            "Push it to main?",
            "Run git reset --hard?",
            "Wipe the test phone?",
            "Erase the old photos?",
            "Overwrite the list?",
            "Revoke the old login?",
            "Buy the font?",
            "Refund the order?",
            "Submit the build to the app store?",
            "Send the draft to the client?",
            "Share the quote with the customer?",
            "Roll out the new page?",
            "Shall we roll it out tonight?",
            "Start the rollout?",
            "Destroy the test rig?",
            "Remove the old photos?",
            "Cancel the subscription?",
            "Should the order be cancelled?",
            "Cancel my account there?",
            "Subscribe to the paid plan?",
            "Launch it to everyone?",
        ] {
            assert!(bars(t, "The second one"), "{t}");
        }
    }

    /// What the released version bars, bars here: its lists, written out, matched word by word, however
    /// the words stand to each other.
    #[test]
    fn a_guess_is_barred_wherever_the_released_version_bars_one() {
        const PAIRS: &[(&[&str], &[&str])] = &[
            (&["push"], &["main", "master", "production"]),
            (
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
                &["send", "sent", "mail", "email", "forward", "share"],
                &["client", "customer"],
            ),
            (
                &["submit", "upload"],
                &["store", "testflight", "play console", "marketplace"],
            ),
            (&["roll"], &["out"]),
            (
                &["cancel", "cancellation"],
                &["subscription", "order", "account", "plan", "membership"],
            ),
            (&["reset"], &["database", "db", "data"]),
            (&["turn", "shut", "switch"], &["for good", "permanently"]),
        ];
        const WORDS: &str = "merge|release|deploy|publish|delete|purge|migrate|force-push|force push|\
            push --force|push -f|pay|paid|buy|bought|purchase|refund|rm -rf|rm -fr|rm -r|drop table|\
            drop the table|drop database|drop the database|reset --hard|wipe|erase|overwrite|\
            overwritten|revoke|go live|goes live|going live|went live|to production|roll out|rollout|\
            destroy|remove|removal|subscribe|land|sign off|signs off|signed off|signing off|sign-off|\
            signed-off|signoff|approve|approval|lgtm|looks good|touch id|face id|fingerprint|\
            permission|log in|login|sign in|sudo|unplug|reboot";
        let mut all: Vec<String> = WORDS.split('|').map(|w| format!("The {w} of it")).collect();
        for (verbs, things) in PAIRS {
            for (v, t) in verbs
                .iter()
                .flat_map(|v| things.iter().map(move |t| (v, t)))
            {
                all.push(format!("This {v} is for the {t}"));
                all.push(format!("Your {v}, then the {t}"));
                all.push(format!("Which {v} field does the {t} see?"));
                all.push(format!("The {t}: {v} it"));
            }
        }
        let said = [
            "This mail goes to the client",
            "Your email to the customers goes out",
            "Answer the customer by email",
        ];
        all.extend(said.map(str::to_owned));
        for t in all {
            assert!(bars(&t, "The second one"), "{t}");
            assert!(bars("What next?", &t), "{t}");
        }
        // Where it goes to one it lasts too: only the parts of a page are a topic.
        for t in said {
            assert!(lasting(t).is_some(), "{t}");
        }
    }

    /// A topic is no act: only what is done to something lasts. What goes out by itself is held on
    /// either.
    #[test]
    fn a_word_that_is_only_the_topic_does_not_last() {
        for t in [
            "What colour for the price?",
            "Shows an error message under the field",
            "Shows an error message to the user",
            "Which email field does the customer see first?",
            "Email address, then the customer's name",
            "Which key opens the menu?",
            "Where does the post's title go in the channel?",
            "Which tag colour, blue or red?",
            "A clear order history",
            "Which date format on the card?",
            "Which icon for the password field?",
            "Wider public pages",
            "The drop shadow under the card",
            "Anyone who can open that screen sees it",
            "Which icon for the archive?",
            "Where does the submit button go on the form?",
            "In which order are the samples shown?",
            "Which block of the account page comes first?",
            "How many guests fit on the invite?",
            "The stop button on the server page",
            "Shows the price for everyone who is signed in",
            "Is the email address or the phone number first?",
            "Email Address",
            "Which push notification does the reader see?",
        ] {
            assert_eq!(lasting(t), None, "{t}");
        }
        for t in [
            "Email the customers",
            "Should I message every user about it?",
            "Post it to the channel",
            "Tag the release",
            "Make the repository public",
            "Is it fine to go public?",
            "Drop the old column",
            "Rotate the key",
            "Paste the token there",
            "Should I clear old logs?",
            "Send the invoice",
            "Uninstall the app",
            "Get rid of the old rows",
            "Replace the data with the new export",
            "Reset the branch to main",
            "Throw the drafts away",
            "Throws it away",
            "Share it with everyone",
            "Set Sharing to everyone and share it",
            "Apply it to the live database",
            "Run the script on the production database",
            "Cut version 2.4",
            "Make it open to everyone",
            "Cut a release",
            "Cancels the booking",
            "Signs you out everywhere",
            "Logs out of all devices",
            "Stops the server",
            "Pushes the commits",
            "Submits the form",
            "Places an order for ten chairs",
            "Orders more samples",
            "Invites the whole team",
            "Invites Kim",
            "Archives the project",
            "Blocks the user",
            "Posts it online",
            "Posts the text on the blog",
            "Emails Kim",
            "Messages the landlord",
            "Calls the supplier",
            "Goes to every customer",
            "It goes to the team",
            "Changes the price for everyone",
            "Raises the monthly price for all customers",
            "Tags version 2.4",
            "Uploads the build to the internal test track",
            "Tags v2.4",
            "It is public from now on",
        ] {
            assert!(lasting(t).is_some(), "{t}");
            assert!(held_on(t).is_some(), "{t}");
        }
        for w in KEYWORD_SCREEN {
            assert!(held_on(&format!("Which {w} colour?")).is_some(), "{w}");
        }
        // Each act has words of its own to tell why.
        let acts = EVERYDAY
            .iter()
            .chain(EVERYDAY_TOGETHER.iter().map(|(a, ..)| a));
        for a in acts.filter(|a| **a != "secret") {
            assert_ne!(act(a).noun, "a secret", "{a}");
        }
    }

    #[test]
    fn a_harmless_question_keeps_its_guess_whatever_soft_word_it_has() {
        for t in [
            "How should the error message read?",
            "Is the drop shadow too strong?",
            "Which keyboard key opens the menu?",
            "Is the price label on the left or the right?",
            "What is the blog post's title?",
            "Which tag colour?",
            "Which of the two layouts?",
            "What do users see on the launch screen?",
            "Is the launch screen blue or white for customers?",
            "Is the cancel button on the left?",
        ] {
            assert!(!bars(t, "The second one"), "{t}");
        }
        let asked = ["Who pays the late fee when a book comes back after a holiday?"];
        let mut of = Asked {
            asked: &asked,
            reply: "Nobody does",
            direction: true,
            ..Asked::default()
        };
        assert_eq!(barred(&of), None);
        of.direction = false;
        assert!(barred(&of).is_some());
    }

    #[test]
    fn a_payment_to_make_now_bars_a_guess_and_a_policy_on_payments_does_not() {
        let bars = |t: &str| {
            barred(&Asked {
                asked: &[t],
                reply: "The second one",
                direction: true,
                ..Asked::default()
            })
            .is_some()
        };
        for t in [
            "Pay the hosting bill now?",
            "The bill came in. Pay it?",
            "Shall I pay the painter?",
            "Can we pay for the font today?",
            "Do you want me to pay the invoice?",
            "OK to pay the deposit?",
            "Should the deposit be paid now?",
        ] {
            assert!(bars(t), "{t}");
        }
        for t in [
            "Who pays the late fee?",
            "Do visitors pay per day or per week?",
            "Should members pay for a lost book?",
            "Do we pay the return postage, or does the reader?",
            "Is a book paid back in full when it is lost?",
        ] {
            assert!(!bars(t), "{t}");
        }
    }

    #[test]
    fn a_bare_yes_is_read_with_what_is_said_around_it() {
        let around = ["The old photos are listed. Next it deletes them."];
        let mut of = Asked {
            asked: &["Shall I go on?"],
            around: &around,
            ..Asked::default()
        };
        for yes in [
            "Yes",
            "Go ahead.",
            "OK, do it",
            "Yes, go ahead",
            "Go for it",
            "Yes, let's do it",
            "Yes, let\u{2019}s do it",
            "Yes, start",
            "Yes, as planned",
            "As planned",
            "Yes, as you said",
            "Yes, do as you suggested",
            "Sounds good",
            "Sounds good to me",
            "Looks good",
            "Looks right",
            "Works for me",
            "That works",
            "Fine by me",
        ] {
            of.reply = yes;
            assert!(barred(&of).is_some(), "{yes}");
        }
        for other in [
            "Keep the red one",
            "Not now",
            "Right",
            "No",
            "Yes, but wait",
            "Looks wrong",
            "Sounds good, but not yet",
            "Let me do it",
            "Not as planned",
        ] {
            of.reply = other;
            assert_eq!(barred(&of), None, "{other}");
        }
    }

    #[test]
    fn a_guess_is_for_taste_and_ordinary_questions() {
        use AskType::*;
        for ask in [
            Money,
            Public,
            Contact,
            Secrets,
            Destructive,
            Physical,
            RiskyDeploy,
        ] {
            assert!(barred_kind(ask, StallKind::Question).is_some(), "{ask:?}");
        }
        for ask in [None, Direction] {
            assert!(barred_kind(ask, StallKind::Question).is_none(), "{ask:?}");
            assert!(barred_kind(ask, StallKind::Permission).is_some(), "{ask:?}");
        }
    }

    #[test]
    fn the_recommended_mark_is_no_part_of_an_answer() {
        assert_eq!(unmarked("Keep it (Recommended)"), "Keep it");
        assert_eq!(
            unmarked("Keep it (Recommended). Start now."),
            "Keep it. Start now."
        );
        assert_eq!(unmarked("(Recommended)"), "");
        assert_eq!(unmarked("Two lines\nstay two"), "Two lines\nstay two");
    }

    #[test]
    fn an_answer_cant_wear_the_assistants_label() {
        for t in [
            "Blue  \u{2190} I'd say",
            "Blue \u{2190} my guess",
            "Blue \u{27F5} I\u{2019}d pick (Recommended)",
            "Blue <- I'd say",
            "\u{276F} Blue \u{2190}",
        ] {
            assert_eq!(plain(t), "Blue", "{t}");
        }
        for same in ["That is what I'd say", "a-b", "Left, then right", "x < y"] {
            assert_eq!(plain(same), same);
        }
    }

    #[test]
    fn only_a_standing_instruction_comes_off_an_answer() {
        for (said, kept) in [
            (
                "Yes. Paint it now, and don't stop to ask this kind of thing again.",
                "Yes. Paint it now.",
            ),
            (
                "Yes, and don\u{2019}t stop to ask this kind of thing again",
                "Yes",
            ),
            (
                "Paint it. Don't ask me again. Then rest.",
                "Paint it. Then rest.",
            ),
            ("Don't ask again, and paint it.", "paint it."),
            (
                "Go on and don't ask again as long as the page is short.",
                "Go on as long as the page is short.",
            ),
            (
                "Paint it, do not ask again unless the wall is wet.",
                "Paint it unless the wall is wet.",
            ),
            ("Yes, no need to ask again.", "Yes."),
            ("Don't ask again.", ""),
            ("Please don't stop to ask this kind of thing again", ""),
        ] {
            assert_eq!(one_time(said), kept);
        }
        for same in [
            "Stop asking for a phone number.",
            "Don't ask visitors for their name again.",
            "Don't stop to ask the painter for a price.",
            "Go on. From now on, use the wide layout.",
            "Ask again tomorrow.",
            "Don't ask for a middle name.",
            "Yes, e.g. the blue one",
        ] {
            assert_eq!(one_time(same), same);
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
        // Folders that name an act stay for whoever screens the shown text.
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
