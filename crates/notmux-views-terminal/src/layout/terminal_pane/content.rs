//! Terminal content component.

use crate::elements::terminal_element::{LinkKind, SearchMatch, TerminalElement};
use crate::layout::navigation::register_pane_bounds;
use crate::terminal_view_settings;
use gpui::*;
use std::sync::Arc;
use std::time::{Duration, Instant};
use notmux_files::theme::theme;
use notmux_terminal::terminal::Terminal;
use notmux_ui::color_utils::tint_color;
use notmux_workspace::state::Workspace;

use super::scrollbar::Scrollbar;
use super::url_detector::UrlDetector;

/// The GPUI cursor for a CSS cursor name (OSC 22), by the CSS values GPUI
/// documents for each `CursorStyle`; unknown names give the arrow.
fn css_cursor(name: &str) -> CursorStyle {
    match name {
        "text" => CursorStyle::IBeam,
        "vertical-text" => CursorStyle::IBeamCursorForVerticalLayout,
        "crosshair" => CursorStyle::Crosshair,
        "grabbing" => CursorStyle::ClosedHand,
        "grab" => CursorStyle::OpenHand,
        "pointer" => CursorStyle::PointingHand,
        "w-resize" => CursorStyle::ResizeLeft,
        "e-resize" => CursorStyle::ResizeRight,
        "ew-resize" => CursorStyle::ResizeLeftRight,
        "n-resize" => CursorStyle::ResizeUp,
        "s-resize" => CursorStyle::ResizeDown,
        "ns-resize" => CursorStyle::ResizeUpDown,
        "nesw-resize" => CursorStyle::ResizeUpLeftDownRight,
        "nwse-resize" => CursorStyle::ResizeUpRightDownLeft,
        "col-resize" => CursorStyle::ResizeColumn,
        "row-resize" => CursorStyle::ResizeRow,
        "not-allowed" => CursorStyle::OperationNotAllowed,
        "alias" => CursorStyle::DragLink,
        "copy" => CursorStyle::DragCopy,
        "context-menu" => CursorStyle::ContextualMenu,
        _ => CursorStyle::Arrow,
    }
}

/// Events emitted by terminal content.
pub enum TerminalContentEvent {
    RequestContextMenu {
        position: Point<Pixels>,
        has_selection: bool,
        link_url: Option<String>,
    },
}

/// Terminal content view handling display and mouse interactions.
pub struct TerminalContent {
    terminal: Option<Arc<Terminal>>,
    focus_handle: FocusHandle,
    url_detector: UrlDetector,
    scrollbar: Entity<Scrollbar>,
    is_selecting: bool,
    selection_drag_position: Option<Point<Pixels>>,
    selection_autoscroll_active: bool,
    element_bounds: Option<Bounds<Pixels>>,
    last_click: Option<(Instant, usize, i32)>,
    click_count: u8,
    cursor_visible: bool,
    search_matches: Arc<Vec<SearchMatch>>,
    search_current_index: Option<usize>,
    project_id: String,
    layout_path: Vec<usize>,
    workspace: Entity<Workspace>,
    scroll_accumulator: f32,
    mouse_down_cell: Option<(usize, i32)>,
    forwarded_button: Option<(u8, u8)>,
    /// The cell of the last motion sent in mode 1003 (one report per cell).
    last_motion_cell: Option<(usize, i32)>,
}

impl TerminalContent {
    pub fn new(
        focus_handle: FocusHandle,
        project_id: String,
        layout_path: Vec<usize>,
        workspace: Entity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let scrollbar = cx.new(Scrollbar::new);

        Self {
            terminal: None,
            focus_handle,
            url_detector: UrlDetector::new(),
            scrollbar,
            is_selecting: false,
            selection_drag_position: None,
            selection_autoscroll_active: false,
            element_bounds: None,
            last_click: None,
            click_count: 0,
            cursor_visible: true,
            search_matches: Arc::new(Vec::new()),
            search_current_index: None,
            project_id,
            layout_path,
            workspace,
            scroll_accumulator: 0.0,
            mouse_down_cell: None,
            forwarded_button: None,
            last_motion_cell: None,
        }
    }

