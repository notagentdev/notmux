//! Drawing, in herdr's arrangement: a sidebar (Spaces above, Agents
//! below), a tab bar over the panes, bordered panes when a tab is split
//! (focused frame in the accent colour, the pane's name in its top
//! border), and floating overlays (help, goto, dialogs, menus, popups,
//! toasts).

use crate::app::{App, GotoRow, Hit, MESSAGE_TTL, Mode};
use crate::layout::{PaneRef, Placement};
use crate::render;
use crate::theme::AgentStatus;
use crate::tokens::{self, Value};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout as Split, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};

/// Share of the sidebar height for the Spaces panel.
const SPACES_SHARE: f32 = 0.5;

fn truncate(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(width.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn status_span(app: &App, status: Option<AgentStatus>) -> Option<Span<'static>> {
    status.map(|s| {
        Span::styled(
            s.icon(app.config.ui.symbol_indicators),
            Style::new().fg(s.color(&app.palette)),
        )
    })
}

/// A title without one leading activity or spinner glyph.
fn strip_activity(title: &str) -> String {
    let mut chars = title.chars();
    match chars.next() {
        Some(c) if !c.is_alphanumeric() && !c.is_ascii_punctuation() && !c.is_whitespace() => {
            chars.as_str().trim_start().to_string()
        }
        _ => title.to_string(),
    }
}

pub fn draw(app: &mut App, frame: &mut Frame) {
    let area = frame.area();
    app.screen = area;
    app.view.hits.clear();
    let width = app.config.ui.sidebar_width;
    let (side, main) = if app.sidebar && area.width > width + 20 {
        let [side, main] =
            Split::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(area);
        (Some(side), main)
    } else {
        (None, area)
    };
    let single = app.layout.workspace().is_none_or(|w| w.tabs.len() <= 1);
    let tab_bar_shown = !(app.config.ui.hide_tab_bar_when_single_tab && single) && main.height > 2;
    let (tab_bar, panes_area) = if !tab_bar_shown {
        (None, main)
    } else if app.config.ui.tab_bar_bottom {
        let [panes, bar] = Split::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(main);
        (Some(bar), panes)
    } else {
        let [bar, panes] = Split::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(main);
        (Some(bar), panes)
    };
    app.view.panes_area = panes_area;
    if let Some(side) = side {
        draw_sidebar(app, frame, side);
    }
    if let Some(tab_bar) = tab_bar {
        draw_tab_bar(app, frame, tab_bar);
    }
    let cursor = draw_panes(app, frame, panes_area);
    let mut cursor = cursor.filter(|_| matches!(app.mode, Mode::Terminal) && app.popup.is_none());
    if let Some(c) = draw_overlays(app, frame, panes_area) {
        cursor = Some(c);
    }
    if let Some(c) = draw_popup(app, frame) {
        cursor = Some(c);
    }
    draw_toast(app, frame, panes_area);
    draw_notice(app, frame, panes_area);
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// The notification toast (`ui.toast.delivery = "herdr"`), in the
/// configured corner.
fn draw_notice(app: &App, frame: &mut Frame, area: Rect) {
    let p = app.palette;
    let Some((text, at)) = &app.notice else {
        return;
    };
    if at.elapsed() >= MESSAGE_TTL * 2 {
        return;
    }
    let width = (text.chars().count() as u16 + 6).min(area.width);
    if width < 8 || area.height < 3 {
        return;
    }
    let x = match app.config.ui.toast.position {
        crate::config::Corner::TopLeft | crate::config::Corner::BottomLeft => area.x,
        _ => area.right() - width,
    };
    let y = match app.config.ui.toast.position {
        crate::config::Corner::TopLeft | crate::config::Corner::TopRight => area.y,
        _ => area.bottom() - 3,
    };
    let rect = Rect::new(x, y, width, 3);
    frame.render_widget(Clear, rect);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(p.teal))
        .style(Style::new().bg(p.panel_bg));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("● ", Style::new().fg(p.teal)),
            Span::styled(
                truncate(text, usize::from(inner.width.saturating_sub(2))),
                Style::new().fg(p.text).add_modifier(Modifier::BOLD),
            ),
        ])),
        inner,
    );
}

