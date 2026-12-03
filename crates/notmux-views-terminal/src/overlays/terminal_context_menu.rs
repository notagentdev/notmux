//! Context menu for terminal content (right-click on terminal area).

use crate::actions::Cancel;
use gpui::prelude::*;
use gpui::*;
use notmux_ui::menu::{
    context_menu_panel, menu_item, menu_item_conditional, menu_item_with_color, menu_separator,
};
use notmux_ui::theme::theme;
use notmux_workspace::state::SplitDirection;

/// Event emitted by TerminalContextMenu
pub enum TerminalContextMenuEvent {
    Close,
    Copy {
        terminal_id: String,
    },
    Paste {
        terminal_id: String,
    },
    Clear {
        terminal_id: String,
    },
    SelectAll {
        terminal_id: String,
    },
    Split {
        project_id: String,
        layout_path: Vec<usize>,
        direction: SplitDirection,
    },
    CloseTerminal {
        project_id: String,
        terminal_id: String,
    },
    OpenLink {
        url: String,
    },
    CopyLink {
        url: String,
    },
    TogglePin {
        project_id: String,
        layout_path: Vec<usize>,
    },
    /// Type the recorded agent resume command into this pane's terminal.
    ResumeAgent {
        project_id: String,
        layout_path: Vec<usize>,
        terminal_id: String,
    },
    /// Right clicks on the pane go to its program (`to_pane`) or open this
    /// menu (herdr's "Send right-clicks to pane").
    SetRightClick {
        terminal_id: String,
        to_pane: bool,
    },
}

/// Context menu for terminal content
pub struct TerminalContextMenu {
    terminal_id: String,
    project_id: String,
    layout_path: Vec<usize>,
    position: Point<Pixels>,
    has_selection: bool,
    /// URL at the right-click position (if any).
    link_url: Option<String>,
    /// Some(is_pinned) when the pane can be pinned (local project), None otherwise.
    pin_state: Option<bool>,
    /// Whether right clicks on the pane go to its program; while they do,
    /// this menu opens with a modifier held.
    right_click_to_pane: bool,
    focus_handle: FocusHandle,
}

impl TerminalContextMenu {
    pub fn new(
        terminal_id: String,
        project_id: String,
        layout_path: Vec<usize>,
        position: Point<Pixels>,
        has_selection: bool,
        link_url: Option<String>,
        pin_state: Option<bool>,
        right_click_to_pane: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        Self {
            terminal_id,
            project_id,
            layout_path,
            position,
            has_selection,
            link_url,
            pin_state,
            right_click_to_pane,
            focus_handle,
        }
    }

    fn close(&self, cx: &mut Context<Self>) {
        cx.emit(TerminalContextMenuEvent::Close);
    }
}

impl EventEmitter<TerminalContextMenuEvent> for TerminalContextMenu {}