    fn mouse_modifier_bits(m: &Modifiers) -> u8 {
        let mut bits = 0u8;
        if m.shift {
            bits |= 4;
        }
        if m.alt {
            bits |= 8;
        }
        if m.control {
            bits |= 16;
        }
        bits
    }

    pub fn set_terminal(&mut self, terminal: Option<Arc<Terminal>>, cx: &mut Context<Self>) {
        self.terminal = terminal.clone();
        self.scrollbar.update(cx, |scrollbar, _| {
            scrollbar.set_terminal(terminal);
        });
    }

    pub fn set_cursor_visible(&mut self, visible: bool) {
        self.cursor_visible = visible;
    }

    pub fn set_search_highlights(
        &mut self,
        matches: Arc<Vec<SearchMatch>>,
        current_index: Option<usize>,
    ) {
        self.search_matches = matches;
        self.search_current_index = current_index;
    }

    pub fn mark_scroll_activity(&mut self, cx: &mut Context<Self>) {
        self.scrollbar.update(cx, |scrollbar, _| {
            scrollbar.mark_activity();
        });
    }

    pub fn handle_scroll(&mut self, delta: f32, position: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(ref terminal) = self.terminal {
            let (cell_width, cell_height) = terminal.cell_dimensions();

            if terminal.is_mouse_mode() && !self.is_selecting {
                self.scroll_accumulator += delta;
                let lines = (self.scroll_accumulator / cell_height) as i32;
                if lines != 0 {
                    self.scroll_accumulator -= lines as f32 * cell_height;
                    let (col, row) = self.pixel_to_cell_raw(position, cell_width, cell_height);
                    let button = if lines > 0 { 64u8 } else { 65u8 };
                    terminal.send_mouse_scroll(button, col, row, lines.unsigned_abs() as usize);
                }
            } else {
                self.scroll_accumulator += delta;
                let lines = (self.scroll_accumulator / cell_height) as i32;
                if lines != 0 {
                    self.scroll_accumulator -= lines as f32 * cell_height;
                    terminal.scroll(lines);
                    if self.is_selecting && let Some((col, row, side)) = self.pixel_to_cell(position) {
                        self.selection_drag_position = Some(position);
                        terminal.update_selection(col, row, side);
                    }
                }
            }
            self.mark_scroll_activity(cx);
            cx.notify();
        }
    }

    pub fn update_scrollbar_drag(&mut self, y: f32, cx: &mut Context<Self>) {
        if let Some(bounds) = self.element_bounds {
            let content_height = f32::from(bounds.size.height);
            self.scrollbar.update(cx, |scrollbar, cx| {
                scrollbar.update_drag(y, content_height, cx);
            });
        }
    }

    pub fn end_scrollbar_drag(&mut self, cx: &mut Context<Self>) {
        self.scrollbar.update(cx, |scrollbar, cx| {
            scrollbar.end_drag(cx);
        });
    }

    const TERMINAL_PADDING: f32 = 4.0;
    const SELECTION_AUTOSCROLL_INTERVAL_MS: u64 = 60;
    const SELECTION_AUTOSCROLL_MAX_LINES: i32 = 3;

    fn cell_from_position(
        pos: Point<Pixels>,
        bounds: Bounds<Pixels>,
        cell_width: f32,
        cell_height: f32,
        cols: u16,
        rows: u16,
    ) -> (usize, i32, alacritty_terminal::index::Side) {
        let x = (f32::from(pos.x) - f32::from(bounds.origin.x) - Self::TERMINAL_PADDING).max(0.0);
        let y = (f32::from(pos.y) - f32::from(bounds.origin.y) - Self::TERMINAL_PADDING).max(0.0);

        let col_exact = x / cell_width;
        let col = col_exact.floor() as usize;
        let row = (y / cell_height).floor() as i32;

        let col = col.min(cols.saturating_sub(1) as usize);
        let row = row.min(rows.saturating_sub(1) as i32);

        let side = if col_exact.fract() < 0.5 {
            alacritty_terminal::index::Side::Left
        } else {
            alacritty_terminal::index::Side::Right
        };

        (col, row, side)
    }

