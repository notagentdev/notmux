//! `notmux`: the command line, `notmux tui` and the session server, without
//! GPUI. The desktop app is the separate `notmux-app` binary.

fn main() {
    // `--version` before anything else (the updater validates binaries with it).
    if std::env::args().any(|a| a == "--version") {
        println!("notmux {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    std::process::exit(notmux_cli::run());
}
