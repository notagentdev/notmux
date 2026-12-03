//! End-to-end tests of the session server: the real `notmux` binary runs as
//! `notmux server run` in its own process (and, after a handoff, as its
//! successor), and clients talk to it over its socket — as the app and
//! `notmux tui` do. Modelled on herdr's `tests/` (detach_reattach,
//! multi_client, live_handoff, session_restore, broken_pipe).
//!
//! Every server lives in its own temporary config directory and is stopped
//! when its test ends, with all its terminals.

#![cfg(unix)]

mod support;

use anyhow::{Context, Result};
use notmux_terminal::pty_server::protocol::{
    CellSide, ClientMessage, Frame, PROTOCOL_VERSION, ServerMessage, decode_control, encode_control, read_frame,
    write_frames,
};
use notmux_terminal::pty_server::{ClientEvent, ServerClient, ShownTerminal};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use support::*;

/// A client that closes shows nothing anymore, but the terminal keeps
/// running; the next client sees the same screen at once, nothing replayed.
#[test]
fn detach_and_reattach_keep_the_terminal_and_its_screen() -> Result<()> {
    let server = TestServer::start("reattach")?;
    let (first, rx) = server.connect("first")?;
    let info = first.spawn_shown("t-reattach", shell("echo before-detach; exec cat"), false, size(40, 6))?;
    let pid = info.pid.context("a pid")?;
    let term = ShownTerminal::new(first.clone(), "t-reattach");
    wait_screen(&rx, &term, |t| contains(t, "before-detach"))?;
    drop(term);
    drop(first);

    let (second, rx) = server.connect("second")?;
    let info = second.subscribe("t-reattach")?.context("the terminal is still there")?;
    assert!(!info.exited);
    assert_eq!(info.pid, Some(pid));
    let term = ShownTerminal::new(second.clone(), "t-reattach");
    wait_screen(&rx, &term, |t| contains(t, "before-detach"))?;
    // The program kept running: it still echoes.
    term.send_bytes(b"after-reattach\n");
    wait_screen(&rx, &term, |t| contains(t, "after-reattach"))?;
    Ok(())
}

/// Two clients show one terminal: what one types, both see; one selection,
/// one scroll position; a resize reaches the other's surface.
#[test]
fn clients_share_one_terminal() -> Result<()> {
    let server = TestServer::start("multi")?;
    let (a, rx_a) = server.connect("a")?;
    let (b, rx_b) = server.connect("b")?;
    a.spawn_shown("t-multi", shell("exec cat"), false, size(30, 5))?;
    let term_a = ShownTerminal::new(a.clone(), "t-multi");
    wait_screen(&rx_a, &term_a, |t| t.size() == (30, 5))?;
    b.subscribe("t-multi")?.context("subscribed")?;
    let term_b = ShownTerminal::new(b.clone(), "t-multi");
    wait_screen(&rx_b, &term_b, |t| t.size() == (30, 5))?;

    term_b.send_bytes(b"typed-by-b");
    wait_screen(&rx_a, &term_a, |t| contains(t, "typed-by-b"))?;

    term_a.start_selection(0, 0, CellSide::Left);
    term_a.update_selection(4, 0, CellSide::Right);
    wait_screen(&rx_b, &term_b, |t| {
        t.with_surface(|s| s.cell(0, 2).is_some_and(|c| c.has(notmux_terminal::surface::flags::SELECTED)))
    })?;
    assert_eq!(term_b.get_selected_text().as_deref(), Some("typed"));

    term_b.resize(50, 8);
    wait_screen(&rx_a, &term_a, |t| t.size() == (50, 8))?;
    Ok(())
}

