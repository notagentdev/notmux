use gpui::*;
use notmux_ui::theme::sidebar_theme as theme;
use notmux_ui::tokens::{ui_text_md, ui_text_ms, ui_text_sm, ui_text_xl};
use std::collections::HashMap;

use crate::sidebar::{RemoteHostSnapshot, RemoteHostStatus, Sidebar};

impl Sidebar {
    /// Render the REMOTE section: per SSH host its connection state and,
    /// below it, the host's projects and its "Terminals" entry (rendered
    /// like the workspace's projects, handed in as `rows` by connection id).
    pub fn render_remote_section(
        &self,
        mut rows: HashMap<String, Vec<AnyElement>>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(ref get_hosts) = self.get_remote_connections else {
            return div().into_any_element();
        };
        let hosts = (get_hosts)(cx);

        let mut children: Vec<AnyElement> = Vec::new();
        children.push(self.render_remote_header(cx).into_any_element());
        for host in &hosts {
            let collapsed = self.collapsed_connections.get(&host.id).copied().unwrap_or(false);
            children.push(self.render_connection_header(host, collapsed, cx).into_any_element());
            if let Some(host_rows) = rows.remove(&host.id)
                && !collapsed
            {
                children.extend(host_rows);
            }
        }
        div().children(children).into_any_element()
    }

    fn render_remote_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let request_broker = self.request_broker.clone();
        div()
            .h(px(32.0))
            .pl(px(12.0))
            // Right padding matches the rows' pr(14) so the "+" lines up in the
            // same column as the per-row eye (visibility) buttons.
            .pr(px(14.0))
            .mt(px(8.0))
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        svg()
                            .path("icons/link.svg")
                            .size(px(14.0))
                            .text_color(rgb(t.text_secondary)),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text_secondary))
                            .child("REMOTE"),
                    ),
            )
            .child(
                div()
                    .id("remote-add-btn")
                    .cursor_pointer()
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded(px(4.0))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(ui_text_xl(cx))
                            .text_color(rgb(t.text_secondary))
                            .child("+"),
                    )
                    .on_click(move |_, _window, cx| {
                        request_broker.update(cx, |broker, cx| {
                            broker.push_overlay_request(
                                notmux_workspace::requests::OverlayRequest::RemoteConnect,
                                cx,
                            );
                        });
                        cx.stop_propagation();
                    }),
            )
    }

    fn render_connection_header(
        &self,
        host: &RemoteHostSnapshot,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let status_color = match host.status {
            RemoteHostStatus::Connected => t.term_green,
            RemoteHostStatus::Connecting | RemoteHostStatus::Reconnecting => t.term_yellow,
            RemoteHostStatus::Error(_) => t.term_red,
        };
        let status_text = match &host.status {
            RemoteHostStatus::Connecting => "Connecting...".to_string(),
            RemoteHostStatus::Reconnecting => "Reconnecting...".to_string(),
            RemoteHostStatus::Connected => "Connected".to_string(),
            RemoteHostStatus::Error(message) => format!("Error: {message}"),
        };

        let id_for_ctx = host.id.clone();
        let name_for_ctx = host.host.clone();
        let id_for_toggle = host.id.clone();

        div()
            .id(ElementId::Name(format!("remote-conn-{}", host.id).into()))
            .h(px(32.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.collapsed_connections.insert(id_for_toggle.clone(), !collapsed);
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            notmux_workspace::requests::OverlayRequest::RemoteConnectionContextMenu {
                                connection_id: id_for_ctx.clone(),
                                connection_name: name_for_ctx.clone(),
                                position: event.position,
                            },
                            cx,
                        );
                    });
                    cx.stop_propagation();
                }),
            )
            .child(
                // Status dot
                div()
                    .w(px(8.0))
                    .h(px(8.0))
                    .rounded_full()
                    .bg(rgb(status_color))
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_md(cx))
                    .text_color(rgb(t.text_primary))
                    .child(host.host.clone()),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.text_muted))
                    .child(status_text),
            )
    }
}
