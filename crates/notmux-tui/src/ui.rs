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
use ratatui::layout::{Alignment, Constraint, Layout as Split, Position, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph};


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

/// The state icon of a sidebar row.
fn row_icon(app: &App, status: AgentStatus) -> Value {
    let icon = status.indicator(&app.palette, app.config.ui.symbol_indicators);
    Value::Icon(icon.into(), Style::new().fg(status.color(&app.palette)))
}

fn status_span(app: &App, status: Option<AgentStatus>) -> Option<Span<'static>> {
    status.map(|s| {
        Span::styled(
            s.indicator(&app.palette, app.config.ui.symbol_indicators),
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
    app.view.sidebar_divider = Rect::default();
    app.view.section_divider = Rect::default();
    app.view.sidebar_body = Rect::default();
    app.view.menu_launcher = Rect::default();
    app.view.new_launcher = Rect::default();
    // No page background of our own: as in herdr, the terminal the TUI runs
    // in shows through (its theme, its padding).
    let width = app.sidebar_width();
    let (side, main) = if app.sidebar && area.width > width + 20 {
        let [side, main] =
            Split::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(area);
        (Some(side), main)
    } else {
        (None, area)
    };
    // notherdr's Git changes panel at the right of the panes (over them when
    // the screen is narrow).
    let git = app.git_panel.place(main);
    let main = match git {
        Some((_, rest, false)) => rest,
        _ => main,
    };
    // No tab bar above the panes (NotMux has none): every pane carries its
    // own tab strip. Below them notherdr's resource bar, one row, when the
    // screen has more than two; an empty row keeps the panes (their
    // splitters) off the bar's text when there is room for it.
    let (panes_area, resource_bar) = if main.height > 4 {
        let [panes, _gap, bar] = Split::vertical([
            Constraint::Fill(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(main);
        (panes, Some(bar))
    } else if main.height > 2 {
        let [panes, bar] =
            Split::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(main);
        (panes, Some(bar))
    } else {
        (main, None)
    };
    app.view.panes_area = panes_area;
    if let Some(side) = side {
        draw_sidebar(app, frame, side);
    }
    if let Some(bar) = resource_bar {
        draw_resource_bar(app, frame, bar);
    }
    let cursor = draw_panes(app, frame, panes_area);
    draw_drop_zone(app, frame);
    let git_focused = app.git_panel.open && app.git_panel.focus != crate::app::git_panel::Focus::Terminal;
    let mut cursor = cursor.filter(|_| matches!(app.mode, Mode::Terminal) && app.popup.is_none() && !git_focused);
    match git {
        Some((panel, _, overlay)) => {
            if let Some(c) = crate::app::git_panel::draw(app, frame.buffer_mut(), panel, overlay)
                .filter(|_| matches!(app.mode, Mode::Terminal) && app.popup.is_none())
            {
                cursor = Some(c);
            }
        }
        None => app.git_panel.hits = crate::app::git_panel::Hits::default(),
    }
    // notherdr: the mode bar on the resource bar's row, else on the panes'
    // last row.
    let mode_area = resource_bar.unwrap_or(Rect::new(
        panes_area.x,
        panes_area.bottom().saturating_sub(1),
        panes_area.width,
        u16::from(panes_area.height > 0),
    ));
    if let Some(c) = draw_mode_bar(app, frame, mode_area) {
        cursor = Some(c);
    }
    if let Some(c) = draw_overlays(app, frame, panes_area) {
        cursor = Some(c);
    }
    if let Some(c) = draw_popup(app, frame) {
        cursor = Some(c);
    }
    draw_toast(app, frame, panes_area);
    draw_notice(app, frame, panes_area);
    app.view.hidden_cursor = None;
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
        app.view.last_visible_cursor = Some(cursor);
    } else {
        app.view.hidden_cursor = Some(hidden_cursor_position(
            app.view.pane_cursor,
            app.view.last_visible_cursor,
            frame.area(),
        ));
    }
}

/// Where a hidden cursor rests (herdr's `resolve_host_cursor_state`): on the
/// focused pane's cursor cell, else where it was last shown, else in the
/// bottom-right corner. Never on the cell drawn last (the resource bar),
/// where terminals that draw it anyway (moving the window) would show it.
fn hidden_cursor_position(pane: Option<Position>, last_visible: Option<Position>, area: Rect) -> Position {
    let corner = Position::new(area.right().saturating_sub(1), area.bottom().saturating_sub(1));
    let clamp = |p: Position| Position::new(p.x.min(corner.x), p.y.min(corner.y));
    pane.or(last_visible).map(clamp).unwrap_or(corner)
}

/// CPU, memory and disk of the focused terminal's machine, centered, the
/// compact form when the full one does not fit (notherdr's resource bar).
fn draw_resource_bar(app: &App, frame: &mut Frame, area: Rect) {
    let p = app.palette;
    // No band of its own: on the terminal's background (the main color),
    // as the panes' tab strips, so the bar meets the window's bottom padding
    // instead of floating above it. Not `panel_bg`: the app theme makes that
    // a lighter surface.
    let style = Style::new().fg(p.overlay0).bg(ratatui::style::Color::Reset);
    frame.render_widget(Block::new().style(style), area);
    let (full, compact) = app
        .current_resources()
        .map(notmux_terminal::resources::format_usage)
        .unwrap_or_default();
    let text = if full.is_empty() {
        notmux_terminal::resources::UNAVAILABLE
    } else if full.chars().count() <= area.width as usize {
        &full
    } else {
        &compact
    };
    // The texts are ASCII: one column per character.
    let shown = truncate(text, area.width as usize);
    let width = (shown.chars().count() as u16).min(area.width);
    let at = Rect::new(area.x + (area.width - width) / 2, area.y, width, 1);
    frame.render_widget(Paragraph::new(shown).style(style), at);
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
    // The right border is the edge to drag (notherdr's sidebar divider).
    if area.width > 0 {
        app.view.sidebar_divider = Rect::new(area.right() - 1, area.y, 1, area.height);
    }
    if inner.height < 8 {
        return;
    }
    // Last row, only when there is something to say: a disconnected
    // machine, the session (the mode shows in the mode bar, as in notherdr).
    let mut notes: Vec<Span<'static>> = Vec::new();
    for (i, machine) in app.machines.iter().enumerate() {
        if app.down.get(i).copied().unwrap_or(false) {
            notes.push(Span::styled(
                format!(" {} disconnected ", machine.name),
                Style::new().fg(p.panel_bg).bg(p.red),
            ));
        }
    }
    if let Some(session) = &app.session {
        notes.push(Span::styled(format!(" session {session}"), Style::new().fg(p.mauve)));
    }
    let note_rows = u16::from(!notes.is_empty());
    let body = Rect::new(inner.x, inner.y, inner.width, inner.height - note_rows);
    let spaces_height = ((f32::from(body.height) * app.sidebar_split()).round() as u16)
        .clamp(4.min(body.height), body.height.saturating_sub(3).max(1));
    let spaces_area = Rect::new(body.x, body.y, body.width, spaces_height);
    let divider = Rect::new(body.x, body.y + spaces_height, body.width, 1);
    app.view.sidebar_body = body;
    app.view.section_divider = divider;
    let agents_area = Rect::new(
        body.x,
        divider.bottom(),
        body.width,
        body.bottom().saturating_sub(divider.bottom()),
    );
    let width = usize::from(body.width);
    let heading = Style::new().fg(p.overlay0).add_modifier(Modifier::BOLD);

    // notherdr's section heads (its `spaces` are our projects): `projects`
    // above the list, `new` and `menu` below it; `agents` above theirs.
    frame.render_widget(Paragraph::new(" projects").style(heading), Rect::new(spaces_area.x, spaces_area.y, spaces_area.width, 1));
    let footer = Rect::new(spaces_area.x, spaces_area.bottom() - 1, spaces_area.width, 1);
    let new_width = 5.min(footer.width);
    let new_button = Rect::new(footer.x, footer.y, new_width, 1);
    frame.render_widget(Paragraph::new(" new").style(Style::new().fg(p.overlay0)), new_button);
    app.view.new_launcher = new_button;
    let launcher_width = 6.min(footer.width);
    let launcher = Rect::new(footer.right() - launcher_width, footer.y, launcher_width, 1);
    let open = matches!(&app.mode, Mode::Menu(menu) if menu.title == crate::app::GLOBAL_MENU);
    let style = if open { Style::new().fg(p.accent) } else { Style::new().fg(p.overlay0) };
    frame.render_widget(Paragraph::new("menu ").alignment(Alignment::Right).style(style), launcher);
    app.view.menu_launcher = launcher;
    let spaces = Rect::new(spaces_area.x, spaces_area.y + 1, spaces_area.width, spaces_area.height.saturating_sub(2));
    frame.render_widget(Paragraph::new(" agents").style(heading), Rect::new(agents_area.x, agents_area.y, agents_area.width, 1));
    let agents = Rect::new(agents_area.x, agents_area.y + 1, agents_area.width, agents_area.height.saturating_sub(1));

    // Spaces.
    let navigate_cursor = match app.mode {
        Mode::Navigate { cursor } => Some(cursor),
        _ => None,
    };
    let separator = Style::new().fg(p.overlay0);
    let space_rows = app.config.ui.sidebar_spaces.clone();
    let items = app.space_items();
    let navigate_item = navigate_cursor.and_then(|c| items.get(c).cloned());
    let mut y = draw_projects(app, frame, spaces, navigate_item.as_ref());
    // Workspaces that are not app projects: the server's projects of their
    // own (every client lists them) and workspaces of other machines.
    let own = app.own_workspaces();
    if !own.is_empty() && app.projects.iter().any(|p| !p.rows.is_empty()) && y < spaces.bottom() {
        frame.render_widget(
            Paragraph::new(" workspaces").style(Style::new().fg(p.overlay0)),
            Rect::new(spaces.x, y, spaces.width, 1),
        );
        y += 1;
    }
    for w in own {
        if y + 1 > spaces.bottom() {
            break;
        }
        let name = app.layout.workspaces[w].name.clone();
        let active = w == app.layout.active;
        let bg = if navigate_item == Some(crate::app::SpaceItem::Workspace(w)) {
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
                "state_icon" => status.map(|s| row_icon(app, s)),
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
            Some((w, t)) => (app.layout.workspaces[w].name.clone(), app.agent_tab_label(w, t).unwrap_or_default()),
            None => ("not open".to_string(), String::new()),
        };
        let focused = focus.as_ref() == Some(&entry.pane);
        // notherdr's agent rows: the workspace in bold, the rest dim; on the
        // focused row mauve, as the projects' second line.
        let name_style = Style::new().fg(if focused { p.text } else { p.subtext0 }).add_modifier(Modifier::BOLD);
        let secondary = Style::new().fg(if focused { p.mauve } else { p.overlay0 });
        let badge = app.badge(&entry.pane);
        let label = badge
            .and_then(|s| badge_label(s, (width as u16).saturating_sub(5)))
            .map(str::trim);
        let text_width = width.saturating_sub(label.map_or(0, |l| l.len() + 1));
        let title = app.panes.get(&entry.pane).and_then(|pane| pane.term.title());
        let pane_name = app.layout.pane_name(&entry.pane).map(str::to_string);
        let resolve = |token: &str| -> Option<Value> {
            let text = |s: String, style: Style| (!s.is_empty()).then_some(Value::Text(s, style));
            match token {
                "state_icon" => status.map(|s| row_icon(app, s)),
                "state_text" => status.map(|s| Value::Text(s.text().into(), Style::new().fg(s.color(&p)))),
                "machine" => many.then(|| Value::Text(entry.pane.host.clone(), secondary)),
                "workspace" => text(workspace.clone(), name_style),
                "tab" => text(tab.clone(), secondary),
                "pane" => pane_name.clone().and_then(|n| text(n, secondary)),
                "agent" => text(app.agent_label(&entry.pane, &entry.info), secondary),
                "terminal_title" => title.clone().and_then(|t| text(t, secondary)),
                "terminal_title_stripped" => title
                    .as_deref()
                    .map(strip_activity)
                    .and_then(|t| text(t, secondary)),
                other => other
                    .strip_prefix('$')
                    .and_then(|k| entry.info.metadata.get(k))
                    .and_then(|v| text(v.clone(), secondary)),
            }
        };
        let rows = entry
            .info
            .agent_kind
            .as_ref()
            .and_then(|k| agent_rows.rows_by_agent.get(k))
            .unwrap_or(&agent_rows.rows);
        let lines = sidebar_lines(rows, &resolve, separator, text_width);
        if lines.is_empty() {
            continue;
        }
        let bg = if focused { p.active_row_bg } else { p.sidebar_bg };
        let height = (lines.len() as u16).min(agents.bottom() - y);
        let rect = Rect::new(agents.x, y, agents.width, height);
        frame.render_widget(Paragraph::new(lines).style(Style::new().bg(bg)), rect);
        // The pane's badge, short, at the right end of the first row.
        if let Some((label, status)) = label.zip(badge) {
            let w = label.len() as u16;
            frame.render_widget(
                Paragraph::new(label).style(Style::new().bg(bg).fg(badge_color(status, &p)).add_modifier(Modifier::BOLD)),
                Rect::new(rect.right() - w, y, w, 1),
            );
        }
        app.view.hits.push((rect, Hit::Agent(entry.pane.clone())));
        y += height + agent_rows.row_gap;
    }

    if !notes.is_empty() {
        let hint_area = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
        frame.render_widget(Paragraph::new(Line::from(notes)), hint_area);
    }
}

/// The app's folder color for a project or folder icon.
fn folder_color(app: &App, color: notmux_core::theme::FolderColor) -> ratatui::style::Color {
    let p = &app.palette;
    if color == notmux_core::theme::FolderColor::Default {
        return p.subtext0;
    }
    let light = matches!(p.terminal.map(|t| t.background), Some(ratatui::style::Color::Rgb(r, g, b)) if (u16::from(r) + u16::from(g) + u16::from(b)) / 3 > 128);
    let base = if light { notmux_core::theme::LIGHT_THEME } else { notmux_core::theme::DARK_THEME };
    let value = base.get_folder_color(color);
    ratatui::style::Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

/// The NotMux projects, as the app's sidebar lists them: folders with
/// their projects, worktrees under their main project, the project's
/// colored folder icon, its name, its terminal count, the worktree count
/// and the rolled-up agent state. Nothing expands: the agents are listed
/// below. Returns the next free row.
fn draw_projects(app: &mut App, frame: &mut Frame, area: Rect, navigate: Option<&crate::app::SpaceItem>) -> u16 {
    use crate::projects::Row;
    let p = app.palette;
    let width = usize::from(area.width);
    let rows = app.sidebar_rows();
    let active_project = app.layout.workspace().and_then(|w| w.project.clone());
    let mut y = area.y;
    app.view.projects_area = area;
    app.view.entries.clear();
    for row in &rows {
        if y >= area.bottom() {
            break;
        }
        match row {
            // Another machine's projects follow under its name.
            Row::Machine { name } => {
                let line = Line::from(Span::styled(
                    format!(" @ {}", truncate(name, width.saturating_sub(4))),
                    Style::new().fg(p.overlay1).add_modifier(Modifier::BOLD),
                ));
                frame.render_widget(Paragraph::new(line), Rect::new(area.x, y, area.width, 1));
                y += 1;
            }
            Row::Folder { id, name, color, collapsed } => {
                let rect = Rect::new(area.x, y, area.width, 1);
                app.view.entries.push((id.clone(), rect));
                app.view.hits.push((rect, Hit::Folder(id.clone())));
                let line = Line::from(vec![
                    Span::raw(" "),
                    Span::styled(if *collapsed { "▸ " } else { "▾ " }, Style::new().fg(p.subtext0)),
                    Span::styled("■ ", Style::new().fg(folder_color(app, *color))),
                    Span::styled(
                        truncate(name, width.saturating_sub(6)),
                        Style::new().fg(p.subtext0).add_modifier(Modifier::BOLD),
                    ),
                ]);
                frame.render_widget(Paragraph::new(line), Rect::new(area.x, y, area.width, 1));
                y += 1;
            }
            Row::Project(project) => {
                // Its machine's terminals; git status of this machine's
                // directories only.
                let machine = app.target_of(&project.id).map(|(index, _)| index);
                let here = machine.is_some() && machine == app.local_index_pub();
                let host = machine.map(|index| app.machines[index].name.clone()).unwrap_or_default();
                // A folded group's row shows its worktrees' agents too.
                let panes: Vec<PaneRef> = project
                    .terminals
                    .iter()
                    .chain(&project.folded_terminals)
                    .map(|id| PaneRef {
                        host: host.clone(),
                        id: id.clone(),
                    })
                    .collect();
                let status = panes
                    .iter()
                    .filter_map(|pane| app.info(pane).and_then(|i| app.status_of(pane, i)))
                    .max();
                let active = active_project.as_deref() == Some(project.id.as_str());
                let bg = if navigate == Some(&crate::app::SpaceItem::Project(project.id.clone())) {
                    p.selection_bg
                } else if active {
                    p.active_row_bg
                } else {
                    p.sidebar_bg
                };
                // notherdr's space rows: the state dot (`·` without agents)
                // and the name; below, always, the branch with ahead/behind.
                let indent = "  ".repeat(usize::from(project.depth));
                let (icon, icon_style) = match status {
                    Some(s) => (
                        s.indicator(&p, app.config.ui.symbol_indicators),
                        Style::new().fg(s.color(&p)),
                    ),
                    None => ("·", Style::new().fg(p.overlay0)),
                };
                let name_style = if active {
                    Style::new().fg(p.text).add_modifier(Modifier::BOLD)
                } else {
                    Style::new().fg(p.subtext0)
                };
                let lead = 1 + indent.chars().count() + 2;
                let first = Line::from(vec![
                    Span::raw(format!(" {indent}")),
                    Span::styled(format!("{icon} "), icon_style),
                    Span::styled(truncate(&project.name, width.saturating_sub(lead)), name_style),
                ]);
                // notherdr's secondary style: mauve on the focused space.
                let secondary = Style::new().fg(if active { p.mauve } else { p.overlay0 });
                let mut second = vec![Span::raw(format!("   {indent}"))];
                if let Some(git) = app.git.get(&project.path).filter(|_| here) {
                    second.push(Span::styled(git.branch.clone(), secondary));
                    if git.ahead > 0 {
                        second.push(Span::styled(format!(" ↑{}", git.ahead), Style::new().fg(p.green)));
                    }
                    if git.behind > 0 {
                        second.push(Span::styled(format!(" ↓{}", git.behind), Style::new().fg(p.red)));
                    }
                } else if here && app.git.without_repo(&project.path) {
                    // A project folder without a repository keeps its
                    // second line.
                    second.push(Span::styled("no git", secondary));
                }
                let second = crate::tokens::fit(second, width);
                let height = 2.min(area.bottom() - y);
                let rect = Rect::new(area.x, y, area.width, height);
                frame.render_widget(Paragraph::new(vec![first, second]).style(Style::new().bg(bg)), rect);
                app.view.hits.push((rect, Hit::Project(project.id.clone())));
                // herdr's group toggle: at the right end of a main project
                // with worktrees, ▾ open, ▸ folded.
                if project.worktrees > 0 && rect.width > 0 {
                    let toggle = Rect::new(rect.right() - 1, rect.y, 1, 1);
                    let arrow = if project.collapsed { "▸" } else { "▾" };
                    frame.render_widget(
                        Paragraph::new(arrow).style(Style::new().fg(p.accent).bg(bg)),
                        toggle,
                    );
                    app.view.hits.push((toggle, Hit::GroupToggle(project.id.clone())));
                }
                if app.is_top_entry(&project.id) {
                    app.view.entries.push((project.id.clone(), rect));
                }
                y += height + app.config.ui.sidebar_spaces.row_gap;
            }
        }
    }
    // A dragged entry: a line where it would go (herdr's drop indicator).
    if let Some(drag) = app.entry_drag.as_ref().filter(|d| d.moved)
        && let Some(before) = app.entry_drop_target(drag.at)
    {
        let line_y = match before.and_then(|id| app.view.entries.iter().find(|(e, _)| *e == id).map(|(_, r)| r.y)) {
            Some(top) if top > area.y => top - 1,
            Some(top) => top,
            None => y.min(area.bottom().saturating_sub(1)),
        };
        frame.render_widget(
            Paragraph::new("─".repeat(width)).style(Style::new().fg(p.accent)),
            Rect::new(area.x, line_y, area.width, 1),
        );
    }
    y
}

/// The lines of one sidebar entry: every configured row, the first after
/// one space, the rest indented under its text. A row without a value stays
/// as an empty line, so every entry keeps its height (the second line is
/// always there).
fn sidebar_lines(
    rows: &[Vec<crate::config::TokenSpec>],
    resolve: &dyn Fn(&str) -> Option<Value>,
    separator: Style,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for row in rows {
        let indent = if lines.is_empty() { " " } else { "   " };
        let mut all = vec![Span::raw(indent)];
        all.extend(tokens::row(row, resolve, separator).unwrap_or_default());
        lines.push(tokens::fit(all, width));
    }
    lines
}

/// notherdr's mode bar: in the prefix, navigate, resize and copy modes it
/// covers the bottom row (the resource bar) with the mode and its keys; the
/// copy search is typed here. Returns the cursor of the search field.
fn draw_mode_bar(app: &App, frame: &mut Frame, bar: Rect) -> Option<Position> {
    use crate::keymap::Action;
    if bar.is_empty() {
        return None;
    }
    let p = &app.palette;
    // The resource bar's row: on the terminal's background, as the bar.
    let base = Style::new().fg(p.overlay0).bg(ratatui::style::Color::Reset);
    let key = Style::new().fg(p.accent).bg(ratatui::style::Color::Reset).add_modifier(Modifier::BOLD);
    let mode_fg = match p.panel_bg {
        ratatui::style::Color::Reset => p.surface_dim,
        color => color,
    };
    let mode_style = |bg| Style::new().fg(mode_fg).bg(bg).add_modifier(Modifier::BOLD);
    let help = app.keymap.prefix_rhs(Action::Help);
    let segments: Vec<(String, Style)> = match &app.mode {
        Mode::Prefix => vec![
            (" PREFIX ".into(), mode_style(p.accent)),
            (" ".into(), base),
            ("esc".into(), key),
            (" cancel  ".into(), base),
            (app.keymap.prefix_label(), key),
            (" send prefix  ".into(), base),
            (app.keymap.prefix_rhs(Action::WorkspacePicker), key),
            (" workspace nav  ".into(), base),
            (help, key),
            (" keybinds".into(), base),
        ],
        // Our navigate keys: ↑/↓ and 1-9 pick a workspace, h/j/k/l a pane.
        Mode::Navigate { .. } => vec![
            (" NAVIGATE ".into(), mode_style(p.accent)),
            (" esc back  ".into(), base),
            ("↑/↓".into(), key),
            (" workspace  ".into(), base),
            ("h/j/k/l".into(), key),
            (" pane  ".into(), base),
            (help, key),
            (" keybinds".into(), base),
        ],
        Mode::Resize => vec![
            (" RESIZE ".into(), mode_style(p.mauve)),
            ("  ".into(), base),
            ("h/l".into(), key),
            (" width  ".into(), base),
            ("j/k".into(), key),
            (" height  ".into(), base),
            ("esc".into(), key),
            (" done".into(), base),
        ],
        Mode::Copy(state) => {
            if let Some((field, forward)) = &state.search {
                frame.render_widget(Block::new().style(base), bar);
                frame.render_widget(Paragraph::new(" COPY ").style(mode_style(p.accent)), Rect::new(bar.x, bar.y, 6.min(bar.width), 1));
                if bar.width >= 8 {
                    frame.render_widget(
                        Paragraph::new(if *forward { "/" } else { "?" }).style(key),
                        Rect::new(bar.x + 7, bar.y, 1, 1),
                    );
                }
                let footer = "  enter search  esc cancel";
                let footer_width = if bar.width >= 50 { footer.len() as u16 } else { 0 };
                let start = 8.min(bar.width);
                let field_rect = Rect::new(bar.x + start, bar.y, bar.width.saturating_sub(start + footer_width), 1);
                let (text, col) = field.view(usize::from(field_rect.width.saturating_sub(1)));
                frame.render_widget(Paragraph::new(text).style(Style::new().fg(p.text).bg(p.panel_bg)), field_rect);
                if footer_width > 0 {
                    frame.render_widget(
                        Paragraph::new(footer).style(base),
                        Rect::new(bar.right() - footer_width, bar.y, footer_width, 1),
                    );
                }
                return (field_rect.width > 0).then(|| Position::new(field_rect.x + col as u16, bar.y));
            }
            let select = if state.selecting() { "selecting" } else { "select" };
            let (exit_keys, exit_label) = if !state.searched() && !state.selecting() {
                ("q/esc", " exit")
            } else {
                ("esc", " clear  q exit")
            };
            vec![
                (" COPY ".into(), mode_style(p.accent)),
                (" ".into(), base),
                ("h/j/k/l w/b/e { }".into(), key),
                (" move  ".into(), base),
                ("/ ?".into(), key),
                (" search  ".into(), base),
                ("n/N".into(), key),
                (" repeat  ".into(), base),
                ("v/space".into(), key),
                (format!(" {select}  "), base),
                ("y/enter".into(), key),
                (" copy  ".into(), base),
                (exit_keys.into(), key),
                (exit_label.into(), base),
            ]
        }
        _ => return None,
    };
    frame.render_widget(Block::new().style(base), bar);
    let spans: Vec<Span<'static>> = segments.into_iter().map(|(text, style)| Span::styled(text, style)).collect();
    // Cut at the edge like herdr, without an ellipsis.
    frame.render_widget(Paragraph::new(Line::from(spans)), bar);
    None
}

/// The smallest tab and the `+` after the tabs (herdr's `MIN_TAB_WIDTH`,
/// `NEW_TAB_WIDTH`).
const MIN_TAB_WIDTH: u16 = 8;
const NEW_TAB_WIDTH: u16 = 3;

/// A pane's tab strip, drawn like herdr's tab bar (`tabs.rs`): one filled
/// tab per stacked terminal, its name centered with two cells either side,
/// a cell between tabs, `+` right behind the last. The shown tab of the
/// focused pane is in the accent color with the panel's color as text
/// (herdr's `panel_contrast_fg`); a shown tab elsewhere is raised, the
/// rest are on `surface0`. Closing: the context menu or the key.
fn draw_strip(app: &mut App, frame: &mut Frame, area: Rect, leaf: &crate::layout::Leaf, focused: bool) {
    let p = app.palette;
    // On the terminal's background, like the resource bar.
    frame.render_widget(Block::new().style(Style::new().bg(ratatui::style::Color::Reset)), area);
    let contrast = on_accent(&p);
    let mut x = area.x;
    let right = area.right().saturating_sub(NEW_TAB_WIDTH);
    for (i, tab) in leaf.tabs.iter().enumerate() {
        if x >= right {
            break;
        }
        let pane = &tab.pane;
        let shown = i == leaf.active;
        // A group (a split kept as one tab) is "Tab n", as in the app.
        let mut label = if tab.group { format!("Tab {}", i + 1) } else { app.border_label(pane) };
        if app.machines.len() > 1 && !tab.group {
            label = format!("{label} @{}", pane.host);
        }
        // An agent's state leads its name.
        let icon = app
            .info(pane)
            .filter(|_| !tab.group)
            .and_then(|info| app.status_of(pane, info))
            .map(|s| s.indicator(&p, app.config.ui.symbol_indicators))
            .filter(|icon| !icon.is_empty());
        let name = match icon {
            Some(icon) => format!("{icon} {}", truncate(&label, 24)),
            None => truncate(&label, 24),
        };
        let desired = (name.chars().count() as u16 + 4).max(MIN_TAB_WIDTH);
        let width = desired.min(right - x);
        let style = match (shown, focused) {
            (true, true) => Style::new().fg(contrast).bg(p.accent),
            (true, false) => Style::new().fg(p.text).bg(p.surface1),
            _ => Style::new().fg(p.overlay0).bg(p.surface0),
        };
        let padding = width.saturating_sub(name.chars().count() as u16);
        let left = padding / 2;
        let text = format!(
            "{:left$}{}{:right$}",
            "",
            truncate(&name, usize::from(width)),
            "",
            left = usize::from(left),
            right = usize::from(padding - left)
        );
        let rect = Rect::new(x, area.y, width, 1);
        frame.render_widget(Paragraph::new(text).style(style), rect);
        let hit = if tab.group { Hit::StackGroup(pane.clone()) } else { Hit::StackTab(pane.clone()) };
        app.view.hits.push((rect, hit));
        x = x.saturating_add(width + 1);
        if width < desired {
            break;
        }
    }
    if let Some(shown) = &leaf.shown {
        let plus = Rect::new(x.min(area.right()), area.y, area.right().saturating_sub(x).min(NEW_TAB_WIDTH), 1);
        frame.render_widget(Paragraph::new(" + ").style(Style::new().fg(p.overlay1)), plus);
        app.view.hits.push((plus, Hit::StackNew(shown.clone())));
    }
}

/// The drop zone under a dragged tab, highlighted like the app's.
fn draw_drop_zone(app: &App, frame: &mut Frame) {
    let Some(drag) = &app.tab_drag else {
        return;
    };
    if !drag.moved {
        return;
    }
    let at = drag.at;
    let Some((_, outer, _)) = app.view.panes.iter().find(|(_, outer, _)| outer.contains(at)) else {
        return;
    };
    let zone = crate::layout::Zone::at(*outer, at.x, at.y).rect(*outer);
    let color = app.palette.selection_bg;
    for y in zone.top()..zone.bottom() {
        for x in zone.left()..zone.right() {
            if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                cell.set_bg(color);
            }
        }
    }
}

/// Draw the workspace's panes (each with its tab strip, separators between
/// them); returns the focused terminal's cursor.
fn draw_panes(app: &mut App, frame: &mut Frame, area: Rect) -> Option<Position> {
    let p = app.palette;
    let mut placement = Placement::default();
    // The app's `show_focused_border`: every pane gets room for a frame;
    // the focused one's is drawn (blinking frames use it too).
    let bordered = app.config.ui.show_focused_border;
    if app.layout.active_tab().is_none() {
        draw_no_terminal(app, frame, area);
        app.view.splits.clear();
        app.view.panes.clear();
        app.view.pane_cursor = None;
        return None;
    }
    if let Some(tab) = app.layout.active_tab() {
        if tab.zoom {
            if let Some((tabs, active)) = tab.root.leaf_of(&tab.focus) {
                placement.panes.push((tab.focus.clone(), area));
                let members = tabs.iter().map(|t| t.pane.clone()).collect();
                placement.leaves.push(crate::layout::Leaf {
                    area,
                    tabs,
                    active,
                    shown: Some(tab.focus.clone()),
                    members,
                });
            }
        } else {
            tab.root.place(area, if bordered { 0 } else { 1 }, &mut placement);
        }
    }
    app.view.bordered = bordered;
    app.view.splits = placement.splits.clone();
    // Separators between leaves; framed panes are separated by their frames.
    for split in placement.splits.iter().filter(|_| !bordered) {
        let line = if split.vertical { "│" } else { "─" };
        let sep = if split.vertical {
            Rect::new(split.separator.x, split.separator.y, 1, split.separator.height)
        } else {
            Rect::new(split.separator.x, split.separator.y, split.separator.width, 1)
        };
        for y in sep.top()..sep.bottom() {
            for x in sep.left()..sep.right() {
                if let Some(cell) = frame.buffer_mut().cell_mut((x, y)) {
                    cell.set_symbol(line).set_style(Style::new().fg(p.surface1));
                }
            }
        }
    }
    let focus = app.focused();
    let mut panes: Vec<(PaneRef, Rect, Rect)> = Vec::new();
    // The frame of each framed pane, for its badge.
    let mut frames: Vec<(PaneRef, Rect)> = Vec::new();
    for leaf in placement.leaves.clone() {
        let outer = leaf.area;
        let focused = focus.as_ref().is_some_and(|f| leaf.members.contains(f));
        let Some(pane_ref) = leaf.shown.clone() else {
            // A stack showing a group: only its strip; the group's panes
            // are leaves of their own below it.
            draw_strip(app, frame, outer, &leaf, focused);
            continue;
        };
        let below_strip = if outer.height >= 3 {
            draw_strip(app, frame, Rect::new(outer.x, outer.y, outer.width, 1), &leaf, focused);
            Rect::new(outer.x, outer.y + 1, outer.width, outer.height - 1)
        } else {
            outer
        };
        let mut content = if bordered && below_strip.width > 2 && below_strip.height > 2 {
            // As in the app: the focused pane's frame in the accent colour,
            // the others' room left empty; a blinking frame wins.
            let color = match app.flash(&pane_ref) {
                Some(status) => Some(badge_color(status, &p)),
                None if focused => Some(p.accent),
                None => None,
            };
            let block = Block::new().borders(Borders::ALL).border_type(BorderType::Plain);
            let inner = block.inner(below_strip);
            if let Some(color) = color {
                frame.render_widget(block.border_style(Style::new().fg(color)), below_strip);
            }
            frames.push((pane_ref.clone(), below_strip));
            inner
        } else {
            below_strip
        };
        let pane_ref = &pane_ref;
        let outer = &outer;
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
    let mut pane_cursor = None;
    for (pane_ref, _, content) in &panes {
        if app.is_board(pane_ref) {
            let focused = focus.as_ref() == Some(pane_ref);
            draw_board(app, frame, *content, pane_ref, focused);
            continue;
        }
        let Some(pane) = app.panes.get(pane_ref) else {
            frame.render_widget(
                Paragraph::new(" starting…").style(Style::new().fg(p.overlay0)),
                *content,
            );
            continue;
        };
        // The program's own colors in the outer terminal's theme (herdr).
        let c = render::draw_terminal(&pane.term, *content, frame.buffer_mut(), p.surface1, None);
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
            pane_cursor = render::cursor_cell(&pane.term, *content);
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
            }
        }
    }
    // Panes without room for a frame blink one over their edge cells; the
    // pane keeps its size, the program never sees it.
    for (pane_ref, _, content) in &panes {
        if frames.iter().any(|(p, _)| p == pane_ref) || content.width < 3 || content.height < 3 {
            continue;
        }
        if let Some(status) = app.flash(pane_ref) {
            let ring = Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Plain)
                .border_style(Style::new().fg(badge_color(status, &p)));
            frame.render_widget(ring, *content);
            if cursor.is_some_and(|c| !Rect::new(content.x + 1, content.y + 1, content.width - 2, content.height - 2).contains(c)) {
                cursor = None;
            }
        }
    }
    // notherdr's attention badges: right on the pane's frame (on the tab
    // strip's row without one, else inside the content); the cursor never
    // shows through them.
    for (pane_ref, outer, content) in &panes {
        let Some(status) = app.badge(pane_ref) else {
            continue;
        };
        let framed = frames.iter().find(|(p, _)| p == pane_ref).map(|(_, f)| *f);
        let area = if let Some(frame_rect) = framed {
            Rect::new(frame_rect.x + 1, frame_rect.y, frame_rect.width.saturating_sub(2), 1)
        } else if content.y > outer.y {
            Rect::new(content.x, outer.y, outer.right().saturating_sub(1).saturating_sub(content.x), 1)
        } else {
            Rect::new(content.x, content.y, content.width, 1)
        };
        let Some(text) = badge_label(status, area.width) else {
            continue;
        };
        let width = text.len() as u16;
        let rect = Rect::new(area.right() - width, area.y, width, 1);
        frame.render_widget(Paragraph::new(text).style(badge_style(status, &p)), rect);
        if cursor.is_some_and(|c| rect.contains(c)) {
            cursor = None;
        }
    }
    app.view.panes = panes;
    app.view.pane_cursor = pane_cursor;
    cursor
}

/// The middle without a terminal, as the app's empty project column: what
/// is missing and a button that starts a terminal (in the project shown
/// here, else in a new workspace).
fn draw_no_terminal(app: &mut App, frame: &mut Frame, area: Rect) {
    let p = app.palette;
    let project = app
        .location
        .as_ref()
        .and_then(|id| app.project_row(id))
        .map(|project| (project.id.clone(), project.name.clone()));
    let (title, hint) = match &project {
        Some(_) => (
            "No terminal attached",
            "This project is saved as a bookmark. Start a terminal to begin working.",
        ),
        None => ("No terminal open", "Start a terminal to begin working."),
    };
    let width = area.width.saturating_sub(4).min(44);
    let mut lines: Vec<Line> = Vec::new();
    if let Some((_, name)) = &project {
        lines.push(Line::from(Span::styled(
            truncate(name, usize::from(width)),
            Style::new().fg(p.overlay1).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::default());
    }
    lines.push(Line::from(Span::styled(title, Style::new().fg(p.overlay1))));
    lines.extend(
        wrap_words(hint, usize::from(width))
            .into_iter()
            .map(|line| Line::from(Span::styled(line, Style::new().fg(p.overlay0)))),
    );
    lines.push(Line::default());
    let button = " ▶ Start Terminal ";
    let button_width = button.chars().count() as u16;
    let height = lines.len() as u16 + 1;
    if area.height < height || area.width < button_width {
        return;
    }
    let top = area.y + (area.height - height) / 2;
    for (row, line) in lines.into_iter().enumerate() {
        let rect = Rect::new(area.x, top + row as u16, area.width, 1);
        frame.render_widget(Paragraph::new(line).alignment(ratatui::layout::Alignment::Center), rect);
    }
    let at = Rect::new(area.x + (area.width - button_width) / 2, top + height - 1, button_width, 1);
    // As the focused shown tab.
    frame.render_widget(
        Paragraph::new(button).style(Style::new().fg(on_accent(&p)).bg(p.accent)),
        at,
    );
    app.view.hits.push((at, Hit::StartTerminal(project.map(|(id, _)| id))));
}

/// Text on the accent colour (the focused tab, the Start Terminal button):
/// the panel colour, or the dim surface where the panel is the terminal's.
fn on_accent(p: &crate::theme::Palette) -> ratatui::style::Color {
    match p.panel_bg {
        ratatui::style::Color::Reset => p.surface_dim,
        color => color,
    }
}

/// `text` in lines of at most `width` characters, broken between words.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let fits = line.is_empty() || line.chars().count() + 1 + word.chars().count() <= width;
        if !fits {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// notherdr's badge text: full when it fits, else short, else nothing (never
/// a misleading fragment).
fn badge_label(status: crate::theme::AgentStatus, width: u16) -> Option<&'static str> {
    let (full, short) = match status {
        crate::theme::AgentStatus::Done => (" Turn Complete ", "Complete"),
        crate::theme::AgentStatus::Blocked => (" Needs input ", "Input"),
        _ => return None,
    };
    let text = if usize::from(width) >= full.len() { full } else { short };
    (usize::from(width) >= text.len()).then_some(text)
}

/// notherdr's badge colors: a blocked agent red like its status dot, a
/// completed turn yellow.
fn badge_color(status: crate::theme::AgentStatus, p: &crate::theme::Palette) -> ratatui::style::Color {
    match status {
        crate::theme::AgentStatus::Blocked => p.red,
        _ => p.yellow,
    }
}

fn badge_style(status: crate::theme::AgentStatus, p: &crate::theme::Palette) -> Style {
    let fg = match p.panel_bg {
        ratatui::style::Color::Reset => p.surface_dim,
        color => color,
    };
    Style::new().fg(fg).bg(badge_color(status, p)).add_modifier(Modifier::BOLD)
}

/// A scrollbar for a terminal's history: nothing without history, else a
/// track with a thumb for the visible part.
fn draw_scrollbar(term: &notmux_terminal::pty_server::ShownTerminal, gutter: Rect, frame: &mut Frame, p: &crate::theme::Palette) {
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
                crate::app::Prompt::RenameWorkspace(..) => "rename workspace",
                crate::app::Prompt::RenameProject(_) => "rename project",
                crate::app::Prompt::RenamePane(_) => "rename pane",
                crate::app::Prompt::NewWorktree => "new worktree: branch",
                crate::app::Prompt::CreateWorktree(_) => "create worktree: branch",
                crate::app::Prompt::BoardAdd(_) => "new ticket: title",
                crate::app::Prompt::BoardRename(..) => "edit ticket: title",
                crate::app::Prompt::BoardBody(..) => "ticket description (empty: the title is the task)",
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
            let width = (text.chars().count() as u16 + 4).clamp(30.min(area.width), area.width);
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
            for (i, (text, action)) in menu.items.iter().enumerate() {
                let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
                if row.y >= inner.bottom() {
                    break;
                }
                // The app's coloured entries: Delete Project in its error
                // colour, Close Worktree in its warning colour.
                let fg = match action {
                    crate::app::MenuAction::DeleteProject(_) => p.red,
                    crate::app::MenuAction::CloseWorktree(..) => p.yellow,
                    _ => p.text,
                };
                let style = if i == menu.cursor {
                    Style::new().fg(fg).bg(p.selection_bg)
                } else {
                    Style::new().fg(fg)
                };
                frame.render_widget(Paragraph::new(format!(" {text}")).style(style), row);
                app.view.hits.push((row, Hit::MenuItem(i)));
            }
        }
        Mode::Settings(settings) => draw_settings(app, frame, settings),
        Mode::AddProject(dialog) => cursor = draw_add_project(app, frame, dialog),
        _ => {}
    }
    app.mode = mode;
    cursor
}

/// herdr's settings dialog (`settings_overlay.rs`): 76 × 22 in the middle of
/// the screen, a square accent border, the section tabs, the choices, the
/// `↵ apply` / `esc close` buttons and the key hint.
fn draw_settings(app: &mut App, frame: &mut Frame, settings: &crate::app::settings::Settings) {
    use crate::app::settings::{self as s, SettingsSection};
    let p = app.palette;
    let screen = app.screen;
    let width = 76.min(screen.width.saturating_sub(4));
    // herdr's: the integrations grow with their list and messages.
    let wanted = if settings.section == SettingsSection::Integrations {
        (14 + settings.integrations.len().max(1) as u16 + settings.integration_messages.len().min(6) as u16).max(22)
    } else {
        22
    };
    let height = wanted.min(screen.height.saturating_sub(2));
    if width < 22 || height < 10 {
        return;
    }
    let popup = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(p.accent).bg(p.panel_bg))
        .style(Style::new().bg(p.panel_bg));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    app.view.hits.push((popup, Hit::SettingsPanel));
    let contrast = on_accent(&p);
    let bold = |fg| Style::new().fg(fg).bg(p.panel_bg).add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(p.overlay1).bg(p.panel_bg);
    let accent = Style::new().fg(contrast).bg(p.accent).add_modifier(Modifier::BOLD);
    let buf = frame.buffer_mut();
    let put = |buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, w: u16, text: &str, style: Style| {
        if w > 0 && y < inner.bottom() {
            buf.set_stringn(x, y, text, usize::from(w), style);
        }
    };
    put(buf, inner.x, inner.y, inner.width, " settings", bold(p.text));

    // The section tabs.
    let mut tab_x = inner.x;
    for section in SettingsSection::ALL {
        let label = format!(" {} ", section.label());
        let w = (label.chars().count() as u16).min(inner.right().saturating_sub(tab_x));
        let rect = Rect::new(tab_x, inner.y + 1, w, 1);
        let style = if section == settings.section { accent } else { dim };
        buf.set_style(rect, style);
        put(buf, rect.x, rect.y, rect.width, &label, style);
        app.view.hits.push((rect, Hit::SettingsTab(section)));
        tab_x = tab_x.saturating_add(w + 1);
        if tab_x >= inner.right() {
            break;
        }
    }
    put(
        buf,
        inner.x,
        inner.y + 2,
        inner.width,
        &"─".repeat(usize::from(inner.width)),
        Style::new().fg(p.surface0).bg(p.panel_bg),
    );

    // The choices.
    let content = Rect::new(inner.x, inner.y + 4, inner.width, inner.height.saturating_sub(7));
    let mut choice = |buf: &mut ratatui::buffer::Buffer, rect: Rect, label: &str, index: usize, current: bool| {
        let selected = index == settings.selected;
        let style = if selected { accent } else { Style::new().fg(p.text).bg(p.panel_bg) };
        buf.set_style(rect, style);
        let marker = if selected { "▸" } else { " " };
        let current = if current { " ✓" } else { "" };
        put(buf, rect.x, rect.y, rect.width, &format!(" {marker} {label}{current}"), style);
        app.view.hits.push((rect, Hit::SettingsChoice(index)));
    };
    let section = |buf: &mut ratatui::buffer::Buffer, title: &str, description: &str| {
        put(buf, content.x, content.y, content.width, title, bold(p.text));
        put(buf, content.x, content.y + 1, content.width, description, dim);
    };
    let list = |choices: &[&str]| -> Vec<(Rect, String, usize)> {
        let gap = u16::from(choices.len() > 2);
        choices
            .iter()
            .enumerate()
            .map(|(i, c)| (Rect::new(content.x, content.y + 3 + i as u16 * (1 + gap), content.width, 1), c.to_string(), i))
            .filter(|(r, _, _)| r.y < content.bottom())
            .collect()
    };
    match settings.section {
        SettingsSection::Theme => {
            let visible = usize::from(content.height);
            let scroll = settings.selected.saturating_sub(visible.saturating_sub(1));
            let original = s::normalized_theme_name(&settings.original_theme);
            for (row, (index, name)) in crate::theme::Palette::NAMES.iter().enumerate().skip(scroll).take(visible).enumerate() {
                let rect = Rect::new(content.x, content.y + row as u16, content.width, 1);
                choice(buf, rect, name, index, s::normalized_theme_name(name) == original);
            }
        }
        SettingsSection::Indicators => {
            section(buf, "agent status indicators", "choose color dots or distinct symbols for each state");
            for (rect, label, index) in list(&s::INDICATOR_CHOICES) {
                choice(buf, rect, &label, index, false);
            }
        }
        SettingsSection::Sound => {
            section(buf, "sound alerts", "play sounds when agents change state in background");
            for (rect, label, index) in list(&s::SOUND_CHOICES) {
                choice(buf, rect, &label, index, false);
            }
        }
        SettingsSection::Toast => {
            section(buf, "notification popups", "choose where background popup notifications should appear");
            for (rect, label, index) in list(&s::TOAST_CHOICES) {
                choice(buf, rect, &label, index, false);
            }
        }
        // herdr's `render_integrations`.
        SettingsSection::Integrations => {
            section(buf, "agent integrations", "enable session restore and, where supported, direct status updates");
            if settings.integrations.is_empty() {
                put(buf, content.x, content.y + 3, content.width, " no integration targets available", dim);
            }
            let visible = usize::from(content.height.saturating_sub(3));
            let scroll = settings.selected.saturating_sub(visible.saturating_sub(1));
            let label_width = 16.min(content.width.saturating_sub(3));
            let status_offset = 3 + label_width;
            for (row, integration) in settings.integrations.iter().skip(scroll).take(visible).enumerate() {
                let y = content.y + 3 + row as u16;
                use notmux_agent_hooks::IntegrationState;
                let (marker, color, status) = match integration.state {
                    IntegrationState::Current => ("✓", p.green, "installed"),
                    IntegrationState::Outdated => ("↻", p.yellow, "update available"),
                    IntegrationState::NotInstalled if integration.available => ("+", p.accent, "available"),
                    IntegrationState::NotInstalled => ("–", p.overlay0, "not found"),
                };
                put(buf, content.x, y, 3, &format!(" {marker}"), Style::new().fg(color).bg(p.panel_bg));
                put(buf, content.x + 3, y, label_width, integration.label, Style::new().fg(p.subtext0).bg(p.panel_bg));
                put(buf, content.x + status_offset, y, content.width.saturating_sub(status_offset), status, dim);
            }
            let message_y = content.y + 4 + settings.integrations.len() as u16;
            for (offset, message) in settings.integration_messages.iter().take(6).enumerate() {
                let y = message_y + offset as u16;
                if y < content.bottom() {
                    put(buf, content.x, y, content.width, &format!(" {message}"), dim);
                }
            }
        }
    }

    // The buttons (herdr's `row(inner, [10, 12], 2, last line)`) and the
    // key hint above them. The integrations show `↵ install` only when an
    // agent needs it.
    let installable = settings.integrations.iter().any(|i| i.needs_install());
    let show_primary = settings.section != SettingsSection::Integrations || installable;
    let (apply_w, close_w, gap) = (10u16, 12u16, 2u16);
    let total = if show_primary { apply_w + gap + close_w } else { close_w };
    let x = inner.x + inner.width.saturating_sub(total) / 2;
    let y = inner.y + inner.height.saturating_sub(1);
    let apply = Rect::new(x, y, apply_w.min(inner.width), 1);
    let close_x = if show_primary { x + apply_w + gap } else { x };
    let close = Rect::new(close_x, y, close_w.min(inner.right().saturating_sub(close_x)), 1);
    let button = |buf: &mut ratatui::buffer::Buffer, rect: Rect, text: &str, style: Style| {
        buf.set_style(rect, style);
        let w = (text.chars().count() as u16).min(rect.width);
        put(buf, rect.x + (rect.width - w) / 2, rect.y, w, text, style);
    };
    if show_primary {
        let label = if settings.section == SettingsSection::Integrations { " ↵ install " } else { " ↵ apply " };
        button(buf, apply, label, accent);
        app.view.hits.push((apply, Hit::SettingsApply));
    }
    button(
        buf,
        close,
        " esc close ",
        Style::new().fg(p.text).bg(p.surface0).add_modifier(Modifier::BOLD),
    );
    app.view.hits.push((close, Hit::SettingsClose));
    put(buf, inner.x, inner.bottom().saturating_sub(2), inner.width, " ↑↓ select  tab section", dim);
}

/// The app's "Add Project" dialog, drawn as the settings dialog: target
/// chips (several machines), name, path, search, the folder list, the key
/// hint and the `↵ add` (`↵ open` with a folder selected) / `esc close`
/// buttons. Returns the cursor of the focused text field.
fn draw_add_project(app: &mut App, frame: &mut Frame, dialog: &crate::app::add_project::AddProject) -> Option<Position> {
    use crate::app::add_project::AddField;
    let p = app.palette;
    let screen = app.screen;
    let several = dialog.targets.len() > 1;
    let width = 76.min(screen.width.saturating_sub(4));
    let height = 34.min(screen.height.saturating_sub(2));
    if width < 24 || height < 18 {
        return None;
    }
    let popup = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, popup);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(p.accent).bg(p.panel_bg))
        .style(Style::new().bg(p.panel_bg));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    app.view.hits.push((popup, Hit::AddProjectPanel));
    let contrast = on_accent(&p);
    let bold = |fg| Style::new().fg(fg).bg(p.panel_bg).add_modifier(Modifier::BOLD);
    let dim = Style::new().fg(p.overlay1).bg(p.panel_bg);
    let accent = Style::new().fg(contrast).bg(p.accent).add_modifier(Modifier::BOLD);
    let buf = frame.buffer_mut();
    let put = |buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, w: u16, text: &str, style: Style| {
        if w > 0 && y < inner.bottom() {
            buf.set_stringn(x, y, text, usize::from(w), style);
        }
    };
    put(buf, inner.x, inner.y, inner.width, " add project", bold(p.text));
    put(
        buf,
        inner.x,
        inner.y + 1,
        inner.width,
        &"─".repeat(usize::from(inner.width)),
        Style::new().fg(p.surface0).bg(p.panel_bg),
    );
    let label_style = |field: AddField| if dialog.field == field { bold(p.accent) } else { dim };
    let mut y = inner.y + 3;
    let mut cursor = None;

    // The targets, as the app's chips.
    if several {
        put(buf, inner.x, y, inner.width, " target", label_style(AddField::Target));
        let mut x = inner.x + 1;
        for (i, machine) in dialog.targets.iter().enumerate() {
            let label = match app.machines.get(*machine) {
                Some(m) if m.origin == crate::app::Origin::Local => "Local".to_string(),
                Some(m) => m.name.clone(),
                None => continue,
            };
            let text = format!(" {label} ");
            let w = (text.chars().count() as u16).min(inner.right().saturating_sub(x));
            let rect = Rect::new(x, y + 1, w, 1);
            let style = if i == dialog.target { accent } else { Style::new().fg(p.overlay1).bg(p.surface0) };
            buf.set_style(rect, style);
            put(buf, rect.x, rect.y, rect.width, &text, style);
            app.view.hits.push((rect, Hit::AddProjectTarget(i)));
            x = x.saturating_add(w + 1);
            if x >= inner.right() {
                break;
            }
        }
        y += 3;
    }

    // A text field: its label, then its line on surface0.
    let mut field = |buf: &mut ratatui::buffer::Buffer, y: u16, label: &str, which: AddField, text: &crate::textfield::TextField| {
        put(buf, inner.x, y, inner.width, &format!(" {label}"), label_style(which));
        let rect = Rect::new(inner.x + 1, y + 1, inner.width.saturating_sub(2), 1);
        let style = Style::new().fg(p.text).bg(p.surface0);
        buf.set_style(rect, style);
        let (view, col) = text.view(usize::from(rect.width.saturating_sub(2)));
        put(buf, rect.x + 1, rect.y, rect.width.saturating_sub(1), &view, style);
        app.view.hits.push((Rect::new(inner.x, y, inner.width, 2), Hit::AddProjectField(which)));
        if dialog.field == which && rect.y < inner.bottom() {
            cursor = Some(Position::new(rect.x + 1 + col as u16, rect.y));
        }
    };
    field(buf, y, "name", AddField::Name, &dialog.name);
    y += 3;
    let local = dialog
        .targets
        .get(dialog.target)
        .and_then(|i| app.machines.get(*i))
        .is_some_and(|m| m.origin == crate::app::Origin::Local);
    field(buf, y, "path", AddField::Path, &dialog.path);
    y += 3;
    field(buf, y, "search folders below the path", AddField::Search, &dialog.search);
    y += 2;

    // The folder list, scrolled to keep the selection in view.
    let list_bottom = inner.bottom().saturating_sub(3);
    let visible = usize::from(list_bottom.saturating_sub(y));
    if !local {
        put(buf, inner.x + 1, y, inner.width.saturating_sub(2), " browsing is for this machine's folders", dim);
    } else if dialog.entries.is_empty() {
        let text = if dialog.search.is_empty() { " no folders here" } else { " no folder found" };
        put(buf, inner.x + 1, y, inner.width.saturating_sub(2), text, dim);
    }
    let scroll = dialog.selected.map_or(0, |s| s.saturating_sub(visible.saturating_sub(1)));
    for (row, (i, entry)) in dialog.entries.iter().enumerate().skip(scroll).take(visible).enumerate() {
        let rect = Rect::new(inner.x + 1, y + row as u16, inner.width.saturating_sub(2), 1);
        let style = if dialog.selected == Some(i) { accent } else { Style::new().fg(p.text).bg(p.panel_bg) };
        buf.set_style(rect, style);
        let icon = if entry.parent { "↑" } else { "▸" };
        let icon_style = if dialog.selected == Some(i) { style } else { style.fg(p.accent) };
        put(buf, rect.x + 1, rect.y, 1, icon, icon_style);
        put(buf, rect.x + 3, rect.y, rect.width.saturating_sub(3), &entry.label, style);
        app.view.hits.push((rect, Hit::AddProjectEntry(i)));
    }

    // The key hint and the buttons (as the settings dialog's).
    let hint = if dialog.selected.is_some() {
        " ↑↓ select  ↵ → open  ← up  esc back"
    } else if several {
        " ↑↓ folders  tab field  ←→ target  ↵ add"
    } else {
        " ↑↓ folders  tab field  ↵ add"
    };
    put(buf, inner.x, inner.bottom().saturating_sub(2), inner.width, hint, dim);
    let (add_w, close_w, gap) = (9u16, 12u16, 2u16);
    let total = add_w + gap + close_w;
    let x = inner.x + inner.width.saturating_sub(total) / 2;
    let by = inner.y + inner.height.saturating_sub(1);
    let add = Rect::new(x, by, add_w.min(inner.width), 1);
    let close = Rect::new(x + add_w + gap, by, close_w.min(inner.right().saturating_sub(x + add_w + gap)), 1);
    let button = |buf: &mut ratatui::buffer::Buffer, rect: Rect, text: &str, style: Style| {
        buf.set_style(rect, style);
        let w = (text.chars().count() as u16).min(rect.width);
        put(buf, rect.x + (rect.width - w) / 2, rect.y, w, text, style);
    };
    // A click always adds the path; ↵ adds only without a selected folder.
    button(buf, add, if dialog.selected.is_some() { " add " } else { " ↵ add " }, accent);
    button(buf, close, " esc close ", Style::new().fg(p.text).bg(p.surface0).add_modifier(Modifier::BOLD));
    app.view.hits.push((add, Hit::AddProjectAdd));
    app.view.hits.push((close, Hit::AddProjectClose));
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
    render::draw_terminal(&pane.term, inner, frame.buffer_mut(), p.surface1, None)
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

