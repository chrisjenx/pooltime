//! Recognising values pooltime, or the tool it replaced, wrote into a settings `env`
//! block, so they are never mistaken for the user's own.

use serde_json::{Map, Value};

pub(crate) const CONTEXT_KEY: &str = "CLAUDE_CODE_MAX_CONTEXT_TOKENS";
pub(crate) const MARKER_KEY: &str = "POOLTIME_MANAGED_MAX_CONTEXT_TOKENS";
/// The replaced tool's marker, still found in profiles it was connected to: never written by
/// pooltime, but cleaned up like our own.
pub(crate) const OLD_MARKER_KEY: &str = "BRO_POOL_MANAGED_MAX_CONTEXT_TOKENS";
pub(crate) const AUTO_COMPACT_KEY: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";

/// `ANTHROPIC_DEFAULT_{SONNET,OPUS,FABLE,HAIKU}_MODEL{,_NAME,_DESCRIPTION}`.
pub(crate) const PIN_KEYS: &[&str] = &[
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME",
    "ANTHROPIC_DEFAULT_SONNET_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME",
    "ANTHROPIC_DEFAULT_OPUS_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL_NAME",
    "ANTHROPIC_DEFAULT_FABLE_MODEL_DESCRIPTION",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL_DESCRIPTION",
];

const SONNET_DESCRIPTION_KEY: &str = "ANTHROPIC_DEFAULT_SONNET_MODEL_DESCRIPTION";
const HAIKU_DESCRIPTION_KEY: &str = "ANTHROPIC_DEFAULT_HAIKU_MODEL_DESCRIPTION";

/// Every literal value the replaced tool wrote for a pin key. Closed, historical
/// list: pins pooltime wrote (up to 1.48) are recognised by shape in [`is_pin_value`].
const LEGACY_PIN_VALUES: &[&str] = &[
    "claude-sonnet-5[1m]",
    "claude-opus-5[1m]",
    "claude-fable-5-1[1m]",
    "Sonnet",
    "Opus",
    "Fable",
    "Sonnet 5 with 1M context · Efficient for routine tasks",
    "Opus 5 with 1M context · Best for everyday, complex tasks",
    "Fable 5.1 · Most capable for your hardest and longest-running tasks",
];

/// `claude-<family>-<digit><[\w.-]*>[1m]` (`^claude-sonnet-\d[\w.-]*\[1m\]$`).
fn is_family_1m_id(value: &str, family: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("claude-")
        .and_then(|r| r.strip_prefix(family))
        .and_then(|r| r.strip_prefix('-'))
    else {
        return false;
    };
    let Some(body) = rest.strip_suffix("[1m]") else {
        return false;
    };
    body.chars().next().is_some_and(|c| c.is_ascii_digit())
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// The description written beside every derived Sonnet pin.
fn is_sonnet_description(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| s.ends_with(" with 1M context · Efficient for routine tasks"))
}

