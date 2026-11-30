//! A terminal a client shows: the surface the server sends (applied from
//! [`ClientEvent::Surface`](super::ClientEvent::Surface)) and the ways to
//! act on the terminal. There is no emulator on this side; the server's
//! is the only one, so every client shows the same screen.
//!
//! The methods carry the names of [`Terminal`](crate::terminal::Terminal)'s,
//! so code that showed a local emulator shows a server's terminal alike.

use super::client::ServerClient;
use super::protocol::{
    CellSide, QueryAnswer, SelectKind, SurfaceFrame, SurfaceUpdate, TermSize, TerminalOp,
    TerminalQuery,
};
use crate::kitty_graphics::Image;
use crate::surface::{MouseMode, Surface, SurfaceGraphics, SurfaceModes};
use crate::terminal::{BufferText, DetectedLink};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

struct State {
    surface: Surface,
    /// Revision of `surface`; 0 before the first one arrived.
    revision: u64,
    /// Kitty images the server sent, by id.
    images: HashMap<u32, Image>,
}

pub struct ShownTerminal {
    terminal_id: String,
    client: Arc<ServerClient>,
    state: Mutex<State>,
    /// Bumped with every applied frame, for redraws.
    generation: AtomicU64,
}

fn clamp_u16(value: usize) -> u16 {
    u16::try_from(value).unwrap_or(u16::MAX)
}

impl ShownTerminal {
    /// A terminal shown through `client`; blank until its first surface
    /// arrives. Subscribing is the caller's business.
    pub fn new(client: Arc<ServerClient>, terminal_id: &str) -> Self {
        Self {
            terminal_id: terminal_id.to_string(),
            client,
            state: Mutex::new(State {
                surface: Surface::default(),
                revision: 0,
                images: HashMap::new(),
            }),
            generation: AtomicU64::new(0),
        }
    }

    pub fn terminal_id(&self) -> &str {
        &self.terminal_id
    }