/// `notmux server upgrade`: the terminals move to a new server process
/// without stopping; clients follow and see the same screens; the programs
/// keep running.
#[test]
fn a_live_handoff_keeps_terminals_screens_and_programs() -> Result<()> {
    let server = TestServer::start("handoff")?;
    let (client, rx) = server.connect("viewer")?;
    client.spawn_shown("t-handoff", shell("echo history-line; exec cat"), false, size(40, 6))?;
    let term = ShownTerminal::new(client.clone(), "t-handoff");
    wait_screen(&rx, &term, |t| contains(t, "history-line"))?;
    let before = client.identity();

    client.upgrade(&PathBuf::from(BINARY))?;
    wait_until("a new server took over", || {
        client.is_connected() && client.identity().pid != before.pid
    })
    .with_context(|| server.log())?;

    // The client subscribed again and got the complete surface.
    wait_screen(&rx, &term, |t| contains(t, "history-line"))?;
    term.send_bytes(b"still-alive\n");
    wait_screen(&rx, &term, |t| contains(t, "still-alive"))?;
    let listed = client.list()?;
    assert!(listed.iter().any(|t| t.terminal_id == "t-handoff" && !t.exited));
    Ok(())
}

/// A stop saves the terminals; the next server restores them with their
/// history, and starting one again continues below it.
#[test]
fn a_restart_restores_terminals_with_their_history() -> Result<()> {
    let mut server = TestServer::start("restore")?;
    {
        let (client, rx) = server.connect("first")?;
        client.spawn_shown("t-restore", shell("echo saved-history; exec cat"), false, size(40, 6))?;
        let term = ShownTerminal::new(client.clone(), "t-restore");
        wait_screen(&rx, &term, |t| contains(t, "saved-history"))?;
        client.stop_server()?;
    }
    wait_until("the server stopped", || server.local().connect("probe", Box::new(|_| {})).is_err())?;
    server.restart()?;

    let (client, rx) = server.connect("second")?;
    let info = client
        .list()?
        .into_iter()
        .find(|t| t.terminal_id == "t-restore")
        .context("the terminal is restorable")?;
    assert!(info.dormant && info.exited);

    // Started again under its id, it continues its history.
    client.spawn_shown("t-restore", shell("echo restarted; exec cat"), false, size(40, 6))?;
    let term = ShownTerminal::new(client.clone(), "t-restore");
    wait_screen(&rx, &term, |t| contains(t, "saved-history") && contains(t, "restarted"))
        .with_context(|| server.log())?;
    let text = screen_text(&term);
    let saved = text.find("saved-history").context("saved history")?;
    let restarted = text.find("restarted").context("new output")?;
    assert!(saved < restarted, "{text}");
    Ok(())
}

fn server_rss_kib(pid: u32) -> Result<u64> {
    let out = Command::new("ps").args(["-o", "rss=", "-p", &pid.to_string()]).output()?;
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .context("ps rss")
}

/// A client that stops reading stalls nothing: the program keeps writing,
/// the other clients keep getting surfaces, the server keeps answering, and
/// it queues no stale screens for the stalled client (herdr's broken_pipe,
/// "stop queuing stale screens"). Once that client reads again it gets the
/// current screen at once.
#[test]
fn a_client_that_stops_reading_stalls_nothing() -> Result<()> {
    let server = TestServer::start("stalled")?;
    let (client, rx) = server.connect("reader")?;
    client.spawn_shown("t-flood", shell("exec yes flood-line"), false, size(120, 40))?;
    let term = ShownTerminal::new(client.clone(), "t-flood");
    wait_screen(&rx, &term, |t| contains(t, "flood-line"))?;
    let pid = client.identity().pid;

    // A raw connection that subscribes and then does not read.
    let mut stalled = std::os::unix::net::UnixStream::connect(&server.socket)?;
    let hello = encode_control(&ClientMessage::Hello {
        protocol: PROTOCOL_VERSION,
        version: env!("CARGO_PKG_VERSION").into(),
        client: "stalled".into(),
    })?;
    let subscribe = encode_control(&ClientMessage::Subscribe {
        request: 1,
        terminal_id: "t-flood".into(),
    })?;
    write_frames(&mut stalled, &[hello, subscribe])?;

    let rss_before = server_rss_kib(pid)?;
    let until = Instant::now() + Duration::from_secs(6);
    let mut surfaces = 0;
    while Instant::now() < until {
        while let Ok(event) = rx.try_recv() {
            if matches!(event, ClientEvent::Surface(_)) {
                surfaces += 1;
            }
        }
        // Requests are answered promptly.
        let asked = Instant::now();
        client.list()?;
        anyhow::ensure!(asked.elapsed() < Duration::from_secs(2), "the server stalled");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(surfaces > 20, "the reading client got only {surfaces} surfaces");
    // Without skipping, the stalled client's queue would grow by megabytes
    // a second.
    let grown = server_rss_kib(pid)?.saturating_sub(rss_before);
    assert!(grown < 64 * 1024, "the server grew by {grown} KiB for a stalled client");

    // Reading again, it catches up with complete, current screens.
    stalled.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut last_full = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match read_frame(&mut stalled)? {
            Some(Frame::Surface(frame)) => {
                if let notmux_terminal::pty_server::protocol::SurfaceUpdate::Full(surface) = frame.update {
                    last_full = Some(surface);
                    break;
                }
            }
            Some(_) => {}
            None => break,
        }
    }
    let surface = last_full.context("the stalled client never got a complete surface")?;
    assert!((0..surface.rows).any(|r| surface.row_text(r).contains("flood-line")));
    client.kill("t-flood");
    Ok(())
}

