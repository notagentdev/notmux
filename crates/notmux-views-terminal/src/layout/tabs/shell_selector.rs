//! Shell selector for tab groups

use crate::ActionDispatch;
use crate::layout::layout_container::LayoutContainer;
use gpui::prelude::*;
use gpui::*;
use gpui_component::tooltip::Tooltip;
use notmux_files::theme::theme;
use notmux_terminal::shell_config::ShellType;
use notmux_ui::chip::shell_indicator_chip;
use notmux_workspace::state::LayoutNode;

impl<D: ActionDispatch + Send + Sync> LayoutContainer<D> {
    pub(super) fn get_active_terminal_id(
        &self,
        active_tab: usize,
        cx: &Context<Self>,
    ) -> Option<String> {
        let ws = self.workspace.read(cx);
        match self.get_layout(ws) {
            Some(LayoutNode::Tabs { children, .. }) => {
                if let Some(LayoutNode::Terminal { terminal_id, .. }) = children.get(active_tab) {
                    return terminal_id.clone();
                }
            }
            Some(LayoutNode::Terminal { terminal_id, .. }) => {
                return terminal_id.clone();
            }
            _ => {}
        }
        None
    }

    /// Shared pane id of the active tab: terminal id for terminals, slot id for
    /// editors/browsers. Used by pane actions (e.g. fullscreen) that address any
    /// pane kind, unlike `get_active_terminal_id` which is terminal-only.
    pub(super) fn get_active_pane_id(&self, active_tab: usize, cx: &Context<Self>) -> Option<String> {
        let ws = self.workspace.read(cx);
        let node = match self.get_layout(ws) {
            Some(LayoutNode::Tabs { children, .. }) => children.get(active_tab)?,
            Some(
                node @ (LayoutNode::Terminal { .. }
                | LayoutNode::Editor { .. }
                | LayoutNode::Browser { .. }
                | LayoutNode::Board { .. }),
            ) => node,
            _ => return None,
        };
        match node {
            LayoutNode::Terminal { terminal_id, .. } => terminal_id.clone(),
            LayoutNode::Editor { slot_id, .. } | LayoutNode::Browser { slot_id, .. } | LayoutNode::Board { slot_id } => {
                Some(slot_id.clone())
            }
            _ => None,
        }
    }

    fn get_active_shell_type(&self, active_tab: usize, cx: &Context<Self>) -> ShellType {
        let ws = self.workspace.read(cx);
        match self.get_layout(ws) {
            Some(LayoutNode::Tabs { children, .. }) => {
                if let Some(LayoutNode::Terminal { shell_type, .. }) = children.get(active_tab) {
                    return shell_type.clone();
                }
            }
            Some(LayoutNode::Terminal { shell_type, .. }) => {
                return shell_type.clone();
            }
            _ => {}
        }
        ShellType::Default
    }

    pub(super) fn render_shell_indicator(
        &self,
        active_tab: usize,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let shell_type = self.get_active_shell_type(active_tab, cx);
        let shell_name = shell_type.short_display_name().to_string();
        let id_suffix = format!("tabs-{:?}", self.layout_path);
        let terminal_id = self.get_active_terminal_id(active_tab, cx);
        let project_id = self.project_id.clone();
        let request_broker = self.request_broker.clone();

        shell_indicator_chip(format!("shell-indicator-{}", id_suffix), &shell_name, &t)
            .when_some(terminal_id, |el, tid| {
                el.on_mouse_down(MouseButton::Left, move |_, _window, cx| {
                    cx.stop_propagation();
                    request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            notmux_workspace::requests::OverlayRequest::ShellSelector {
                                project_id: project_id.clone(),
                                terminal_id: tid.clone(),
                                current_shell: shell_type.clone(),
                            },
                            cx,
                        );
                    });
                })
            })
            .tooltip(|_window, cx| Tooltip::new("Switch Shell").build(_window, cx))
    }
}