fn draw_sidebar(app: &mut App, frame: &mut Frame, area: Rect) {
    let p = app.palette;
    let block = Block::new()
        .borders(Borders::RIGHT)
        .border_style(Style::new().fg(p.surface1))
        .style(Style::new().bg(p.sidebar_bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 4 {
        return;
    }
    // Last row: the help hint.
    let hint_area = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
    let body = Rect::new(inner.x, inner.y, inner.width, inner.height - 1);
    let spaces_height = ((f32::from(body.height) * SPACES_SHARE).round() as u16)
        .clamp(3.min(body.height), body.height.saturating_sub(3).max(1));
    let spaces = Rect::new(body.x, body.y, body.width, spaces_height);
    let divider = Rect::new(body.x, body.y + spaces_height, body.width, 1);
    let agents = Rect::new(
        body.x,
        divider.bottom(),
        body.width,
        body.bottom().saturating_sub(divider.bottom()),
    );
    let width = usize::from(body.width);

    // Spaces.
    let navigate_cursor = match app.mode {
        Mode::Navigate { cursor } => Some(cursor),
        _ => None,
    };
    let separator = Style::new().fg(p.overlay0);
    let space_rows = app.config.ui.sidebar_spaces.clone();
    let mut y = spaces.y;
    for w in 0..app.layout.workspaces.len() {
        if y + 1 > spaces.bottom() {
            break;
        }
        let name = app.layout.workspaces[w].name.clone();
        let active = w == app.layout.active;
        let bg = if navigate_cursor == Some(w) {
            p.selection_bg
        } else if active {
            p.active_row_bg
        } else {
            p.sidebar_bg
        };
        let status = app.workspace_status(w);
        let git = app.workspace_dir(w).and_then(|d| app.git.get(&d));
        let metadata = app.workspace_metadata.get(&name).cloned().unwrap_or_default();
        let resolve = |token: &str| -> Option<Value> {
            match token {
                "state_icon" => status.map(|s| {
                    Value::Icon(s.icon(app.config.ui.symbol_indicators).into(), Style::new().fg(s.color(&p)))
                }),
                "state_text" => status.map(|s| Value::Text(s.text().into(), Style::new().fg(s.color(&p)))),
                "workspace" => Some(Value::Text(
                    name.clone(),
                    if active {
                        Style::new().fg(p.text).add_modifier(Modifier::BOLD)
                    } else {
                        Style::new().fg(p.subtext0)
                    },
                )),
                "branch" => git.as_ref().map(|g| Value::Text(g.branch.clone(), Style::new().fg(p.mauve))),
                "git_status" => git.as_ref().map(|g| Value::Git {
                    ahead: g.ahead,
                    behind: g.behind,
                    ahead_color: p.green,
                    behind_color: p.red,
                }),
                other => other
                    .strip_prefix('$')
                    .and_then(|k| metadata.get(k))
                    .map(|v| Value::Text(v.clone(), Style::new().fg(p.overlay1))),
            }
        };
        let rows = sidebar_lines(&space_rows.rows, &resolve, separator, width);
        if rows.is_empty() {
            continue;
        }
        let height = (rows.len() as u16).min(spaces.bottom() - y);
        let rect = Rect::new(spaces.x, y, spaces.width, height);
        frame.render_widget(Paragraph::new(rows).style(Style::new().bg(bg)), rect);
        app.view.hits.push((rect, Hit::Workspace(w)));
        y += height + space_rows.row_gap;
    }

    // Divider.
    frame.render_widget(
        Paragraph::new("─".repeat(width)).style(Style::new().fg(p.surface1)),
        divider,
    );

    // Agents.
    let focus = app.focused();
    let many = app.machines.len() > 1;
    let mut y = agents.y;
    let entries = app.agent_entries();
    if entries.is_empty() && agents.height > 0 {
        frame.render_widget(
            Paragraph::new(" no agents").style(Style::new().fg(p.overlay0)),
            Rect::new(agents.x, agents.y, agents.width, 1),
        );
    }
    let agent_rows = app.config.ui.sidebar_agents.clone();
    for entry in entries {
        if y >= agents.bottom() {
            break;
        }
        let status = entry.status;
        let (workspace, tab) = match entry.place {
            Some((w, t)) => (app.layout.workspaces[w].name.clone(), app.tab_label(w, t)),
            None => ("not open".to_string(), String::new()),
        };
        let title = app.panes.get(&entry.pane).and_then(|pane| pane.term.title());
        let pane_name = app.layout.pane_name(&entry.pane).map(str::to_string);
        let resolve = |token: &str| -> Option<Value> {
            let text = |s: String, style: Style| (!s.is_empty()).then_some(Value::Text(s, style));
            match token {
                "state_icon" => status.map(|s| {
                    Value::Icon(s.icon(app.config.ui.symbol_indicators).into(), Style::new().fg(s.color(&p)))
                }),
                "state_text" => status.map(|s| Value::Text(s.text().into(), Style::new().fg(s.color(&p)))),
                "machine" => many.then(|| Value::Text(entry.pane.host.clone(), Style::new().fg(p.overlay1))),
                "workspace" => text(workspace.clone(), Style::new().fg(p.subtext0)),
                "tab" => text(tab.clone(), Style::new().fg(p.subtext0)),
                "pane" => pane_name.clone().and_then(|n| text(n, Style::new().fg(p.subtext0))),
                "agent" => text(
                    crate::app::label(&entry.info),
                    Style::new().fg(p.text).add_modifier(Modifier::BOLD),
                ),
                "terminal_title" => title.clone().and_then(|t| text(t, Style::new().fg(p.overlay1))),
                "terminal_title_stripped" => title
                    .as_deref()
                    .map(strip_activity)
                    .and_then(|t| text(t, Style::new().fg(p.overlay1))),
                other => other
                    .strip_prefix('$')
                    .and_then(|k| entry.info.metadata.get(k))
                    .and_then(|v| text(v.clone(), Style::new().fg(p.overlay1))),
            }
        };
        let rows = entry
            .info
            .agent_kind
            .as_ref()
            .and_then(|k| agent_rows.rows_by_agent.get(k))
            .unwrap_or(&agent_rows.rows);
        let lines = sidebar_lines(rows, &resolve, separator, width);
        if lines.is_empty() {
            continue;
        }
        let bg = if focus.as_ref() == Some(&entry.pane) {
            p.active_row_bg
        } else {
            p.sidebar_bg
        };
        let height = (lines.len() as u16).min(agents.bottom() - y);
        let rect = Rect::new(agents.x, y, agents.width, height);
        frame.render_widget(Paragraph::new(lines).style(Style::new().bg(bg)), rect);
        app.view.hits.push((rect, Hit::Agent(entry.pane.clone())));
        y += height + agent_rows.row_gap;
    }

    let help = app.keymap.keys_for(crate::keymap::Action::Help).into_iter().next().unwrap_or_default();
    let hint = help.replace("prefix+", &format!("{} ", app.keymap.prefix_label()));
    frame.render_widget(
        Paragraph::new(format!(" {hint} help")).style(Style::new().fg(p.overlay0)),
        hint_area,
    );
}

/// The lines of one sidebar entry: each configured row that has a value,
/// the first after one space, the rest indented under its text.
fn sidebar_lines(
    rows: &[Vec<crate::config::TokenSpec>],
    resolve: &dyn Fn(&str) -> Option<Value>,
    separator: Style,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for row in rows {
        let Some(spans) = tokens::row(row, resolve, separator) else {
            continue;
        };
        let indent = if lines.is_empty() { " " } else { "   " };
        let mut all = vec![Span::raw(indent)];
        all.extend(spans);
        lines.push(tokens::fit(all, width));
    }
    lines
}

fn mode_badge(app: &App) -> Option<(String, ratatui::style::Color)> {
    let p = &app.palette;
    Some(match &app.mode {
        Mode::Prefix => (" PREFIX ".into(), p.yellow),
        Mode::Navigate { .. } => (" NAVIGATE ".into(), p.accent),
        Mode::Resize => (" RESIZE ".into(), p.peach),
        Mode::Copy(state) => {
            let text = if state.selecting() { " COPY · SELECT " } else { " COPY " };
            (text.into(), p.teal)
        }
        _ => return None,
    })
}

fn draw_tab_bar(app: &mut App, frame: &mut Frame, area: Rect) {
    let p = app.palette;
    frame.render_widget(Block::new().style(Style::new().bg(p.panel_bg)), area);
    let w = app.layout.active;
    let mut x = area.x;
    let tabs = app.layout.workspace().map(|ws| (ws.tabs.len(), ws.active)).unwrap_or((0, 0));
    for t in 0..tabs.0 {
        let active = t == tabs.1;
        let zoom = app
            .layout
            .workspace()
            .and_then(|ws| ws.tabs.get(t))
            .is_some_and(|tab| tab.zoom);
        let label = truncate(&app.tab_label(w, t), 24);
        let mut spans = vec![Span::raw(format!(" {} {label}", t + 1))];
        if zoom {
            spans.push(Span::raw(" ⤢"));
        }
        if let Some(icon) = status_span(app, app.tab_status(w, t)) {
            spans.push(Span::raw(" "));
            spans.push(icon);
        }
        spans.push(Span::raw(" "));
        let style = if active {
            Style::new().fg(p.text).bg(p.surface0).add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(p.overlay1).bg(p.panel_bg)
        };
        let width: u16 = spans.iter().map(|s| s.content.chars().count() as u16).sum();
        let width = width.min(area.right().saturating_sub(x));
        if width == 0 {
            break;
        }
        let rect = Rect::new(x, area.y, width, 1);
        frame.render_widget(Paragraph::new(Line::from(spans)).style(style), rect);
        app.view.hits.push((rect, Hit::Tab(t)));
        x += width;
    }
    if x + 3 <= area.right() {
        let rect = Rect::new(x, area.y, 3, 1);
        frame.render_widget(
            Paragraph::new(" + ").style(Style::new().fg(p.overlay0).bg(p.panel_bg)),
            rect,
        );
        app.view.hits.push((rect, Hit::NewTab));
    }
    // Right side: mode, disconnected machines, workspace.
    let mut right: Vec<Span<'static>> = Vec::new();
    for (i, machine) in app.machines.iter().enumerate() {
        if app.down.get(i).copied().unwrap_or(false) {
            right.push(Span::styled(
                format!(" {} disconnected ", machine.name),
                Style::new().fg(p.panel_bg).bg(p.red),
            ));
        }
    }
    if let Some(session) = &app.session {
        right.push(Span::styled(format!(" session {session} "), Style::new().fg(p.mauve).bg(p.panel_bg)));
    }
    if let Some(ws) = app.layout.workspace() {
        right.push(Span::styled(format!(" {} ", ws.name), Style::new().fg(p.subtext0).bg(p.panel_bg)));
    }
    if let Some((text, color)) = mode_badge(app) {
        right.push(Span::styled(text, Style::new().fg(p.panel_bg).bg(color).add_modifier(Modifier::BOLD)));
    }
    let width: u16 = right.iter().map(|s| s.content.chars().count() as u16).sum();
    if width > 0 && area.width > width && area.right() - width >= x {
        frame.render_widget(
            Paragraph::new(Line::from(right)),
            Rect::new(area.right() - width, area.y, width, 1),
        );
    }
}

/// Draw the active tab's panes; returns the focused terminal's cursor.
fn draw_panes(app: &mut App, frame: &mut Frame, area: Rect) -> Option<Position> {
    let p = app.palette;
    let mut placement = Placement::default();
    let mut bordered = false;
    if let Some(tab) = app.layout.active_tab() {
        let multi = tab.root.panes().len() > 1;
        bordered = match app.config.ui.pane_borders {
            crate::config::PaneBorders::Auto => multi,
            crate::config::PaneBorders::Always => true,
            crate::config::PaneBorders::Never => false,
        };
        if tab.zoom {
            placement.panes.push((tab.focus.clone(), area));
        } else {
            tab.root.place(area, if bordered { 0 } else { 1 }, &mut placement);
        }
    }
    app.view.bordered = bordered;
    app.view.splits = placement.splits.clone();
    let focus = app.focused();
    let mut panes: Vec<(PaneRef, Rect, Rect)> = Vec::new();
    for (pane_ref, outer) in &placement.panes {
        let focused = focus.as_ref() == Some(pane_ref);
        let mut content = if bordered && outer.width > 2 && outer.height > 2 {
            let color = if focused { p.accent } else { p.overlay0 };
            let label = app.border_label(pane_ref);
            let host = if app.machines.len() > 1 {
                format!(" @{}", pane_ref.host)
            } else {
                String::new()
            };
            let max = usize::from(outer.width.saturating_sub(4));
            let title = format!(" {} ", truncate(&format!("{label}{host}"), max.saturating_sub(2)));
            let mut title_style = Style::new().fg(color);
            if focused {
                title_style = title_style.add_modifier(Modifier::BOLD);
            }
            let block = Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Plain)
                .border_style(Style::new().fg(color))
                .title(Span::styled(title, title_style));
            let inner = block.inner(*outer);
            frame.render_widget(block, *outer);
            inner
        } else {
            *outer
        };
        // herdr's pane scrollbars: a one-column gutter outside the
        // alternate screen.
        let alt = app.panes.get(pane_ref).is_some_and(|pane| pane.term.is_alt_screen());
        if app.config.ui.pane_scrollbars && !alt && content.width > 4 {
            let gutter = Rect::new(content.right() - 1, content.y, 1, content.height);
            content.width -= 1;
            if let Some(pane) = app.panes.get(pane_ref) {
                draw_scrollbar(&pane.term, gutter, frame, &app.palette);
            }
        }
        panes.push((pane_ref.clone(), *outer, content));
    }
    for (pane_ref, _, content) in &panes {
        app.sync_size(pane_ref, *content);
    }
    let mut cursor = None;
    for (pane_ref, _, content) in &panes {
        let Some(pane) = app.panes.get(pane_ref) else {
            frame.render_widget(
                Paragraph::new(" starting…").style(Style::new().fg(p.overlay0)),
                *content,
            );
            continue;
        };
        let c = render::draw_terminal(&pane.term, *content, frame.buffer_mut(), p.surface1);
        if pane.lost {
            frame.render_widget(
                Paragraph::new(" connection lost; the terminal keeps running on its machine ")
                    .style(Style::new().fg(p.panel_bg).bg(p.red)),
                Rect::new(content.x, content.y, content.width, 1),
            );
        }
        let scrolled = pane.term.display_offset();
        if scrolled > 0 && content.width > 12 && !matches!(app.mode, Mode::Copy(_)) {
            let text = format!(" ↑{scrolled} ");
            let w = text.chars().count() as u16;
            frame.render_widget(
                Paragraph::new(text).style(Style::new().fg(p.panel_bg).bg(p.overlay1)),
                Rect::new(content.right() - w, content.y, w, 1),
            );
        }
        if focus.as_ref() == Some(pane_ref) {
            cursor = c;
            // herdr's reveal_hidden_cursor_for_cjk_ime: agents that hide the
            // cursor still get a hardware cursor where they type, so IME
            // candidate windows follow the pane.
            let experimental = &app.config.experimental;
            if cursor.is_none()
                && experimental.reveal_hidden_cursor_for_cjk_ime
                && app
                    .info(pane_ref)
                    .and_then(|i| i.agent_kind.as_deref())
                    .is_some_and(|k| experimental.cjk_ime_agents.iter().any(|a| a == k))
            {
                cursor = render::cursor_cell(&pane.term, *content);
            }
            if let Mode::Copy(state) = &app.mode
                && state.pane == *pane_ref
            {
                if let Some((col, row)) = state.visual_cursor(&pane.term)
                    && col < content.width
                    && row < content.height
                    && let Some(cell) = frame.buffer_mut().cell_mut((content.x + col, content.y + row))
                {
                    cell.set_style(Style::new().fg(p.panel_bg).bg(p.teal));
                }
                if let Some((field, forward)) = &state.search {
                    let prompt = if *forward { "/" } else { "?" };
                    let width = usize::from(content.width.saturating_sub(2));
                    let (text, col) = field.view(width);
                    let rect = Rect::new(content.x, content.bottom().saturating_sub(1), content.width, 1);
                    frame.render_widget(
                        Paragraph::new(format!("{prompt}{text}")).style(Style::new().fg(p.text).bg(p.panel_bg)),
                        rect,
                    );
                    cursor = Some(Position::new(rect.x + 1 + col as u16, rect.y));
                }
            }
        }
    }
    app.view.panes = panes;
    cursor
}

/// A scrollbar for a terminal's history: nothing without history, else a
/// track with a thumb for the visible part.
fn draw_scrollbar(term: &notmux_terminal::terminal::Terminal, gutter: Rect, frame: &mut Frame, p: &crate::theme::Palette) {
    let (total, visible, offset) = term.scroll_info();
    if total <= visible || gutter.height == 0 {
        return;
    }
    let height = usize::from(gutter.height);
    let thumb = (height * visible / total).clamp(1, height);
    let offset = usize::try_from(offset).unwrap_or(0);
    // Offset 0 is the bottom.
    let from_top = total - visible - offset.min(total - visible);
    let start = (from_top * (height - thumb)) / (total - visible).max(1);
    for row in 0..height {
        let on = row >= start && row < start + thumb;
        if let Some(cell) = frame.buffer_mut().cell_mut((gutter.x, gutter.y + row as u16)) {
            cell.set_symbol(if on { "┃" } else { "│" });
            cell.set_style(Style::new().fg(if on { p.overlay1 } else { p.surface0 }));
        }
    }
}

/// A centred floating box; returns its inner area.
fn panel(app: &App, frame: &mut Frame, area: Rect, width: u16, height: u16, title: &str) -> Rect {
    let p = app.palette;
    let w = width.min(area.width);
    let h = height.min(area.height);
    let rect = Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h);
    frame.render_widget(Clear, rect);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(p.accent))
        .title(Span::styled(format!(" {title} "), Style::new().fg(p.accent).add_modifier(Modifier::BOLD)))
        .style(Style::new().bg(p.panel_bg).fg(p.text));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

