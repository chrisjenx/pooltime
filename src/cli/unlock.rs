//! `pooltime unlock`: print a one-time code that turns an open read-only dashboard tab into a
//! managing one (type it into the tab's Unlock field), instead of opening a new tab like
//! `pooltime open`. The code goes to stdout only, never to a log; see [`crate::server::unlock`].
//! Works for a pool on another machine too (`pooltime pool use-remote`).

use super::client;
use crate::config::Paths;

pub async fn run(paths: &Paths) -> anyhow::Result<i32> {
    let c = client::require(paths).await?;
    c.check_manage().await?;
    let (code, mins) = super::open::unlock_code(&c).await?;
    println!("{code}");
    eprintln!(
        "type it into the dashboard's Unlock field ({}): works once, for {mins} minutes",
        if c.is_remote() {
            format!("the pool at {}", c.label())
        } else {
            c.base()
        }
    );
    Ok(0)
}
