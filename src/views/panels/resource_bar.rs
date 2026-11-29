//! notherdr's resource bar: CPU, memory and disk of the machine the
//! terminals run on, one centered line below the terminals, refreshed every
//! 2 seconds. With the session server the values come from the server;
//! without one the app samples its own machine (the same sampler).

use crate::theme::theme;
use crate::ui::tokens::ui_text_sm;
use gpui::*;
use notmux_terminal::pty_server::ServerClient;
use notmux_terminal::resources::{self, ResourceUsage};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

const REFRESH_INTERVAL: Duration = Duration::from_secs(2);
const HEIGHT: f32 = 24.0;
const PADDING_X: f32 = 12.0;

pub struct ResourceBar {
    /// `None` while unknown (server not reachable, no answer yet).
    usage: Option<ResourceUsage>,
    /// The bar's width in the last frame, to pick the full or compact text.
    width: Rc<Cell<Pixels>>,
}

impl ResourceBar {
    pub fn new(server: Option<Arc<ServerClient>>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this: WeakEntity<ResourceBar>, cx| {
            loop {
                let source = server.clone();
                let usage = cx
                    .background_executor()
                    .spawn(async move { sample(source.as_deref()) })
                    .await;
                let result = this.update(cx, |bar, cx| {
                    if bar.usage != usage {
                        bar.usage = usage;
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break; // The view was dropped.
                }
                smol::Timer::after(REFRESH_INTERVAL).await;
            }
        })
        .detach();
        Self {
            usage: None,
            width: Rc::new(Cell::new(px(0.0))),
        }
    }
}

/// Blocking: a request to the server (or the cached local sample).
fn sample(server: Option<&ServerClient>) -> Option<ResourceUsage> {
    match server {
        Some(server) if server.is_connected() => server.resources().ok(),
        Some(_) => None,
        None => Some(resources::cached_usage()),
    }
}

impl Render for ResourceBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let size = ui_text_sm(cx);
        let (full, compact) = self
            .usage
            .as_ref()
            .map(resources::format_usage)
            .unwrap_or_default();
        let text = if full.is_empty() {
            resources::UNAVAILABLE.to_string()
        } else {
            let run = TextRun {
                len: full.len(),
                font: window.text_style().font(),
                color: gpui::black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let needed = window.text_system().layout_line(&full, size, &[run], None).width
                + px(2.0 * PADDING_X);
            if needed <= self.width.get() { full } else { compact }
        };
        let width = self.width.clone();
        let id = cx.entity_id();
        div()
            .id("resource-bar")
            .relative()
            .h(px(HEIGHT))
            .w_full()
            .flex_shrink_0()
            .px(px(PADDING_X))
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .whitespace_nowrap()
            // On the terminals' background, as in the TUI (herdr's bar on
            // the terminal's own background).
            .bg(rgb(t.term_background))
            .border_t_1()
            .border_color(rgb(t.border))
            .text_size(size)
            .text_color(rgb(t.text_muted))
            // Remembers the width; a change redraws with the fitting text.
            .child(
                canvas(
                    move |bounds, _window, cx| {
                        if width.get() != bounds.size.width {
                            width.set(bounds.size.width);
                            cx.notify(id);
                        }
                    },
                    |_bounds, _prepaint, _window, _cx| {},
                )
                .absolute()
                .size_full(),
            )
            .child(text)
    }
}