fn draw_overlays(app: &mut App, frame: &mut Frame, area: Rect) -> Option<Position> {
    let p = app.palette;
    let mode = std::mem::replace(&mut app.mode, Mode::Terminal);
    let mut cursor = None;
    match &mode {
        Mode::Help { filter, typing, scroll } => {
            let inner = panel(app, frame, area, 64, area.height.saturating_sub(2), "keys");
            let query = filter.text().to_lowercase();
            let rows: Vec<(String, String)> = app
                .keymap
                .help_rows()
                .into_iter()
                .chain(app.config.commands.iter().map(|c| {
                    (c.key.clone(), c.description.clone().unwrap_or_else(|| "custom command".into()))
                }))
                .filter(|(k, d)| {
                    query.is_empty() || k.to_lowercase().contains(&query) || d.to_lowercase().contains(&query)
                })
                .collect();
            let filter_line = if *typing || !filter.is_empty() {
                let (text, col) = filter.view(usize::from(inner.width.saturating_sub(3)));
                if *typing {
                    cursor = Some(Position::new(inner.x + 1 + col as u16, inner.y));
                }
                Line::from(vec![Span::styled("/", Style::new().fg(p.accent)), Span::raw(text)])
            } else {
                Line::styled("/ filter · j/k scroll · esc close", Style::new().fg(p.overlay0))
            };
            let mut lines = vec![filter_line, Line::raw("")];
            let visible = usize::from(inner.height.saturating_sub(2));
            let start = (*scroll).min(rows.len().saturating_sub(visible));
            for (keys, description) in rows.iter().skip(start).take(visible) {
                lines.push(Line::from(vec![
                    Span::styled(format!("{:<26}", truncate(&keys, 25)), Style::new().fg(p.accent)),
                    Span::styled(description.clone(), Style::new().fg(p.text)),
                ]));
            }
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Mode::Goto(goto) => {
            let inner = panel(app, frame, area, 72, area.height.saturating_sub(2), "go to");
            let header = if goto.searching || !goto.query.is_empty() {
                let (text, col) = goto.query.view(usize::from(inner.width.saturating_sub(3)));
                if goto.searching {
                    cursor = Some(Position::new(inner.x + 1 + col as u16, inner.y));
                }
                Line::from(vec![Span::styled("/", Style::new().fg(p.accent)), Span::raw(text)])
            } else {
                let filter = goto.filter.map(AgentStatus::text).unwrap_or("all");
                Line::styled(
                    format!("/ search · b w i d a filter ({filter}) · enter go · esc close"),
                    Style::new().fg(p.overlay0),
                )
            };
            frame.render_widget(Paragraph::new(header), Rect::new(inner.x, inner.y, inner.width, 1));
            let list = Rect::new(inner.x, inner.y + 2, inner.width, inner.height.saturating_sub(4));
            let rows = app.goto_rows(goto);
            // Scroll so the cursor row shows.
            let mut selectable = 0usize;
            let cursor_row = rows
                .iter()
                .position(|r| {
                    if let GotoRow::Entry(_) = r {
                        selectable += 1;
                        selectable - 1 == goto.cursor
                    } else {
                        false
                    }
                })
                .unwrap_or(0);
            let height = usize::from(list.height);
            let start = cursor_row.saturating_sub(height.saturating_sub(1));
            let mut index = 0usize;
            let mut selected_entry = None;
            for (row_no, row) in rows.iter().enumerate() {
                let is_entry = matches!(row, GotoRow::Entry(_));
                let this_index = index;
                if is_entry {
                    index += 1;
                }
                if row_no < start || row_no >= start + height {
                    continue;
                }
                let y = list.y + (row_no - start) as u16;
                let rect = Rect::new(list.x, y, list.width, 1);
                match row {
                    GotoRow::Header(name) => {
                        frame.render_widget(
                            Paragraph::new(name.clone()).style(Style::new().fg(p.mauve).add_modifier(Modifier::BOLD)),
                            rect,
                        );
                    }
                    GotoRow::Entry(entry) => {
                        let selected = this_index == goto.cursor;
                        if selected {
                            selected_entry = Some(entry.clone());
                        }
                        let mut spans = vec![Span::raw("  ")];
                        match status_span(app, entry.status) {
                            Some(icon) => spans.push(icon),
                            None => spans.push(Span::styled("›", Style::new().fg(p.overlay0))),
                        }
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(
                            app.pane_label(&entry.pane),
                            Style::new().fg(p.text).add_modifier(Modifier::BOLD),
                        ));
                        if let Some((w, t)) = entry.place {
                            spans.push(Span::styled(format!("  {}", app.tab_label(w, t)), Style::new().fg(p.subtext0)));
                        }
                        if let Some(status) = entry.status {
                            spans.push(Span::styled(format!("  {}", status.text()), Style::new().fg(status.color(&p))));
                        }
                        if app.machines.len() > 1 {
                            spans.push(Span::styled(format!("  @{}", entry.pane.host), Style::new().fg(p.overlay0)));
                        }
                        let bg = if selected { p.selection_bg } else { p.panel_bg };
                        frame.render_widget(Paragraph::new(Line::from(spans)).style(Style::new().bg(bg)), rect);
                        app.view.hits.push((rect, Hit::GotoRow(this_index)));
                    }
                }
            }
            if rows.is_empty() {
                frame.render_widget(
                    Paragraph::new("  nothing matches").style(Style::new().fg(p.overlay0)),
                    Rect::new(list.x, list.y, list.width, 1),
                );
            }
            if let Some(entry) = selected_entry {
                let location = match entry.place {
                    Some((w, t)) => format!("{} · {}", app.layout.workspaces[w].name, app.tab_label(w, t)),
                    None => "not open: opens in a new tab".into(),
                };
                let path = entry.info.cwd.clone().unwrap_or_default();
                frame.render_widget(
                    Paragraph::new(truncate(&format!("{location} · {path}"), usize::from(inner.width)))
                        .style(Style::new().fg(p.overlay1)),
                    Rect::new(inner.x, inner.bottom().saturating_sub(1), inner.width, 1),
                );
            }
        }
        Mode::Prompt { purpose, field } => {
            let title = match purpose {
                crate::app::Prompt::RenameWorkspace(_) => "rename workspace",
                crate::app::Prompt::RenameTab(..) => "rename tab",
                crate::app::Prompt::RenamePane(_) => "rename pane",
                crate::app::Prompt::NewWorktree => "new worktree: branch",
            };
            let inner = panel(app, frame, area, 48, 4, title);
            let (text, col) = field.view(usize::from(inner.width.saturating_sub(1)));
            frame.render_widget(
                Paragraph::new(vec![
                    Line::raw(text),
                    Line::styled("enter apply · esc cancel", Style::new().fg(p.overlay0)),
                ]),
                inner,
            );
            cursor = Some(Position::new(inner.x + col as u16, inner.y));
        }
        Mode::Confirm(_) => {
            let text = app.message.as_ref().map(|(m, _)| m.clone()).unwrap_or_default();
            let width = (text.chars().count() as u16 + 4).clamp(30, area.width);
            let inner = panel(app, frame, area, width, 4, "confirm");
            frame.render_widget(
                Paragraph::new(vec![
                    Line::styled(text, Style::new().fg(p.text)),
                    Line::styled("y / enter: yes · any other key: no", Style::new().fg(p.overlay0)),
                ]),
                inner,
            );
        }
        Mode::Menu(menu) => {
            let width = menu
                .items
                .iter()
                .map(|(t, _)| t.chars().count())
                .chain(std::iter::once(menu.title.chars().count() + 2))
                .max()
                .unwrap_or(10) as u16
                + 4;
            let height = menu.items.len() as u16 + 2;
            let screen = app.screen;
            let x = menu.at.x.min(screen.right().saturating_sub(width));
            let y = menu.at.y.min(screen.bottom().saturating_sub(height));
            let rect = Rect::new(x, y, width.min(screen.width), height.min(screen.height));
            frame.render_widget(Clear, rect);
            let block = Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(p.accent))
                .title(Span::styled(format!(" {} ", truncate(&menu.title, 30)), Style::new().fg(p.overlay1)))
                .style(Style::new().bg(p.panel_bg));
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            for (i, (text, _)) in menu.items.iter().enumerate() {
                let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
                if row.y >= inner.bottom() {
                    break;
                }
                let style = if i == menu.cursor {
                    Style::new().fg(p.text).bg(p.selection_bg)
                } else {
                    Style::new().fg(p.text)
                };
                frame.render_widget(Paragraph::new(format!(" {text}")).style(style), row);
                app.view.hits.push((row, Hit::MenuItem(i)));
            }
        }
        _ => {}
    }
    app.mode = mode;
    cursor
}