impl Render for TerminalContextMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);

        // Focus on first render
        if !self.focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }

        let position = self.position;
        let has_selection = self.has_selection;
        let link_url = self.link_url.clone();

        div()
            .track_focus(&self.focus_handle)
            .key_context("TerminalContextMenu")
            .on_action(cx.listener(|this, _: &Cancel, _window, cx| {
                this.close(cx);
            }))
            .absolute()
            .inset_0()
            .id("terminal-context-menu-backdrop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    this.close(cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _window, cx| {
                    this.close(cx);
                }),
            )
            .child(deferred(
                anchored().position(position).snap_to_window().child(
                    context_menu_panel("terminal-context-menu", &t)
                        // Open in Browser (conditional - requires URL at click position)
                        .when(link_url.is_some(), |el| {
                            let url = link_url.clone().expect("guarded by is_some() in when()");
                            let url2 = url.clone();
                            el.child(
                                menu_item(
                                    "ctx-open-link",
                                    "icons/external-link.svg",
                                    "Open in Browser",
                                    &t,
                                )
                                .on_click(cx.listener(
                                    move |_this, _, _window, cx| {
                                        cx.emit(TerminalContextMenuEvent::OpenLink {
                                            url: url.clone(),
                                        });
                                    },
                                )),
                            )
                            // Copy Link
                            .child(
                                menu_item("ctx-copy-link", "icons/link.svg", "Copy Link", &t)
                                    .on_click(cx.listener(move |_this, _, _window, cx| {
                                        cx.emit(TerminalContextMenuEvent::CopyLink {
                                            url: url2.clone(),
                                        });
                                    })),
                            )
                            .child(menu_separator(&t))
                        })
                        // Copy (conditional - requires selection)
                        .child(
                            menu_item_conditional(
                                "ctx-copy",
                                "icons/copy.svg",
                                "Copy",
                                has_selection,
                                &t,
                            )
                            .when(has_selection, |el| {
                                el.on_click(cx.listener(|this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::Copy {
                                        terminal_id: this.terminal_id.clone(),
                                    });
                                }))
                            }),
                        )
                        // Paste
                        .child(
                            menu_item("ctx-paste", "icons/clipboard-paste.svg", "Paste", &t)
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::Paste {
                                        terminal_id: this.terminal_id.clone(),
                                    });
                                })),
                        )
                        .child(menu_separator(&t))
                        // Clear
                        .child(
                            menu_item("ctx-clear", "icons/eraser.svg", "Clear", &t).on_click(
                                cx.listener(|this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::Clear {
                                        terminal_id: this.terminal_id.clone(),
                                    });
                                }),
                            ),
                        )
                        // Select All
                        .child(
                            menu_item("ctx-select-all", "icons/select-all.svg", "Select All", &t)
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::SelectAll {
                                        terminal_id: this.terminal_id.clone(),
                                    });
                                })),
                        )
                        // Resume Agent Session
                        .child(
                            menu_item(
                                "ctx-resume-agent",
                                "icons/history.svg",
                                "Resume Agent Session",
                                &t,
                            )
                            .on_click(cx.listener(|this, _, _window, cx| {
                                cx.emit(TerminalContextMenuEvent::ResumeAgent {
                                    project_id: this.project_id.clone(),
                                    layout_path: this.layout_path.clone(),
                                    terminal_id: this.terminal_id.clone(),
                                });
                            })),
                        )
                        .child(menu_separator(&t))
                        // Split Horizontal
                        .child(
                            menu_item(
                                "ctx-split-h",
                                "icons/split-horizontal.svg",
                                "Split Horizontal",
                                &t,
                            )
                            .on_click(cx.listener(
                                |this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::Split {
                                        project_id: this.project_id.clone(),
                                        layout_path: this.layout_path.clone(),
                                        direction: SplitDirection::Horizontal,
                                    });
                                },
                            )),
                        )
                        // Split Vertical
                        .child(
                            menu_item(
                                "ctx-split-v",
                                "icons/split-vertical.svg",
                                "Split Vertical",
                                &t,
                            )
                            .on_click(cx.listener(
                                |this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::Split {
                                        project_id: this.project_id.clone(),
                                        layout_path: this.layout_path.clone(),
                                        direction: SplitDirection::Vertical,
                                    });
                                },
                            )),
                        )
                        // Pin / Unpin (local projects only)
                        .children(self.pin_state.map(|is_pinned| {
                            menu_item(
                                "ctx-toggle-pin",
                                if is_pinned {
                                    "icons/unpin.svg"
                                } else {
                                    "icons/pinned.svg"
                                },
                                if is_pinned { "Unpin" } else { "Pin" },
                                &t,
                            )
                            .on_click(cx.listener(|this, _, _window, cx| {
                                cx.emit(TerminalContextMenuEvent::TogglePin {
                                    project_id: this.project_id.clone(),
                                    layout_path: this.layout_path.clone(),
                                });
                            }))
                        }))
                        // Right clicks to the program (vim, htop, … reading
                        // the mouse) or to this menu.
                        .child(
                            menu_item(
                                "ctx-right-click",
                                if self.right_click_to_pane {
                                    "icons/menu.svg"
                                } else {
                                    "icons/terminal.svg"
                                },
                                if self.right_click_to_pane {
                                    "Use NotMux Right-Click Menu"
                                } else {
                                    "Send Right-Clicks to Pane"
                                },
                                &t,
                            )
                            .on_click(cx.listener(|this, _, _window, cx| {
                                cx.emit(TerminalContextMenuEvent::SetRightClick {
                                    terminal_id: this.terminal_id.clone(),
                                    to_pane: !this.right_click_to_pane,
                                });
                            })),
                        )
                        .child(menu_separator(&t))
                        // Close
                        .child(
                            menu_item_with_color(
                                "ctx-close",
                                "icons/close.svg",
                                "Close",
                                t.error,
                                t.error,
                                &t,
                            )
                            .on_click(cx.listener(
                                |this, _, _window, cx| {
                                    cx.emit(TerminalContextMenuEvent::CloseTerminal {
                                        project_id: this.project_id.clone(),
                                        terminal_id: this.terminal_id.clone(),
                                    });
                                },
                            )),
                        ),
                ),
            ))
    }
}

impl gpui::Focusable for TerminalContextMenu {
    fn focus_handle(&self, _cx: &gpui::App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}