fn layout_request(
    client: &ServerClient,
    request: notmux_layout::shared::LayoutRequest,
) -> Result<notmux_layout::shared::LayoutResponse> {
    let body = serde_json::to_string(&notmux_layout::shared::LayoutEnvelope::new(request))?;
    Ok(serde_json::from_str(&client.extension(&body, TIMEOUT)?)?)
}

/// The sidebar order lives in the server: one client moves an entry, every
/// other client hears it, and it survives a restart.
#[test]
fn the_sidebar_order_is_kept_by_the_server_for_every_client() -> Result<()> {
    use notmux_layout::shared::{LayoutEvent, LayoutRequest, LayoutResponse};
    let mut server = TestServer::start("order")?;
    let (mover, _rx) = server.connect("mover")?;
    let (watcher, watcher_rx) = server.connect("watcher")?;
    let order: Vec<String> = ["p2", "folder", "p1"].iter().map(|s| s.to_string()).collect();
    layout_request(&mover, LayoutRequest::Order { order: order.clone() })?;

    let deadline = Instant::now() + TIMEOUT;
    let heard = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = watcher_rx.recv_timeout(left).context("no order event")?;
        if let ClientEvent::Extension { body } = event
            && let Ok(LayoutEvent::OrderChanged { order }) = serde_json::from_str::<LayoutEvent>(&body)
        {
            break order;
        }
    };
    assert_eq!(heard, order);
    drop(watcher);

    mover.stop_server()?;
    wait_until("the server stopped", || server.local().connect("probe", Box::new(|_| {})).is_err())?;
    server.restart()?;
    let (client, _rx) = server.connect("later")?;
    match layout_request(&client, LayoutRequest::List)? {
        LayoutResponse::Projects { order: kept, .. } => assert_eq!(kept, order),
        other => anyhow::bail!("unexpected answer {other:?}"),
    }
    Ok(())
}

/// Folded worktree groups live in the server like the order: one client
/// (the TUI or the app) folds a group, every other client hears it, and it
/// survives a restart.
#[test]
fn folded_worktree_groups_are_kept_by_the_server_for_every_client() -> Result<()> {
    use notmux_layout::shared::{LayoutEvent, LayoutRequest, LayoutResponse};
    let mut server = TestServer::start("collapsed")?;
    let (folder, _rx) = server.connect("folder")?;
    let (watcher, watcher_rx) = server.connect("watcher")?;
    let groups: Vec<String> = vec!["p1".to_string()];
    layout_request(&folder, LayoutRequest::Collapsed { groups: groups.clone() })?;

    let deadline = Instant::now() + TIMEOUT;
    let heard = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = watcher_rx.recv_timeout(left).context("no collapsed event")?;
        if let ClientEvent::Extension { body } = event
            && let Ok(LayoutEvent::CollapsedChanged { groups }) = serde_json::from_str::<LayoutEvent>(&body)
        {
            break groups;
        }
    };
    assert_eq!(heard, groups);
    drop(watcher);

    folder.stop_server()?;
    wait_until("the server stopped", || server.local().connect("probe", Box::new(|_| {})).is_err())?;
    server.restart()?;
    let (client, _rx) = server.connect("later")?;
    match layout_request(&client, LayoutRequest::List)? {
        LayoutResponse::Projects { collapsed, .. } => assert_eq!(collapsed, groups),
        other => anyhow::bail!("unexpected answer {other:?}"),
    }
    Ok(())
}