/// Columns the board shows side by side when each gets this many cells.
const BOARD_COLUMN_MIN_WIDTH: u16 = 16;

/// The color of a board column (its frame, title and card edges).
fn board_column_color(p: &crate::theme::Palette, column: notmux_core::board::Column) -> ratatui::style::Color {
    use notmux_core::board::Column;
    match column {
        Column::Planned => p.subtext0,
        Column::Queued => p.yellow,
        Column::Running => p.blue,
        Column::Done => p.green,
        Column::Failed => p.red,
        Column::Cancelled => p.overlay0,
    }
}

/// The second line of a board card: worker or planner, and the time.
fn board_card_sub(card: &notmux_core::board::BoardCard) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let who = match (&card.worker_name, &card.created_by) {
        (Some(w), _) => w.clone(),
        (None, Some(_)) => "by orchestrator".into(),
        (None, None) => "by you".into(),
    };
    format!("{who} · {}", card.time_label(now))
}

/// The keys a board card offers, for the detail panel.
fn board_card_keys(card: &notmux_core::board::BoardCard, board: &notmux_core::board::Board) -> String {
    use notmux_core::board::Column;
    let pause = if board.queue_paused(card) { "p resume queue" } else { "p pause queue" };
    let live = card
        .worker_id
        .as_deref()
        .and_then(|w| board.run(w))
        .is_some_and(|r| r.process_state.is_live());
    let mut keys: Vec<&str> = match card.column {
        Column::Planned => vec![
            "e edit",
            "b description",
            if card.on_hold { "H release" } else { "H hold" },
            "J/K move",
            "d delete",
        ],
        Column::Queued => vec!["c cancel", pause],
        Column::Running => vec!["s stop worker", pause],
        Column::Done => vec![],
        Column::Failed | Column::Cancelled => vec!["R retry"],
    };
    if live {
        keys.insert(0, "g go to pane");
    }
    keys.join(" · ")
}

