//! `pooltime-plugin-slack`: Claude Jobs as a standalone plugin executable (pooltime also runs the
//! same code built in, as `pooltime plugin exec slack`).

#[tokio::main]
async fn main() {
    if let Err(e) = pooltime_plugin_slack::main_stdio().await {
        eprintln!("pooltime-plugin-slack: {e:#}");
        std::process::exit(1);
    }
}