fn draw_popup(app: &mut App, frame: &mut Frame) -> Option<Position> {
    let popup = app.popup.clone()?;
    let p = app.palette;
    let rect = crate::popup::rect(app.screen, popup.width.as_deref(), popup.height.as_deref());
    frame.render_widget(Clear, rect);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(p.accent));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    app.sync_size(&popup.pane, inner);
    let pane = app.panes.get(&popup.pane)?;
    render::draw_terminal(&pane.term, inner, frame.buffer_mut(), p.surface1)
}

fn draw_toast(app: &App, frame: &mut Frame, area: Rect) {
    let p = app.palette;
    if matches!(app.mode, Mode::Confirm(_)) {
        return;
    }
    let Some((message, at)) = &app.message else {
        return;
    };
    if at.elapsed() >= MESSAGE_TTL {
        return;
    }
    let width = (message.chars().count() as u16 + 6).min(area.width);
    if width < 8 || area.height < 3 {
        return;
    }
    let rect = Rect::new(area.right() - width, area.y, width, 3);
    frame.render_widget(Clear, rect);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(p.accent))
        .style(Style::new().bg(p.panel_bg));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("● ", Style::new().fg(p.accent)),
            Span::styled(
                truncate(message, usize::from(inner.width.saturating_sub(2))),
                Style::new().fg(p.text).add_modifier(Modifier::BOLD),
            ),
        ])),
        inner,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_marks_cut_text() {
        assert_eq!(truncate("workspace", 5), "work…");
        assert_eq!(truncate("ws", 5), "ws");
        assert_eq!(truncate("ws", 0), "");
    }
}