/// A board pane: the project's columns, the selected card's details below.
fn draw_board(app: &mut App, frame: &mut Frame, area: Rect, pane: &PaneRef, focused: bool) {
    use crate::app::board::visible_cards;
    use notmux_core::board::Column;
    use notmux_core::orchestration::{Outcome, RunRole};
    let p = app.palette;
    // On the terminal's background (the theme's main color), as a terminal
    // pane: `panel_bg` is the lighter popup surface in the app theme.
    let board_bg = ratatui::style::Color::Reset;
    frame.render_widget(Block::new().style(Style::new().bg(board_bg)), area);
    if area.width < 8 || area.height < 3 {
        return;
    }
    let Some((project, board)) = app.board_of(pane) else {
        frame.render_widget(Paragraph::new(" no project").style(Style::new().fg(p.overlay0)), area);
        return;
    };
    let error = app.boards.errors.get(&project).cloned();
    let Some(board) = board else {
        let text = error.unwrap_or_else(|| "loading the board…".into());
        frame.render_widget(Paragraph::new(format!(" {text}")).style(Style::new().fg(p.overlay0)), area);
        return;
    };
    let (sel_column, sel_row) = app.boards.cursor.get(pane).copied().unwrap_or((0, 0));
    // A new selection scrolls its column to it; otherwise the wheel's
    // scrolling stays.
    let follow = app.boards.drawn_cursor.insert(pane.clone(), (sel_column, sel_row)) != Some((sel_column, sel_row));
    let width = usize::from(area.width);

    // Header: the orchestrator, its workers as a bar, its starts left.
    let root = board
        .runs
        .iter()
        .rev()
        .find(|r| r.role == RunRole::Root && r.process_state.is_live());
    let header_line = match (&error, root) {
        (Some(e), _) => Line::from(Span::styled(truncate(&format!(" {e}"), width), Style::new().fg(p.red))),
        (None, Some(root)) => {
            let budget = root.budget.clone().unwrap_or_default();
            let max = budget.max_live_workers.max(1);
            let filled = (budget.live_workers.min(max) * 8).div_ceil(max) as usize;
            let mut spans = vec![
                Span::styled(" ● ", Style::new().fg(p.green)),
                Span::styled(root.name.clone(), Style::new().fg(p.text).add_modifier(Modifier::BOLD)),
                Span::styled(
                    format!("  {}/{} workers ", budget.live_workers, budget.max_live_workers),
                    Style::new().fg(p.subtext0),
                ),
                Span::styled("▰".repeat(filled), Style::new().fg(p.blue)),
                Span::styled("▱".repeat(8 - filled.min(8)), Style::new().fg(p.surface1)),
            ];
            // Only a root started with `--budget` has a limit of starts.
            if let Some(left) = budget.remaining_starts {
                spans.push(Span::styled(format!("  {left} starts left"), Style::new().fg(p.subtext0)));
            }
            Line::from(spans)
        }
        (None, None) => Line::from(vec![
            Span::styled(" ○ ", Style::new().fg(p.overlay0)),
            Span::styled("no orchestrator running", Style::new().fg(p.overlay0)),
        ]),
    };
    frame.render_widget(Paragraph::new(header_line), Rect::new(area.x, area.y, area.width, 1));

    // Below the columns: the selected card in detail (a third of the
    // height), or the whole pane once Enter opened it.
    let full_detail = app.boards.detail_open.contains(pane);
    let body_height = area.height.saturating_sub(1);
    let detail_height = if full_detail {
        body_height
    } else if area.height >= 16 {
        (area.height / 3).min(11)
    } else {
        0
    };
    let columns_area = Rect::new(area.x, area.y + 1, area.width, body_height.saturating_sub(detail_height));
    let all = Column::ALL.len() as u16;
    let shown: Vec<usize> = if columns_area.width >= all * BOARD_COLUMN_MIN_WIDTH {
        (0..Column::ALL.len()).collect()
    } else {
        vec![sel_column]
    };
    let col_width = columns_area.width / shown.len().max(1) as u16;
    if columns_area.height >= 4 {
        for (slot, &column) in shown.iter().enumerate() {
            let x = columns_area.x + slot as u16 * col_width;
            let w = if slot + 1 == shown.len() {
                columns_area.right() - x
            } else {
                col_width
            };
            let Some(kind) = Column::ALL.get(column).copied() else {
                continue;
            };
            let color = board_column_color(&p, kind);
            let total = board.column(kind).count();
            let (cards, hidden) = visible_cards(&board, column, app.boards.is_expanded(&project, column));
            let active = column == sel_column && focused;
            let block = Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::new().fg(if active { color } else { p.surface1 }));
            let rect = Rect::new(x, columns_area.y, w, columns_area.height);
            let inner = block.inner(rect);
            frame.render_widget(block, rect);
            app.view.hits.push((rect, Hit::BoardColumn(pane.clone(), column)));
            // The app's column head: a dot in the column's color (the
            // spinner while workers run), the name, the count on the right,
            // `+` on the planned column; a rule below.
            let marker = if kind == Column::Running && total > 0 {
                crate::theme::spinner_frame()
            } else {
                "●"
            };
            let single = shown.len() == 1;
            let mut left = vec![];
            if single {
                left.push(Span::styled("‹ ", Style::new().fg(p.overlay1)));
            }
            left.push(Span::styled(format!("{marker} "), Style::new().fg(color)));
            left.push(Span::styled(
                kind.title().to_string(),
                Style::new().fg(p.text).add_modifier(Modifier::BOLD),
            ));
            let mut right = vec![Span::styled(total.to_string(), Style::new().fg(color).add_modifier(Modifier::BOLD))];
            let plus = kind == Column::Planned;
            if plus {
                right.push(Span::styled(" +", Style::new().fg(p.text).add_modifier(Modifier::BOLD)));
            }
            if single {
                right.push(Span::styled(" ›", Style::new().fg(p.overlay1)));
            }
            let width_of = |spans: &[Span]| spans.iter().map(|s| s.content.chars().count()).sum::<usize>();
            let gap = usize::from(inner.width).saturating_sub(width_of(&left) + width_of(&right));
            let mut head = left;
            head.push(Span::raw(" ".repeat(gap)));
            head.extend(right);
            if inner.height > 0 {
                frame.render_widget(
                    Paragraph::new(crate::tokens::fit(head, usize::from(inner.width))),
                    Rect::new(inner.x, inner.y, inner.width, 1),
                );
                if plus && inner.width > 2 {
                    let at = inner.right() - 1 - u16::from(single) * 2;
                    app.view.hits.push((Rect::new(at, inner.y, 1, 1), Hit::BoardPlan(pane.clone())));
                }
            }
            if inner.height > 1 {
                frame.render_widget(
                    Paragraph::new("─".repeat(usize::from(inner.width))).style(Style::new().fg(p.surface1)),
                    Rect::new(inner.x, inner.y + 1, inner.width, 1),
                );
            }
            let inner = Rect::new(inner.x, inner.y + 2, inner.width, inner.height.saturating_sub(2));
            if cards.is_empty() {
                let empty = match kind {
                    Column::Planned => "n plans a ticket",
                    Column::Queued => "no queued work",
                    Column::Running => "no worker busy",
                    Column::Done => "nothing done",
                    Column::Failed => "nothing failed",
                    Column::Cancelled => "nothing cancelled",
                };
                frame.render_widget(
                    Paragraph::new(truncate(empty, usize::from(inner.width))).style(Style::new().fg(p.overlay0)),
                    Rect::new(inner.x, inner.y, inner.width, 1.min(inner.height)),
                );
                continue;
            }
            // Cards: two lines each, scrolled by the wheel and to a newly
            // selected card; the last line tells how many cards are folded
            // away.
            let more_line = u16::from(hidden > 0);
            let rows_room = usize::from(inner.height.saturating_sub(more_line) / 2).max(1);
            let key = (pane.clone(), column);
            let first = crate::app::board::first_shown(
                app.boards.scroll.get(&key).copied().unwrap_or(0),
                cards.len(),
                rows_room,
                (column == sel_column).then_some(sel_row),
                follow,
            );
            app.boards.scroll.insert(key, first);
            let text_width = usize::from(inner.width.saturating_sub(2));
            for (i, card) in cards.iter().enumerate().skip(first).take(rows_room) {
                let y = inner.y + ((i - first) * 2) as u16;
                if y >= inner.bottom() {
                    break;
                }
                let selected = column == sel_column && i == sel_row;
                let bg = match (selected, focused) {
                    (true, true) => p.selection_bg,
                    (true, false) => p.surface0,
                    _ => board_bg,
                };
                let edge = Span::styled("▌ ", Style::new().fg(color));
                let mut title = vec![edge.clone()];
                if card.on_hold {
                    title.push(Span::styled("‖ ", Style::new().fg(p.overlay1)));
                }
                title.push(Span::styled(
                    truncate(&card.title, text_width.saturating_sub(if card.on_hold { 2 } else { 0 })),
                    Style::new()
                        .fg(if card.on_hold { p.overlay1 } else { p.text })
                        .add_modifier(if selected { Modifier::BOLD } else { Modifier::empty() }),
                ));
                let mut sub = vec![edge];
                if board.queue_paused(card) && matches!(kind, Column::Queued | Column::Running) {
                    sub.push(Span::styled("paused ", Style::new().fg(p.yellow)));
                }
                if card.on_hold {
                    sub.push(Span::styled("on hold ", Style::new().fg(p.overlay1)));
                }
                let used: usize = sub.iter().skip(1).map(|s| s.content.chars().count()).sum();
                sub.push(Span::styled(
                    truncate(&board_card_sub(card), text_width.saturating_sub(used)),
                    Style::new().fg(p.overlay0),
                ));
                let card_rect = Rect::new(inner.x, y, inner.width, 2.min(inner.bottom() - y));
                frame.render_widget(
                    Paragraph::new(vec![Line::from(title), Line::from(sub)]).style(Style::new().bg(bg)),
                    card_rect,
                );
                app.view.hits.push((card_rect, Hit::BoardCard(pane.clone(), column, i)));
            }
            if hidden > 0 && inner.height > 0 {
                frame.render_widget(
                    Paragraph::new(truncate(&format!(" +{hidden} more · a shows all"), usize::from(inner.width)))
                        .style(Style::new().fg(p.overlay0)),
                    Rect::new(inner.x, inner.bottom() - 1, inner.width, 1),
                );
            }
        }
    }
    if detail_height == 0 {
        return;
    }

    // The detail of the selected card, or the keys when nothing is selected.
    let detail = Rect::new(area.x, area.bottom() - detail_height, area.width, detail_height);
    let (cards, _) = visible_cards(&board, sel_column, app.boards.is_expanded(&project, sel_column));
    let card = cards.get(sel_row).copied();
    let color = card.map_or(p.surface1, |c| board_column_color(&p, c.column));
    let block = Block::new()
        .borders(Borders::TOP)
        .border_style(Style::new().fg(color))
        .title(Span::styled(
            card.map_or(String::from(" keys "), |c| format!(" {} ", c.column.title())),
            Style::new().fg(color).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(detail);
    frame.render_widget(block, detail);
    let iw = usize::from(inner.width);
    let mut lines: Vec<Line> = Vec::new();
    match card {
        Some(card) => {
            lines.push(Line::from(Span::styled(
                truncate(&format!(" {}", card.title), iw),
                Style::new().fg(p.text).add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                truncate(&format!(" {}", board_card_sub(card)), iw),
                Style::new().fg(p.overlay0),
            )));
            let keys = board_card_keys(card, &board);
            if !keys.is_empty() {
                lines.push(Line::from(Span::styled(truncate(&format!(" {keys}"), iw), Style::new().fg(p.accent))));
            }
            if !card.body.is_empty() && card.body != card.title {
                lines.push(Line::from(Span::styled(" TASK", Style::new().fg(p.overlay1).add_modifier(Modifier::BOLD))));
                for line in card.body.lines() {
                    lines.push(Line::from(Span::styled(truncate(&format!(" {line}"), iw), Style::new().fg(p.subtext0))));
                }
            }
            if let Some(result) = &card.result {
                let (label, label_color) = match card.column {
                    Column::Cancelled => (" CANCELLED", p.overlay1),
                    _ if result.outcome == Outcome::Succeeded => (" RESULT", p.green),
                    _ => (" FAILED", p.red),
                };
                lines.push(Line::from(Span::styled(label, Style::new().fg(label_color).add_modifier(Modifier::BOLD))));
                for line in result.body.lines() {
                    lines.push(Line::from(Span::styled(truncate(&format!(" {line}"), iw), Style::new().fg(p.subtext0))));
                }
            }
            if !full_detail && lines.len() > usize::from(inner.height) {
                lines.truncate(usize::from(inner.height).saturating_sub(1));
                lines.push(Line::from(Span::styled(" … Enter shows all", Style::new().fg(p.overlay0))));
            }
        }
        None => lines.push(Line::from(Span::styled(
            truncate(" n new ticket · ←→↑↓ select · Enter details · r reload · right click: menu", iw),
            Style::new().fg(p.overlay0),
        ))),
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_wrap_between_words() {
        assert_eq!(
            wrap_words("Start a terminal to begin working.", 16),
            vec!["Start a terminal", "to begin", "working."]
        );
        assert_eq!(wrap_words("one", 10), vec!["one"]);
        // A word longer than the line gets a line of its own.
        assert_eq!(wrap_words("a verylongword b", 4), vec!["a", "verylongword", "b"]);
        assert!(wrap_words("   ", 10).is_empty());
    }

    #[test]
    fn a_hidden_cursor_rests_in_the_focused_pane() {
        let area = Rect::new(0, 0, 80, 24);
        let pane = Position::new(10, 5);
        let last = Position::new(3, 2);
        assert_eq!(hidden_cursor_position(Some(pane), Some(last), area), pane);
        assert_eq!(hidden_cursor_position(None, Some(last), area), last);
        assert_eq!(hidden_cursor_position(None, None, area), Position::new(79, 23));
        // A position from a larger frame stays on screen.
        assert_eq!(hidden_cursor_position(None, Some(Position::new(90, 30)), area), Position::new(79, 23));
    }

    #[test]
    fn badges_shorten_and_never_show_a_fragment() {
        use crate::theme::AgentStatus;
        assert_eq!(badge_label(AgentStatus::Done, 20), Some(" Turn Complete "));
        assert_eq!(badge_label(AgentStatus::Done, 10), Some("Complete"));
        assert_eq!(badge_label(AgentStatus::Done, 7), None);
        assert_eq!(badge_label(AgentStatus::Blocked, 13), Some(" Needs input "));
        assert_eq!(badge_label(AgentStatus::Blocked, 5), Some("Input"));
        assert_eq!(badge_label(AgentStatus::Working, 40), None);
        let p = crate::theme::Palette::default();
        assert_eq!(badge_style(AgentStatus::Blocked, &p).bg, Some(p.red));
        assert_eq!(badge_style(AgentStatus::Done, &p).bg, Some(p.yellow));
    }

    #[test]
    fn truncation_marks_cut_text() {
        assert_eq!(truncate("workspace", 5), "work…");
        assert_eq!(truncate("ws", 5), "ws");
        assert_eq!(truncate("ws", 0), "");
    }
}