/// Whether a pinned `id` is the model its description names (`claude-haiku-4-5-20251001` and
/// "Haiku 4.5 · ..."). An id the user changed under our description is not, and is theirs.
fn id_matches_description(id: &str, family: &str, description: Option<&Value>) -> bool {
    let Some(version) = description
        .and_then(Value::as_str)
        .and_then(|d| d.strip_prefix(family)?.trim_start().split(' ').next())
    else {
        return false;
    };
    let id = id.strip_suffix("[1m]").unwrap_or(id);
    let named = format!(
        "claude-{}-{}",
        family.to_lowercase(),
        version.replace('.', "-")
    );
    // What may follow is the release date.
    id.strip_prefix(&named).is_some_and(|rest| {
        rest.is_empty()
            || rest
                .strip_prefix('-')
                .is_some_and(|d| d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// `^Haiku [\d.]+ · Fastest for quick answers$`.
fn is_haiku_description(value: Option<&Value>) -> bool {
    let Some(s) = value.and_then(Value::as_str) else {
        return false;
    };
    let Some(version) = s
        .strip_prefix("Haiku ")
        .and_then(|r| r.strip_suffix(" · Fastest for quick answers"))
    else {
        return false;
    };
    !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Whether `value` of pin key `k` is one we (or the replaced tool) wrote: a
/// historical literal, or the shape a catalog-derived pin has for any model
/// version. `env` is the block the value sits in, for keys only recognisable by
/// a sibling (a Sonnet id or a Haiku id/name alone are indistinguishable from a user
/// pinning that model themselves; our description beside them is not). Keys
/// that are not pin keys never match.
pub(crate) fn is_pin_value(k: &str, value: &Value, env: &Map<String, Value>) -> bool {
    if !PIN_KEYS.contains(&k) {
        return false;
    }
    let Some(s) = value.as_str() else {
        return false;
    };
    if LEGACY_PIN_VALUES.contains(&s) {
        return true;
    }
    match k {
        "ANTHROPIC_DEFAULT_FABLE_MODEL" => is_family_1m_id(s, "fable"),
        "ANTHROPIC_DEFAULT_FABLE_MODEL_DESCRIPTION" => {
            s.ends_with(" · Most capable for your hardest and longest-running tasks")
        }
        "ANTHROPIC_DEFAULT_SONNET_MODEL" => {
            is_family_1m_id(s, "sonnet")
                && is_sonnet_description(env.get(SONNET_DESCRIPTION_KEY))
                && id_matches_description(s, "Sonnet", env.get(SONNET_DESCRIPTION_KEY))
        }
        SONNET_DESCRIPTION_KEY => is_sonnet_description(Some(value)),
        HAIKU_DESCRIPTION_KEY => is_haiku_description(Some(value)),
        "ANTHROPIC_DEFAULT_HAIKU_MODEL" => {
            is_haiku_description(env.get(HAIKU_DESCRIPTION_KEY))
                && id_matches_description(s, "Haiku", env.get(HAIKU_DESCRIPTION_KEY))
        }
        "ANTHROPIC_DEFAULT_HAIKU_MODEL_NAME" => {
            s == "Haiku" && is_haiku_description(env.get(HAIKU_DESCRIPTION_KEY))
        }
        _ => false,
    }
}

/// Pin keys in `env` holding a recognisably written value. Decided against
/// the untouched block, since Haiku keys depend on their sibling.
pub(crate) fn own_pin_keys(env: &Map<String, Value>) -> Vec<&'static str> {
    PIN_KEYS
        .iter()
        .copied()
        .filter(|k| env.get(*k).is_some_and(|v| is_pin_value(k, v, env)))
        .collect()
}

/// The keys of the Sonnet and Haiku pins pooltime wrote: the model and its description both ours.
/// Stricter than [`own_pin_keys`], which also knows the replaced tool's literals (a bare `claude-opus-5[1m]`,
/// say) that a user may well write too: for profiles that were perhaps never connected.
pub(crate) fn derived_pin_keys(env: &Map<String, Value>) -> Vec<&'static str> {
    let own = own_pin_keys(env);
    // Each family's keys: model, name, description.
    PIN_KEYS
        .chunks(3)
        .filter(|f| {
            [SONNET_DESCRIPTION_KEY, HAIKU_DESCRIPTION_KEY].contains(&f[2])
                && own.contains(&f[0])
                && own.contains(&f[2])
        })
        .flatten()
        .copied()
        .filter(|k| own.contains(k))
        .collect()
}

/// Take the pins `ours` (keys holding values we or the replaced tool wrote) out of `env`: the
/// user's own earlier value (from the snapshot's `prior`) comes back, else the key goes. Any
/// other pin is left alone. Whether anything changed.
pub(crate) fn release_pins(
    env: &mut Map<String, Value>,
    ours: &[&str],
    prior: &Map<String, Value>,
) -> bool {
    for k in ours {
        match prior.get(*k) {
            Some(v) if !v.is_null() => {
                env.insert((*k).to_string(), v.clone());
            }
            _ => {
                env.remove(*k);
            }
        }
    }
    !ours.is_empty()
}

/// Delete pin values we or the replaced tool wrote; user values stay.
pub fn scrub_legacy_pins(env: &mut Map<String, Value>) {
    for k in own_pin_keys(env) {
        env.remove(k);
    }
}

/// Whether a context marker in `env` proves `CLAUDE_CODE_MAX_CONTEXT_TOKENS` is
/// the value we (or the replaced tool) wrote rather than the user's own.
pub(crate) fn context_is_managed(env: &Map<String, Value>) -> bool {
    let Some(ctx) = env.get(CONTEXT_KEY) else {
        return false;
    };
    [MARKER_KEY, OLD_MARKER_KEY]
        .iter()
        .any(|m| env.get(*m) == Some(ctx))
}

/// A marker carrying the exact written value lets inherited managed context be
/// discarded without clobbering a user's own export. Handles both pooltime's and
/// the replaced tool's marker; markers are always removed.
pub fn scrub_managed_context(env: &mut Map<String, Value>) {
    if context_is_managed(env) {
        env.remove(CONTEXT_KEY);
    }
    env.remove(MARKER_KEY);
    env.remove(OLD_MARKER_KEY);
}
