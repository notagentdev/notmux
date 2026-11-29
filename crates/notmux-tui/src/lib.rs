//! `notmux tui`: a terminal client for the NotMux session server, modelled
//! on herdr's TUI. It runs in any terminal, organises the terminals of one
//! or more machines (local and over SSH) in workspaces of tabs of split
//! panes, and detaching (`ctrl+b q`) leaves every terminal running.

mod app;
mod apptheme;
mod clipboard;
pub mod config;
mod copy;
mod git;
mod inputsource;
pub mod keymap;
mod kitty;
mod notify;
pub mod plugins;
mod projects;
mod sound;
mod tokens;

/// Whether version `a` is newer than `b` (numeric, dot-separated).
pub fn version_newer(a: &str, b: &str) -> bool {
    notmux_terminal::pty_server::client::is_newer(a, b)
}
pub mod keys;
pub mod layout;
mod popup;
pub mod render;
mod textfield;
mod signals;
pub mod theme;
mod ui;

use anyhow::Result;
use notmux_terminal::pty_server::client::connect_over_ssh;
use notmux_terminal::pty_server::{ClientEvent, LocalServer};
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
};
use ratatui::crossterm::execute;

pub use app::{Exit, Origin};

pub enum Target {
    /// The server of this machine; started when none runs.
    Local(LocalServer),
    /// `ssh <host> <remote_command> server bridge`.
    Ssh { host: String, remote_command: String },
}

/// Run the interactive client until the user detaches or every connection
/// is lost. Machines that cannot be reached are reported and skipped; at
/// least one must answer. The terminal is restored on every exit path,
/// panics included (`ratatui::init` installs the hook).
pub struct Options {
    /// Where `tui.toml` lives (the NotMux config directory).
    pub config_dir: std::path::PathBuf,
    /// The named session, shown in the tab bar; `None`: default.
    pub session: Option<String>,
    /// The theme selected in the NotMux app (used with `theme.name = "notmux"`).
    pub app_theme: String,
    /// Open focused and zoomed on this local terminal (`notmux agent attach`).
    pub attach: Option<String>,
}

pub fn run(targets: Vec<Target>, version: &str, options: Options) -> Result<Exit> {
    let (tx, rx) = std::sync::mpsc::channel::<(usize, ClientEvent)>();
    let mut machines = Vec::new();
    let mut notes = Vec::new();
    for target in targets {
        let index = machines.len();
        let tx = tx.clone();
        let on_event = move |event: ClientEvent| {
            let _ = tx.send((index, event));
        };
        match target {
            Target::Local(server) => match server.connect_or_start("notmux-tui", on_event) {
                Ok((client, mismatch)) => {
                    if mismatch {
                        notes.push(format!(
                            "local server runs notmux {} (this is {version})",
                            client.identity().version
                        ));
                    }
                    machines.push(app::Machine {
                        name: "local".into(),
                        client,
                        origin: Origin::Local,
                        link: None,
                    });
                }
                Err(e) => notes.push(format!("local: {e:#}")),
            },
            Target::Ssh {
                host,
                remote_command,
            } => match connect_over_ssh(
                &host,
                &remote_command,
                "notmux-tui",
                version,
                Box::new(on_event),
            ) {
                Ok((client, link)) => machines.push(app::Machine {
                    name: host,
                    client,
                    origin: Origin::Remote,
                    link: Some(link),
                }),
                Err(e) => notes.push(format!("{host}: {e:#}")),
            },
        }
    }
    if machines.is_empty() {
        anyhow::bail!("no machine reachable: {}", notes.join("; "));
    }
    let note = (!notes.is_empty()).then(|| notes.join(" · "));

    let app = app::App::new(machines, rx, note, &options)?;
    signals::install();
    let mouse = app.mouse_capture();
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    if mouse {
        let _ = execute!(std::io::stdout(), EnableMouseCapture);
    }
    let result = app.run(&mut terminal);
    if signals::terminal_hung_up() {
        // The terminal is gone, so there is nothing to restore — and every
        // failed write below is reported by ratatui with `eprintln!` (in
        // `restore` and in `Terminal`'s `Drop`), which panics on the dead
        // stderr; its panic hook then prints again and the client aborts.
        std::mem::forget(terminal);
        return result;
    }
    if mouse {
        // The pointer shape this client asked for ends with it.
        app::set_pointer("default");
        let _ = execute!(std::io::stdout(), DisableMouseCapture);
    }
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    // Not `ratatui::restore()`: it reports a failure with `eprintln!`, which
    // panics when the terminal has hung up — and the panic hook restores (and
    // prints) again, so the client aborted instead of leaving quietly.
    let _ = ratatui::try_restore();
    result
}