    fn autoscroll_delta_for_y(
        y: f32,
        top: f32,
        bottom: f32,
        cell_height: f32,
    ) -> Option<i32> {
        // Start inside the pane so the window edge needn't be crossed.
        let edge = (cell_height * 0.5).min((bottom - top) * 0.5);
        let lines = if y <= top + edge {
            ((top - y).max(0.0).powf(1.1) / cell_height).ceil().max(1.0) as i32
        } else if y >= bottom - edge {
            -((y - bottom).max(0.0).powf(1.1) / cell_height).ceil().max(1.0) as i32
        } else {
            return None;
        };

        Some(lines.clamp(
            -Self::SELECTION_AUTOSCROLL_MAX_LINES,
            Self::SELECTION_AUTOSCROLL_MAX_LINES,
        ))
    }

    fn pixel_to_cell(
        &self,
        pos: Point<Pixels>,
    ) -> Option<(usize, i32, alacritty_terminal::index::Side)> {
        let bounds = self.element_bounds?;
        let terminal = self.terminal.as_ref()?;
        let (cell_width, cell_height) = terminal.cell_dimensions();
        let size = terminal.resize_state.lock().size;

        Some(Self::cell_from_position(
            pos,
            bounds,
            cell_width,
            cell_height,
            size.cols,
            size.rows,
        ))
    }

    fn selection_autoscroll_delta(&self, position: Point<Pixels>) -> Option<i32> {
        let bounds = self.element_bounds?;
        let terminal = self.terminal.as_ref()?;
        if terminal.is_alt_screen() {
            return None;
        }

        let (_, cell_height) = terminal.cell_dimensions();
        let top = f32::from(bounds.origin.y) + Self::TERMINAL_PADDING;
        let bottom = f32::from(bounds.origin.y + bounds.size.height) - Self::TERMINAL_PADDING;
        let delta = Self::autoscroll_delta_for_y(f32::from(position.y), top, bottom, cell_height)?;
        let (total, visible, offset) = terminal.scroll_info();
        let delta = delta.clamp(-offset, (total - visible) as i32 - offset);
        (delta != 0).then_some(delta)
    }

    fn clear_selection_drag_state(&mut self) {
        self.selection_drag_position = None;
        // Only the timer clears its active flag, even across a quick re-click.
    }