    /// Apply a frame of this terminal. `false` when a patch does not follow
    /// the surface this side has (a frame went missing): the caller
    /// subscribes again to get the complete surface.
    pub fn apply(&self, frame: SurfaceFrame) -> bool {
        let mut state = self.state.lock();
        match frame.update {
            SurfaceUpdate::Full(surface) => state.surface = surface,
            SurfaceUpdate::Patch(patch) => {
                if state.revision == 0 || frame.revision != state.revision + 1 {
                    return false;
                }
                state.surface.apply(patch);
            }
        }
        state.revision = frame.revision;
        // Images the terminal no longer keeps.
        let kept = std::mem::take(&mut state.surface.graphics.images);
        state.images.retain(|id, _| kept.contains(id));
        state.surface.graphics.images = kept;
        drop(state);
        self.generation.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Keep a Kitty image the server sent.
    pub fn set_image(&self, id: u32, image: Image) {
        self.state.lock().images.insert(id, image);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// The Kitty graphics placed in the terminal and the images they show.
    pub fn with_graphics<R>(&self, f: impl FnOnce(&SurfaceGraphics, &HashMap<u32, Image>) -> R) -> R {
        let state = self.state.lock();
        f(&state.surface.graphics, &state.images)
    }

    /// Ask the server for the complete surface again (after `apply` refused
    /// a patch).
    pub fn resubscribe(&self) {
        if let Err(e) = self.client.subscribe(&self.terminal_id) {
            log::warn!("shown terminal {}: cannot subscribe again: {e:#}", self.terminal_id);
        }
    }

    /// Changes with every new surface.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    pub fn with_surface<R>(&self, f: impl FnOnce(&Surface) -> R) -> R {
        f(&self.state.lock().surface)
    }

    pub fn title(&self) -> Option<String> {
        self.state.lock().surface.title.clone()
    }

    pub fn modes(&self) -> SurfaceModes {
        self.state.lock().surface.modes
    }

    pub fn is_app_cursor_mode(&self) -> bool {
        self.modes().app_cursor
    }

    pub fn is_alt_screen(&self) -> bool {
        self.modes().alt_screen
    }

    pub fn bracketed_paste(&self) -> bool {
        self.modes().bracketed_paste
    }

    /// The program asked for mouse reports.
    pub fn is_mouse_mode(&self) -> bool {
        self.modes().mouse != MouseMode::Off
    }

    /// The program wants motion with a button held (1002) or every motion
    /// (1003).
    pub fn supports_mouse_drag(&self) -> bool {
        matches!(self.modes().mouse, MouseMode::Drag | MouseMode::Motion)
    }

    pub fn supports_mouse_motion(&self) -> bool {
        self.modes().mouse == MouseMode::Motion
    }

    /// Columns and rows of the surface.
    pub fn size(&self) -> (u16, u16) {
        let state = self.state.lock();
        (state.surface.cols, state.surface.rows)
    }

    /// Rows scrolled back from the bottom.
    pub fn display_offset(&self) -> usize {
        self.state.lock().surface.scroll.offset as usize
    }

    /// `(total rows, visible rows, scroll offset)`, for scrollbars.
    pub fn scroll_info(&self) -> (usize, usize, i32) {
        let state = self.state.lock();
        let surface = &state.surface;
        let visible = usize::from(surface.rows);
        (
            visible + surface.scroll.history as usize,
            visible,
            i32::try_from(surface.scroll.offset).unwrap_or(i32::MAX),
        )
    }

    // Input.

    /// Bytes as typed (keys the client encoded for `modes()`); the server
    /// scrolls the view back to the output.
    pub fn send_bytes(&self, bytes: &[u8]) {
        self.client.send_input(&self.terminal_id, bytes);
    }

    /// Pasted text, bracketed by the server when the program asked for it.
    pub fn send_paste(&self, text: &str) {
        self.op(TerminalOp::Paste {
            text: text.to_string(),
        });
    }

    pub fn clear(&self) {
        self.op(TerminalOp::Clear);
    }

    pub fn op(&self, op: TerminalOp) {
        self.client.op(&self.terminal_id, op);
    }

    /// The size this client shows the terminal at; the program follows it.
    pub fn resize(&self, cols: u16, rows: u16) {
        self.client.resize(&self.terminal_id, TermSize { cols, rows });
    }

    /// `button`: 0 left, 1 middle, 2 right; `modifiers`: 4 shift, 8 alt,
    /// 16 control; cells of the surface.
    pub fn send_mouse_button(&self, button: u8, pressed: bool, col: usize, row: usize, modifiers: u8) {
        self.op(TerminalOp::MouseButton {
            button,
            pressed,
            col: clamp_u16(col),
            row: clamp_u16(row),
            modifiers,
        });
    }

    pub fn send_mouse_drag(&self, button: u8, col: usize, row: usize, modifiers: u8) {
        self.op(TerminalOp::MouseDrag {
            button,
            col: clamp_u16(col),
            row: clamp_u16(row),
            modifiers,
        });
    }

    pub fn send_mouse_motion(&self, col: usize, row: usize, modifiers: u8) {
        self.op(TerminalOp::MouseMotion {
            col: clamp_u16(col),
            row: clamp_u16(row),
            modifiers,
        });
    }

    /// `button`: 64 up, 65 down.
    pub fn send_mouse_scroll(&self, button: u8, col: usize, row: usize, count: usize) {
        if count > 0 {
            self.op(TerminalOp::MouseScroll {
                button,
                col: clamp_u16(col),
                row: clamp_u16(row),
                count: clamp_u16(count),
            });
        }
    }

    /// Move the shell's cursor to a clicked cell (visual row) on its line.
    pub fn move_cursor_to_click(&self, col: usize, row: i32) {
        self.op(TerminalOp::MoveCursorToClick {
            col: clamp_u16(col),
            row,
        });
    }

    // Viewing.

    /// Scroll the view: positive towards the history.
    pub fn scroll(&self, delta: i32) {
        if delta != 0 {
            self.op(TerminalOp::Scroll { delta });
        }
    }

    pub fn scroll_to(&self, offset: usize) {
        self.op(TerminalOp::ScrollTo {
            offset: u32::try_from(offset).unwrap_or(u32::MAX),
        });
    }

    pub fn scroll_to_bottom(&self) {
        if self.display_offset() > 0 {
            self.scroll_to(0);
        }
    }

    /// The buffer row of a visual row of the surface shown here.
    fn buffer_row(&self, visual_row: i32) -> i32 {
        visual_row - i32::try_from(self.display_offset()).unwrap_or(i32::MAX)
    }

    /// Start a selection at a visual row of the shown surface.
    pub fn start_selection(&self, col: usize, row: i32, side: CellSide) {
        self.select(col, row, SelectKind::Simple, side);
    }

    pub fn start_word_selection(&self, col: usize, row: i32) {
        self.select(col, row, SelectKind::Word, CellSide::Left);
    }

    pub fn start_line_selection(&self, col: usize, row: i32) {
        self.select(col, row, SelectKind::Line, CellSide::Left);
    }

    fn select(&self, col: usize, row: i32, kind: SelectKind, side: CellSide) {
        self.op(TerminalOp::SelectStart {
            col: clamp_u16(col),
            row: self.buffer_row(row),
            kind,
            side,
        });
    }

    /// Extend the selection to a visual row of the shown surface.
    pub fn update_selection(&self, col: usize, row: i32, side: CellSide) {
        self.op(TerminalOp::SelectUpdate {
            col: clamp_u16(col),
            row: self.buffer_row(row),
            side,
        });
    }

    pub fn end_selection(&self) {
        self.op(TerminalOp::SelectEnd);
    }

    pub fn clear_selection(&self) {
        self.op(TerminalOp::SelectClear);
    }

    pub fn select_all(&self) {
        self.op(TerminalOp::SelectAll);
    }

    pub fn delete_selection(&self) {
        self.op(TerminalOp::DeleteSelection);
    }

    // Questions; each waits for the server's answer.

    fn query(&self, query: TerminalQuery) -> Option<QueryAnswer> {
        match self.client.query(&self.terminal_id, query) {
            Ok(answer) => answer,
            Err(e) => {
                log::debug!("shown terminal {}: query failed: {e:#}", self.terminal_id);
                None
            }
        }
    }

    pub fn get_selected_text(&self) -> Option<String> {
        match self.query(TerminalQuery::SelectedText) {
            Some(QueryAnswer::Text { text }) => text,
            _ => None,
        }
    }

    /// Matches as `(buffer row, column, length)`.
    pub fn search_grid(&self, text: &str, case_sensitive: bool, regex: bool) -> Vec<(i32, usize, usize)> {
        match self.query(TerminalQuery::Search {
            text: text.to_string(),
            case_sensitive,
            regex,
        }) {
            Some(QueryAnswer::Matches { matches }) => matches,
            _ => Vec::new(),
        }
    }

    pub fn detect_urls(&self) -> Vec<DetectedLink> {
        match self.query(TerminalQuery::Links) {
            Some(QueryAnswer::Links { links }) => links,
            _ => Vec::new(),
        }
    }

    /// History and screen as text.
    pub fn buffer_text(&self) -> Option<BufferText> {
        match self.query(TerminalQuery::Buffer) {
            Some(QueryAnswer::Buffer(buffer)) => Some(buffer),
            _ => None,
        }
    }
}
