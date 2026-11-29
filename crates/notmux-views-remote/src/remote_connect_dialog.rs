//! Add a remote machine: an SSH host (as `ssh` understands it — `user@host`
//! or an ssh-config alias) and, optionally, the path of `notmux` there.
//! The app reaches it with `ssh <host> <notmux> server bridge`, as
//! `notmux tui --ssh <host> [--remote-command <path>]` does.

use crate::Cancel;
use gpui::prelude::*;
use gpui::*;
use notmux_ui::button::{button, button_primary};
use notmux_ui::input::{input_container, labeled_input};
use notmux_ui::modal::{modal_backdrop, modal_content, modal_header};
use notmux_ui::simple_input::{SimpleInput, SimpleInputState};
use notmux_ui::theme::theme;
use notmux_ui::tokens::{ui_text_md, ui_text_ms, ui_text_sm};

/// `notmux` on the host's PATH.
const DEFAULT_REMOTE_COMMAND: &str = "notmux";

pub struct RemoteConnectDialog {
    focus_handle: FocusHandle,
    host_input: Entity<SimpleInputState>,
    command_input: Entity<SimpleInputState>,
    status: DialogStatus,
    initial_focus_done: bool,
}

#[derive(Clone)]
enum DialogStatus {
    Idle,
    Testing,
    TestSuccess(String),
    Failed(String),
}

pub enum RemoteConnectDialogEvent {
    Close,
    /// Add this machine and connect to it.
    Add { host: String, remote_command: String },
}

impl notmux_ui::overlay::CloseEvent for RemoteConnectDialogEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}

impl EventEmitter<RemoteConnectDialogEvent> for RemoteConnectDialog {}

impl RemoteConnectDialog {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let host_input = cx.new(|cx| SimpleInputState::new(cx).placeholder("user@host or ssh-config alias..."));
        let command_input =
            cx.new(|cx| SimpleInputState::new(cx).placeholder("notmux (path on the host, optional)"));
        Self {
            focus_handle: cx.focus_handle(),
            host_input,
            command_input,
            status: DialogStatus::Idle,
            initial_focus_done: false,
        }
    }

    fn close(&self, cx: &mut Context<Self>) {
        cx.emit(RemoteConnectDialogEvent::Close);
    }

    fn values(&self, cx: &Context<Self>) -> (String, String) {
        let host = self.host_input.read(cx).value().trim().to_string();
        let command = self.command_input.read(cx).value().trim().to_string();
        (host, command)
    }

    /// Reach the host's session server once and report its version.
    fn test_connection(&mut self, cx: &mut Context<Self>) {
        let (host, command) = self.values(cx);
        if host.is_empty() {
            self.status = DialogStatus::Failed("Enter a host".to_string());
            cx.notify();
            return;
        }
        let command = if command.is_empty() {
            DEFAULT_REMOTE_COMMAND.to_string()
        } else {
            command
        };
        self.status = DialogStatus::Testing;
        cx.notify();
        let test = cx.background_executor().spawn(async move {
            let (client, ssh) = notmux_terminal::pty_server::client::connect_over_ssh(
                &host,
                &command,
                "notmux-app (test)",
                env!("CARGO_PKG_VERSION"),
                Box::new(|_| {}),
            )?;
            let version = client.identity().version;
            ssh.close();
            anyhow::Ok(version)
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let status = match test.await {
                Ok(version) => DialogStatus::TestSuccess(version),
                Err(e) => DialogStatus::Failed(format!("{e:#}")),
            };
            let _ = this.update(cx, |this, cx| {
                this.status = status;
                cx.notify();
            });
        })
        .detach();
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        let (host, remote_command) = self.values(cx);
        if host.is_empty() {
            self.status = DialogStatus::Failed("Enter a host".to_string());
            cx.notify();
            return;
        }
        cx.emit(RemoteConnectDialogEvent::Add { host, remote_command });
    }
}

impl Render for RemoteConnectDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let focus_handle = self.focus_handle.clone();
        let is_busy = matches!(self.status, DialogStatus::Testing);

        if !self.initial_focus_done {
            self.initial_focus_done = true;
            self.host_input.update(cx, |input, cx| {
                input.focus(window, cx);
            });
        }

        let status_element = match &self.status {
            DialogStatus::Idle => div().into_any_element(),
            DialogStatus::Testing => div()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_secondary))
                .child("Connecting over SSH...")
                .into_any_element(),
            DialogStatus::TestSuccess(version) => div()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.term_green))
                .child(format!("NotMux server reachable (v{})", version))
                .into_any_element(),
            DialogStatus::Failed(err) => div()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.term_red))
                .child(format!("Failed: {}", err))
                .into_any_element(),
        };

        modal_backdrop("remote-connect-backdrop", &t)
            .track_focus(&focus_handle)
            .key_context("RemoteConnectDialog")
            .items_center()
            .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                this.close(cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.close(cx);
                }),
            )
            .child(
                modal_content("remote-connect-modal", &t)
                    .w(px(450.0))
                    .child(modal_header(
                        "Connect to Remote NotMux over SSH",
                        None::<&str>,
                        &t,
                        cx,
                        cx.listener(|this, _, _, cx| this.close(cx)),
                    ))
                    .child(
                        div()
                            .p(px(16.0))
                            .flex()
                            .flex_col()
                            .gap(px(12.0))
                            .child(
                                labeled_input("Host:", &t).child(
                                    input_container(&t, None).child(
                                        SimpleInput::new(&self.host_input).text_size(ui_text_md(cx)),
                                    ),
                                ),
                            )
                            .child(
                                labeled_input("notmux on the host:", &t).child(
                                    input_container(&t, None).child(
                                        SimpleInput::new(&self.command_input).text_size(ui_text_md(cx)),
                                    ),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(ui_text_sm(cx))
                                    .text_color(rgb(t.text_muted))
                                    .child(
                                        "Runs `ssh <host> notmux server bridge` (key or agent login, no password prompt). \
                                         The machine is also listed for `notmux tui`.",
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        button("test-connection-btn", "Test Connection", &t)
                                            .when(!is_busy, |el| {
                                                el.on_click(cx.listener(|this, _, _window, cx| {
                                                    this.test_connection(cx);
                                                }))
                                            })
                                            .when(is_busy, |el| el.opacity(0.5)),
                                    )
                                    .child(status_element),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.0))
                                    .justify_end()
                                    .child(button("cancel-connect-btn", "Cancel", &t).on_click(cx.listener(
                                        |this, _, _window, cx| {
                                            this.close(cx);
                                        },
                                    )))
                                    .child(button_primary("confirm-connect-btn", "Connect", &t).on_click(
                                        cx.listener(|this, _, _window, cx| {
                                            this.add(cx);
                                        }),
                                    )),
                            ),
                    ),
            )
    }
}

notmux_ui::impl_focusable!(RemoteConnectDialog);