    fn start_selection_autoscroll_loop(&mut self, cx: &mut Context<Self>) {
        if self.selection_autoscroll_active {
            return;
        }

        self.selection_autoscroll_active = true;
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                smol::Timer::after(Duration::from_millis(
                    Self::SELECTION_AUTOSCROLL_INTERVAL_MS,
                ))
                .await;

                let keep_running = this
                    .update(cx, |this, cx| {
                        this.selection_autoscroll_active = this.selection_autoscroll_tick(cx);
                        this.selection_autoscroll_active
                    })
                    .unwrap_or(false);
                if !keep_running {
                    break;
                }
            }
        })
        .detach();
    }

    fn selection_autoscroll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.is_selecting {
            self.clear_selection_drag_state();
            return false;
        }

        let Some(position) = self.selection_drag_position else {
            return false;
        };

        let Some(ref terminal) = self.terminal else {
            self.clear_selection_drag_state();
            return false;
        };

        let Some(delta) = self.selection_autoscroll_delta(position) else {
            return false;
        };

        terminal.scroll(delta);

        if let Some((col, row, side)) = self.pixel_to_cell(position) {
            terminal.update_selection(col, row, side);
        }

        self.mark_scroll_activity(cx);
        cx.notify();
        true
    }

    fn pixel_to_cell_raw(
        &self,
        pos: Point<Pixels>,
        cell_width: f32,
        cell_height: f32,
    ) -> (usize, usize) {
        if let Some(bounds) = self.element_bounds {
            let x = (f32::from(pos.x) - f32::from(bounds.origin.x)).max(0.0);
            let y = (f32::from(pos.y) - f32::from(bounds.origin.y)).max(0.0);
            ((x / cell_width) as usize, (y / cell_height) as usize)
        } else {
            (0, 0)
        }
    }

    fn handle_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);

        // An explicit click on the pane dismisses its pending notification /
        // needs-input badge — the user is now looking at this agent. (Passive
        // render-time focus can't do this: it would clear the badge in the same
        // frame the agent sets it.)
        if let Some(ref terminal) = self.terminal {
            let before = terminal.agent_state();
            terminal.clear_notification();
            // `done` → `idle` is a lifecycle change the sidebar rollup and
            // remote clients need to hear about (blocked stays: looking at a
            // prompt does not answer it — typing does, see `handle_key_down`).
            if before != terminal.agent_state() {
                self.workspace.update(cx, |_ws, cx| cx.notify());
            }
        }

        if let Some(ref terminal) = self.terminal
            && let Some((col, row, side)) = self.pixel_to_cell(event.position)
        {
            self.mouse_down_cell = Some((col, row));

            if (event.modifiers.platform || event.modifiers.control)
                && let Some(url_match) = self.url_detector.find_at(col, row)
            {
                match &url_match.kind {
                    LinkKind::Url => {
                        UrlDetector::open_url(&url_match.url);
                    }
                    LinkKind::FilePath { line, col } => {
                        let file_opener = terminal_view_settings(cx).file_opener.clone();
                        UrlDetector::open_file(&url_match.url, *line, *col, &file_opener);
                    }
                }
                self.mouse_down_cell = None;
                return;
            }

            if terminal.is_mouse_mode() && !event.modifiers.shift {
                let mods = Self::mouse_modifier_bits(&event.modifiers);
                let button: u8 = 0; // left
                terminal.send_mouse_button(button, true, col, row as usize, mods);
                self.forwarded_button = Some((button, mods));
                self.mouse_down_cell = None;
                self.is_selecting = false;
                self.clear_selection_drag_state();
                return;
            }

            let now = Instant::now();

            let click_count = if let Some((last_time, last_col, last_row)) = self.last_click {
                let elapsed = now.duration_since(last_time).as_millis();
                let same_position =
                    (col as i32 - last_col as i32).abs() <= 1 && (row - last_row).abs() <= 0;
                if elapsed < 400 && same_position {
                    if self.click_count >= 3 {
                        1
                    } else {
                        self.click_count + 1
                    }
                } else {
                    1
                }
            } else {
                1
            };

            self.last_click = Some((now, col, row));
            self.click_count = click_count;

            terminal.clear_selection();

            match click_count {
                2 => {
                    terminal.start_word_selection(col, row);
                    self.is_selecting = false;
                }
                3 => {
                    terminal.start_line_selection(col, row);
                    self.is_selecting = false;
                }
                _ => {
                    terminal.start_selection(col, row, side);
                    self.is_selecting = true;
                    self.selection_drag_position = None;
                }
            }
            cx.notify();
        }
    }

    fn handle_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if let Some((col, row, _side)) = self.pixel_to_cell(event.position) {
            if self.url_detector.update_hover(col, row) {
                cx.notify();
            }
        } else if self.url_detector.clear_hover() {
            cx.notify();
        }

        if let Some((button, mods)) = self.forwarded_button {
            if let Some(ref terminal) = self.terminal
                && terminal.supports_mouse_drag()
                && let Some((col, row, _side)) = self.pixel_to_cell(event.position)
            {
                terminal.send_mouse_drag(button, col, row as usize, mods);
            }
            return;
        }

        // Mode 1003: the program sees the pointer move without a button too
        // (a TUI shows hover and asks for pointer shapes with OSC 22).
        if !self.is_selecting
            && event.pressed_button.is_none()
            && let Some(ref terminal) = self.terminal
            && terminal.supports_mouse_motion()
            && let Some((col, row, _side)) = self.pixel_to_cell(event.position)
            && row >= 0
            && self.last_motion_cell != Some((col, row))
        {
            self.last_motion_cell = Some((col, row));
            let m = &event.modifiers;
            let mods = (if m.shift { 4 } else { 0 }) | (if m.alt { 8 } else { 0 }) | (if m.control { 16 } else { 0 });
            terminal.send_mouse_motion(col, row as usize, mods);
        }

        if self.is_selecting {
            if event.pressed_button != Some(MouseButton::Left) {
                if let Some(ref terminal) = self.terminal {
                    terminal.end_selection();
                    if !terminal.has_selection()
                        || terminal
                            .get_selected_text()
                            .map(|s| s.is_empty())
                            .unwrap_or(true)
                    {
                        terminal.clear_selection();
                    }
                }
                self.is_selecting = false;
                self.clear_selection_drag_state();
                cx.notify();
                return;
            }

            self.selection_drag_position = Some(event.position);

            if let Some(ref terminal) = self.terminal
                && let Some((col, row, side)) = self.pixel_to_cell(event.position)
            {
                terminal.update_selection(col, row, side);
                if self.selection_autoscroll_delta(event.position).is_some() {
                    self.start_selection_autoscroll_loop(cx);
                }
                cx.notify();
            }
        }
    }

    /// The terminal id this content shows.
    fn shown_terminal_id(&self, cx: &App) -> Option<String> {
        self.workspace
            .read(cx)
            .view_layout(&self.project_id)
            .and_then(|l| l.get_at_path(&self.layout_path))
            .and_then(|n| n.terminal_id().map(str::to_string))
    }

    /// Whether a right click with these modifiers goes to the program: the
    /// pane passes right clicks on, the program reads the mouse, and no
    /// modifier is held.
    fn right_click_to_program(&self, modifiers: &Modifiers, cx: &App) -> bool {
        let plain = !(modifiers.shift || modifiers.control || modifiers.alt || modifiers.platform);
        plain
            && self.terminal.as_ref().is_some_and(|t| t.is_mouse_mode())
            && self
                .shown_terminal_id(cx)
                .is_some_and(|id| self.workspace.read(cx).right_click_to_pane(&id))
    }

    fn handle_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if let Some((button, _)) = self.forwarded_button.take() {
            if let Some(ref terminal) = self.terminal {
                let mods = Self::mouse_modifier_bits(&event.modifiers);
                if let Some((col, row, _side)) = self.pixel_to_cell(event.position) {
                    terminal.send_mouse_button(button, false, col, row as usize, mods);
                }
            }
            self.mouse_down_cell = None;
            return;
        }

        if self.is_selecting
            && let Some(ref terminal) = self.terminal
        {
            terminal.end_selection();
            self.is_selecting = false;

            let empty_selection = !terminal.has_selection()
                || terminal
                    .get_selected_text()
                    .map(|s| s.is_empty())
                    .unwrap_or(true);

            if empty_selection {
                terminal.clear_selection();

                // Click-to-cursor: on a clean single click (no drag), move cursor
                if self.click_count == 1
                    && let Some((col, row)) = self.mouse_down_cell.take()
                    && !terminal.is_mouse_mode()
                    && !terminal.is_alt_screen()
                    && !terminal.has_running_child()
                {
                    terminal.move_cursor_to_click(col, row);
                }
            }
            self.clear_selection_drag_state();
            cx.notify();
        }
        self.mouse_down_cell = None;
    }

    fn register_selection_global_mouse_handlers(
        entity: WeakEntity<Self>,
        window: &mut Window,
    ) {
        window.on_mouse_event({
            let entity = entity.clone();
            move |event: &MouseMoveEvent, phase, _window, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                if let Some(entity) = entity.upgrade() {
                    entity.update(cx, |this, cx| {
                        if this.is_selecting || this.forwarded_button.is_some() {
                            this.handle_mouse_move(event, cx);
                        }
                    });
                }
            }
        });

        window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
            if phase != DispatchPhase::Capture {
                return;
            }
            if let Some(entity) = entity.upgrade() {
                entity.update(cx, |this, cx| {
                    let ours = match event.button {
                        MouseButton::Left => this.is_selecting || this.forwarded_button.is_some(),
                        // A right click passed to the program.
                        MouseButton::Right => matches!(this.forwarded_button, Some((2, _))),
                        _ => false,
                    };
                    if ours {
                        this.handle_mouse_up(event, cx);
                    }
                });
            }
        });
    }
}