/// The agent hooks' CLI calls reach the session server: an agent without
/// screen rules (here a program named `notagent-lite`) gets its state from
/// `notmux agent-status` and `notmux notify`, also without the app.
#[test]
fn hook_commands_report_agent_states_to_the_server() -> Result<()> {
    // The CLI finds the server of its config directory; start it there.
    let server = TestServer::start_for_cli("hooks")?;
    let config = server.config.clone();
    // A script, not a link to `sleep`: on the Linux CI runner such a link
    // exited at once.
    let agent = server.dir.join("notagent-lite");
    std::fs::write(&agent, "#!/bin/sh\nsleep 60\n")?;
    std::fs::set_permissions(&agent, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let (client, _rx) = server.connect("hooks")?;
    client.spawn("t-agent", shell(&format!("exec '{}' 60", agent.display())), false, size(40, 6))?;
    let state = |client: &ServerClient| -> Option<String> {
        client
            .list()
            .ok()?
            .into_iter()
            .find(|t| t.terminal_id == "t-agent")
            .and_then(|t| t.agent_state)
    };
    // What the server lists for the terminal, for a failure message.
    let listed = |client: &ServerClient| -> String {
        match client.list() {
            Ok(list) => list
                .into_iter()
                .find(|t| t.terminal_id == "t-agent")
                .map(|t| {
                    format!(
                        "pid {:?}, foreground {:?} ({:?}), kind {:?}, state {:?}, exited {}",
                        t.pid, t.foreground, t.foreground_pid, t.agent_kind, t.agent_state, t.exited
                    )
                })
                .unwrap_or_else(|| "not listed".into()),
            Err(e) => format!("no listing: {e:#}"),
        }
    };
    let hook = |args: &[&str]| -> Result<()> {
        let out = Command::new(BINARY)
            .args(args)
            .env("NOTMUX_CONFIG_DIR", &config)
            .env("NOTMUX_TERMINAL_ID", "t-agent")
            .stdin(Stdio::null())
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "notmux {args:?} failed: {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    hook(&["agent-status", "working"])?;
    wait_until("working", || state(&client).as_deref() == Some("working"))
        .with_context(|| format!("listed: {}\nserver log:\n{}", listed(&client), server.log()))?;
    hook(&["notify", "--title", "notagent-lite", "--body", "Turn complete"])?;
    wait_until("done", || state(&client).as_deref() == Some("done"))
        .with_context(|| format!("listed: {}\nserver log:\n{}", listed(&client), server.log()))?;
    client.kill("t-agent");
    Ok(())
}

/// A second server for the same socket gives up with an error and leaves
/// the first one serving (herdr's duplicate_server_start_fails_gracefully).
#[test]
fn a_second_server_on_the_same_socket_fails_and_the_first_keeps_running() -> Result<()> {
    let server = TestServer::start("duplicate")?;
    let (client, _rx) = server.connect("first")?;
    let first = client.identity().pid;

    let mut second = TestServer::spawn_process(&server.dir, &server.socket)?;
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        if let Some(status) = second.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = second.kill();
            let _ = second.wait();
            anyhow::bail!("the second server kept running");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success(), "the second server exited with {status}");
    let log = server.log();
    assert!(log.contains("another notmux server already owns"), "{log}");

    let (later, _rx) = server.connect("later")?;
    assert_eq!(later.identity().pid, first);
    later.list()?;
    Ok(())
}

/// A client that speaks another protocol gets a refusal naming the
/// server's protocol, then the server closes the connection
/// (herdr's client_handshake_rejects_incompatible_version).
#[test]
fn a_client_with_another_protocol_is_refused() -> Result<()> {
    let server = TestServer::start("protocol")?;
    let mut stream = UnixStream::connect(&server.socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let hello = encode_control(&ClientMessage::Hello {
        protocol: PROTOCOL_VERSION + 1,
        version: "99.0.0".into(),
        client: "future".into(),
    })?;
    write_frames(&mut stream, &[hello])?;
    match read_frame(&mut stream)? {
        Some(Frame::Control(payload)) => match decode_control::<ServerMessage>(&payload)? {
            ServerMessage::Refused { protocol, reason, .. } => {
                assert_eq!(protocol, PROTOCOL_VERSION);
                assert!(reason.contains(&format!("protocol {}", PROTOCOL_VERSION + 1)), "{reason}");
            }
            other => anyhow::bail!("expected a refusal, got {other:?}"),
        },
        other => anyhow::bail!("expected a refusal, got {other:?}"),
    }
    assert!(read_frame(&mut stream)?.is_none(), "the connection stayed open");

    let (client, _rx) = server.connect("current")?;
    client.list()?;
    Ok(())
}

/// A connection that never says hello is closed after the handshake
/// timeout and blocks nobody (herdr's no_hello_client_closed_within_five_seconds).
#[test]
fn a_connection_without_hello_is_closed() -> Result<()> {
    let server = TestServer::start("no-hello")?;
    let mut silent = UnixStream::connect(&server.socket)?;
    silent.set_read_timeout(Some(Duration::from_secs(10)))?;
    let opened = Instant::now();

    // Others are served meanwhile.
    let (client, _rx) = server.connect("other")?;
    client.list()?;

    assert!(read_frame(&mut silent)?.is_none(), "the server sent something");
    let waited = opened.elapsed();
    assert!(waited < Duration::from_secs(8), "closed only after {waited:?}");
    Ok(())
}

/// Closing a terminal ends the programs inside it, also those in the
/// background (herdr's closing_pane_terminates_processes_inside_it).
#[test]
fn closing_a_terminal_terminates_processes_inside_it() -> Result<()> {
    let server = TestServer::start("close-kills")?;
    let (client, _rx) = server.connect("closer")?;
    let pid_file = server.dir.join("child.pid");
    let script = format!("sleep 300 & echo $! > '{}'; exec cat", pid_file.display());
    client.spawn("t-close", shell(&script), false, size(40, 6))?;
    let read_pid = || -> Option<u32> { std::fs::read_to_string(&pid_file).ok()?.trim().parse().ok() };
    wait_until("the shell wrote the child's pid", || read_pid().is_some())?;
    let pid = read_pid().context("the child's pid")?;
    assert!(process_exists(pid), "the child did not start");

    client.kill("t-close");
    wait_until("the background child is gone", || !process_exists(pid))?;
    assert!(!client.list()?.iter().any(|t| t.terminal_id == "t-close"));
    Ok(())
}

/// What a program writes while no client watches is on the screen of the
/// next client (herdr's output_accumulated_while_detached_visible_on_reattach).
#[test]
fn output_written_while_no_client_watches_is_shown_on_reattach() -> Result<()> {
    let server = TestServer::start("away")?;
    let go = server.dir.join("go");
    {
        let (client, rx) = server.connect("first")?;
        let script = format!(
            "echo waiting; while [ ! -e '{}' ]; do sleep 0.1; done; echo written-while-away; exec cat",
            go.display()
        );
        client.spawn_shown("t-away", shell(&script), false, size(40, 6))?;
        let term = ShownTerminal::new(client.clone(), "t-away");
        wait_screen(&rx, &term, |t| contains(t, "waiting"))?;
    }
    std::fs::write(&go, "")?;
    // The loop checks every 0.1 s: the line is written before anyone looks.
    std::thread::sleep(Duration::from_millis(600));

    let (client, rx) = server.connect("second")?;
    client.subscribe("t-away")?.context("the terminal is still there")?;
    let term = ShownTerminal::new(client.clone(), "t-away");
    wait_screen(&rx, &term, |t| contains(t, "waiting") && contains(t, "written-while-away"))?;
    Ok(())
}
