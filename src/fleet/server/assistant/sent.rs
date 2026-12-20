//! Which lines of a session's transcript the assistant sent: a reply it sent shows in the
//! transcript as a user message, the same as one the owner typed. The view labels the lines
//! tagged here `assistant`, not `you`.

use crate::fleet::transcript::{Block, TranscriptEntry};

/// How long before its item was made a sent reply may show in the transcript (the item is made
/// just after the send; the agent's clock may differ from the server's a little).
const BEFORE_MS: u64 = 10 * 60_000;
/// And how long after.
const AFTER_MS: u64 = 60_000;

/// Tag the user messages of `entries` that are replies in `sent` ((when its item was made, the
/// reply), from [`super::store::AssistantStore::sent_replies`]): same words, at a time close to
/// the send. Each reply tags one message at most, the closest in time, so the owner's own
/// message with the same words stays the owner's.
pub fn tag(entries: &mut [TranscriptEntry], sent: &[(u64, String)]) {
    for (made, reply) in sent {
        let reply = words(reply);
        if reply.is_empty() {
            continue;
        }
        let best = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.role == "user" && e.agent_id.is_none() && !e.meta && !e.by_assistant)
            .filter_map(|(n, e)| {
                let at = at_ms(e)?;
                let near = at + BEFORE_MS >= *made && at <= made + AFTER_MS;
                (near && words(&text(e)) == reply).then_some((n, at.abs_diff(*made)))
            })
            .min_by_key(|(_, gap)| *gap)
            .map(|(n, _)| n);
        if let Some(n) = best {
            entries[n].by_assistant = true;
        }
    }
}

fn text(e: &TranscriptEntry) -> String {
    e.blocks
        .iter()
        .filter_map(|b| match b {
            Block::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn words(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn at_ms(e: &TranscriptEntry) -> Option<u64> {
    use time::format_description::well_known::Rfc3339;
    let t = time::OffsetDateTime::parse(e.at.as_deref()?, &Rfc3339).ok()?;
    u64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-19T09:00:00Z.
    const T0: u64 = 1_797_670_800_000;

    fn user(min: u64, text: &str) -> TranscriptEntry {
        let at = time::OffsetDateTime::from_unix_timestamp_nanos(
            i128::from(T0 + min * 60_000) * 1_000_000,
        )
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
        TranscriptEntry {
            role: "user".into(),
            at: Some(at),
            blocks: vec![Block::Text {
                text: text.into(),
                truncated: false,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn only_the_reply_sent_at_its_time_is_the_assistants() {
        let mut entries = vec![
            // The owner typed the same words an hour before.
            user(0, "Run it now"),
            user(58, "what's left?"),
            // The assistant's reply, a few seconds before its item.
            user(60, "Run  it now"),
            // And the owner again, just after.
            user(61, "Run it now"),
        ];
        let sent = vec![(T0 + 60 * 60_000 + 5_000, "Run it now".to_owned())];
        tag(&mut entries, &sent);
        let tagged: Vec<bool> = entries.iter().map(|e| e.by_assistant).collect();
        assert_eq!(tagged, [false, false, true, false]);
    }

    #[test]
    fn a_reply_far_from_any_send_or_from_a_subagent_is_not_tagged() {
        let mut entries = vec![user(0, "yes"), {
            let mut e = user(30, "yes");
            e.agent_id = Some("sub".into());
            e
        }];
        tag(&mut entries, &[(T0 + 30 * 60_000, "yes".to_owned())]);
        assert!(entries.iter().all(|e| !e.by_assistant));
    }
}
