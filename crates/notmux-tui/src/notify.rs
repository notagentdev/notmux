//! Delivering notifications outside the client (herdr's `ui.toast.delivery`
//! `terminal` and `system`).

use std::io::Write;
use std::process::{Command, Stdio};

/// Strip what would end or break an escape sequence.
fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() && *c != ';').collect()
}

/// OSC 777 (urxvt, foot, Ghostty, WezTerm, …) and OSC 9 (iTerm2, kitty,
/// Windows Terminal, …): terminals ignore the one they do not know. Goes
/// through SSH to the terminal the user looks at.
pub fn terminal_sequences(title: &str, body: &str) -> String {
    let (title, body) = (clean(title), clean(body));
    format!("\x1b]777;notify;{title};{body}\x1b\\\x1b]9;{title}: {body}\x1b\\")
}

pub fn to_terminal(title: &str, body: &str) {
    let mut out = std::io::stdout();
    let _ = out.write_all(terminal_sequences(title, body).as_bytes());
    let _ = out.flush();
}

/// AppleScript string literal.
fn applescript(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The local OS notification service: `terminal-notifier`, falling back to
/// `osascript` on macOS; `notify-send` elsewhere. Falls back to the outer
/// terminal when nothing is available.
pub fn to_system(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.to_string());
    std::thread::spawn(move || {
        let quiet = |c: &mut Command| {
            c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        };
        let ran = |mut c: Command| {
            quiet(&mut c);
            c.status().is_ok_and(|s| s.success())
        };
        let delivered = if cfg!(target_os = "macos") {
            let mut tn = Command::new("terminal-notifier");
            tn.args(["-title", &title, "-message", &body, "-group", "notmux"]);
            ran(tn) || {
                let mut osa = Command::new("/usr/bin/osascript");
                osa.args([
                    "-e",
                    &format!("display notification {} with title {}", applescript(&body), applescript(&title)),
                ]);
                ran(osa)
            }
        } else if cfg!(windows) {
            false
        } else {
            let mut ns = Command::new("notify-send");
            ns.args(["--app-name=notmux", &title, &body]);
            ran(ns)
        };
        if !delivered {
            to_terminal(&title, &body);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequences_are_safe() {
        let s = terminal_sequences("Claude;Code", "done\x07now");
        assert_eq!(s, "\x1b]777;notify;ClaudeCode;donenow\x1b\\\x1b]9;ClaudeCode: donenow\x1b\\");
        assert_eq!(applescript("a \"b\""), "\"a \\\"b\\\"\"");
    }
}
