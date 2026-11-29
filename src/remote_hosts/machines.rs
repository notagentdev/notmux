//! The machines reached over SSH, shared by the app's REMOTE section and
//! `notmux tui`: `<config dir>/tui-machines`, one `host [notmux path on
//! host]` per line, `#` comments.

use std::path::PathBuf;

pub const MACHINES_FILE: &str = "tui-machines";

/// `notmux` on the remote host's PATH (the CLI's `--remote-command` default).
pub const DEFAULT_REMOTE_COMMAND: &str = "notmux";

/// Parse the machines file: `(host, notmux command on host)` per entry.
pub fn parse_machines(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let host = words.next()?.to_string();
            let command = words.collect::<Vec<_>>().join(" ");
            let command = if command.is_empty() {
                DEFAULT_REMOTE_COMMAND.to_string()
            } else {
                command
            };
            Some((host, command))
        })
        .collect()
}

/// The host a line names, comments aside.
fn host_of_line(line: &str) -> Option<&str> {
    line.split('#').next().unwrap_or("").split_whitespace().next()
}

/// `text` with a line for `host` appended; `None` when the host is listed.
pub fn with_machine(text: &str, host: &str, remote_command: &str) -> Option<String> {
    if text.lines().any(|l| host_of_line(l) == Some(host)) {
        return None;
    }
    let command = remote_command.trim();
    let line = if command.is_empty() || command == DEFAULT_REMOTE_COMMAND {
        host.to_string()
    } else {
        format!("{host} {command}")
    };
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&line);
    out.push('\n');
    Some(out)
}

/// `text` without the lines of `host`; comments and other hosts stay.
pub fn without_machine(text: &str, host: &str) -> String {
    let mut out = String::new();
    for line in text.lines().filter(|l| host_of_line(l) != Some(host)) {
        out.push_str(line);
        out.push('\n');
    }
    out
}

pub fn machines_file() -> PathBuf {
    crate::workspace::persistence::config_dir().join(MACHINES_FILE)
}

/// The listed machines (none when the file is missing).
pub fn load() -> Vec<(String, String)> {
    std::fs::read_to_string(machines_file())
        .map(|text| parse_machines(&text))
        .unwrap_or_default()
}

/// Add a machine; `Ok(false)` when it is listed already.
pub fn add(host: &str, remote_command: &str) -> std::io::Result<bool> {
    let file = machines_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let Some(updated) = with_machine(&text, host, remote_command) else {
        return Ok(false);
    };
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&file, updated)?;
    Ok(true)
}

/// Remove a machine's lines.
pub fn remove(host: &str) -> std::io::Result<()> {
    let file = machines_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    std::fs::write(&file, without_machine(&text, host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_appends_one_line_and_keeps_the_rest() {
        let text = "# devboxes\ndevbox";
        assert_eq!(
            with_machine(text, "build", "~/.local/bin/notmux").as_deref(),
            Some("# devboxes\ndevbox\nbuild ~/.local/bin/notmux\n")
        );
        assert_eq!(with_machine("", "me@pi", "notmux").as_deref(), Some("me@pi\n"));
        assert_eq!(with_machine("", "pi", "  ").as_deref(), Some("pi\n"));
    }

    #[test]
    fn a_listed_host_is_not_added_twice() {
        assert_eq!(with_machine("devbox  # main\n", "devbox", "notmux"), None);
    }

    #[test]
    fn removing_drops_only_that_hosts_lines() {
        let text = "# devboxes\ndevbox\nbuild ~/bin/notmux # big\ndevboxer\n";
        assert_eq!(
            without_machine(text, "build"),
            "# devboxes\ndevbox\ndevboxer\n"
        );
        assert_eq!(without_machine(text, "devbox"), "# devboxes\nbuild ~/bin/notmux # big\ndevboxer\n");
    }

    #[test]
    fn an_added_machine_parses_back() {
        let text = with_machine("", "build", "/opt/notmux").unwrap_or_default();
        assert_eq!(parse_machines(&text), vec![("build".to_string(), "/opt/notmux".to_string())]);
    }
}