impl Render for TerminalContent {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let base_bg = if self.focus_handle.is_focused(window) {
            t.term_background
        } else {
            t.term_background_unfocused
        };

        let settings = crate::terminal_view_settings(cx);
        let bg_tint = if settings.color_tinted_background {
            let ws = self.workspace.read(cx);
            ws.project(&self.project_id).and_then(|p| {
                let color = ws.effective_folder_color(p);
                if color != notmux_core::theme::FolderColor::Default {
                    Some(t.get_folder_color(color))
                } else {
                    None
                }
            })
        } else {
            None
        };
        let term_bg = match bg_tint {
            Some(tint) => tint_color(base_bg, tint, 0.025),
            None => base_bg,
        };

        self.url_detector.update_matches(&self.terminal);

        let Some(ref terminal) = self.terminal else {
            return div()
                .flex_1()
                .min_h(px(200.0))
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(t.text_muted))
                .child("Creating terminal...")
                .into_any_element();
        };

        let terminal_clone = terminal.clone();
        let focus_handle = self.focus_handle.clone();
        let zoom_level = self
            .workspace
            .read(cx)
            .get_terminal_zoom(&self.project_id, &self.layout_path);

        let element_bounds_setter = {
            let entity = cx.entity().downgrade();
            let project_id = self.project_id.clone();
            let layout_path = self.layout_path.clone();
            let fh = self.focus_handle.clone();
            move |bounds: Bounds<Pixels>, _window: &mut Window, cx: &mut App| {
                register_pane_bounds(
                    project_id.clone(),
                    layout_path.clone(),
                    bounds,
                    Some(fh.clone()),
                );

                if let Some(entity) = entity.upgrade() {
                    entity.update(cx, |this, _| {
                        this.element_bounds = Some(bounds);
                    });
                }
            }
        };

        let render_settings = crate::terminal_view_settings(cx);
        let register_global_mouse_handlers = self.is_selecting || self.forwarded_button.is_some();
        let global_mouse_entity = cx.entity().downgrade();

        div()
            .id("terminal-content")
            .size_full()
            .min_h_0()
            .relative()
            .bg(rgb(t.bg_primary))
            // The shape the program asked for (OSC 22), else the arrow.
            .cursor(terminal.mouse_pointer().as_deref().map_or(CursorStyle::Arrow, css_cursor))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.scrollbar.read(cx).is_dragging() {
                        this.end_scrollbar_drag(cx);
                        return;
                    }
                    this.handle_mouse_down(event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if this.scrollbar.read(cx).is_dragging() {
                    this.update_scrollbar_drag(f32::from(event.position.y), cx);
                    return;
                }
                this.handle_mouse_move(event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, _window, cx| {
                    if this.scrollbar.read(cx).is_dragging() {
                        this.end_scrollbar_drag(cx);
                        return;
                    }
                    this.handle_mouse_up(event, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _window, cx| {
                if event.modifiers.shift && !this.is_selecting {
                    return;
                }
                let delta = event.delta.pixel_delta(px(17.0));
                if event.modifiers.control {
                    let current_zoom = this
                        .workspace
                        .read(cx)
                        .get_terminal_zoom(&this.project_id, &this.layout_path);
                    let zoom_delta = if f32::from(delta.y) > 0.0 { 0.1 } else { -0.1 };
                    let new_zoom = (current_zoom + zoom_delta).clamp(0.5, 3.0);
                    let project_id = this.project_id.clone();
                    let layout_path = this.layout_path.clone();
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.set_terminal_zoom(&project_id, &layout_path, new_zoom, cx);
                    });
                } else {
                    this.handle_scroll(f32::from(delta.y), event.position, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                    // "Send right-clicks to pane": a program reading the
                    // mouse gets a plain right click (a modifier still opens
                    // the menu, as in herdr).
                    if this.right_click_to_program(&event.modifiers, cx)
                        && let Some(ref terminal) = this.terminal
                        && let Some((col, row, _side)) = this.pixel_to_cell(event.position)
                    {
                        let button: u8 = 2; // right
                        terminal.send_mouse_button(button, true, col, row as usize, 0);
                        this.forwarded_button = Some((button, 0));
                        this.mouse_down_cell = None;
                        cx.notify();
                        return;
                    }
                    let has_selection = this
                        .terminal
                        .as_ref()
                        .map(|t| t.has_selection())
                        .unwrap_or(false);
                    let link_url =
                        this.pixel_to_cell(event.position)
                            .and_then(|(col, row, _side)| {
                                this.url_detector
                                    .find_at(col, row)
                                    .filter(|m| m.kind == LinkKind::Url)
                                    .map(|m| m.url)
                            });
                    cx.emit(TerminalContentEvent::RequestContextMenu {
                        position: event.position,
                        has_selection,
                        link_url,
                    });
                }),
            )
            .child(
                canvas(element_bounds_setter, move |_, _, window, _| {
                    if register_global_mouse_handlers {
                        TerminalContent::register_selection_global_mouse_handlers(
                            global_mouse_entity.clone(),
                            window,
                        );
                    }
                })
                .absolute()
                .size_full(),
            )
            .child(
                div().size_full().p(px(4.0)).bg(rgb(term_bg)).child(
                    TerminalElement::new(terminal_clone, focus_handle)
                        .with_zoom(zoom_level)
                        .with_bg_tint(bg_tint)
                        .with_search(self.search_matches.clone(), self.search_current_index)
                        .with_urls(
                            self.url_detector.matches_arc(),
                            self.url_detector.hovered_group(),
                        )
                        .with_cursor_visible(self.cursor_visible)
                        .with_cursor_style(render_settings.cursor_style),
                ),
            )
            .child(self.scrollbar.clone())
            .into_any_element()
    }
}

