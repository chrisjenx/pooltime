//! Claude Jobs: Slack DMs for Claude Code sessions that wait on you, on every machine of a pooltime
//! fleet, answerable from Slack. A pooltime plugin that sees pooltime only through the public
//! plugin protocol (`pooltime-plugin`). Setup: `docs/plugins-slack.md`.

pub mod blocks;
pub mod cards;
pub mod config;
pub mod mrkdwn;
pub mod quiet;
pub mod redact;
pub mod slack;
