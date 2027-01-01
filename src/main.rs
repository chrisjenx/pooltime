fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    match pooltime::cli::run_quiet_on_closed_pipe(args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}