impl EventEmitter<TerminalContentEvent> for TerminalContent {}

#[cfg(test)]
mod tests {
    use super::TerminalContent;
    use alacritty_terminal::index::Side;
    use gpui::{Bounds, point, px, size};

    #[test]
    fn autoscroll_delta_is_none_inside_bounds() {
        assert_eq!(
            TerminalContent::autoscroll_delta_for_y(50.0, 10.0, 100.0, 16.0),
            None
        );
    }

    #[test]
    fn autoscroll_starts_inside_the_visible_edges() {
        for (y, expected) in [(10.0, 1), (16.0, 1), (94.0, -1), (100.0, -1)] {
            assert_eq!(TerminalContent::autoscroll_delta_for_y(y, 10.0, 100.0, 16.0), Some(expected));
        }
    }

    #[test]
    fn autoscroll_delta_scrolls_up_above_bounds() {
        assert_eq!(
            TerminalContent::autoscroll_delta_for_y(0.0, 10.0, 100.0, 16.0),
            Some(1)
        );
    }

    #[test]
    fn autoscroll_delta_scrolls_down_below_bounds() {
        assert_eq!(
            TerminalContent::autoscroll_delta_for_y(110.0, 10.0, 100.0, 16.0),
            Some(-1)
        );
    }

    #[test]
    fn autoscroll_delta_is_clamped() {
        assert_eq!(
            TerminalContent::autoscroll_delta_for_y(-500.0, 10.0, 100.0, 16.0),
            Some(TerminalContent::SELECTION_AUTOSCROLL_MAX_LINES)
        );
        assert_eq!(
            TerminalContent::autoscroll_delta_for_y(600.0, 10.0, 100.0, 16.0),
            Some(-TerminalContent::SELECTION_AUTOSCROLL_MAX_LINES)
        );
    }

    #[test]
    fn cell_from_position_clamps_above_and_below() {
        let bounds = Bounds::new(point(px(20.0), px(20.0)), size(px(400.0), px(200.0)));

        let above = TerminalContent::cell_from_position(
            point(px(24.0), px(0.0)),
            bounds,
            8.0,
            16.0,
            80,
            10,
        );
        assert_eq!(above, (0, 0, Side::Left));

        let below = TerminalContent::cell_from_position(
            point(px(1000.0), px(1000.0)),
            bounds,
            8.0,
            16.0,
            80,
            10,
        );
        assert_eq!(below, (79, 9, Side::Left));
    }
}
