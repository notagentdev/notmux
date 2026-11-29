//! Recursive layout container that renders terminal/split/tabs nodes

use crate::ActionDispatch;
use crate::layout::editor_registry::EditorRegistry;
use crate::layout::pane_drag::{DropZone, PaneDrag};
use crate::layout::split_pane::{ActiveDrag, render_split_divider};
use crate::layout::terminal_pane::TerminalPane;
use gpui::prelude::*;
use gpui::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use notmux_core::api::ActionRequest;
use notmux_files::theme::theme;
use notmux_terminal::TerminalsRegistry;
use notmux_terminal::backend::TerminalBackend;
use notmux_ui::click_detector::ClickDetector;
use notmux_ui::theme::with_alpha;
use notmux_workspace::request_broker::RequestBroker;
use notmux_workspace::state::{LayoutNode, SplitDirection, Workspace};

// Re-export rename state from notmux-ui
pub use notmux_ui::rename_state::*;

/// Recursive layout container that renders terminal/split/tabs nodes
pub struct LayoutContainer<D: ActionDispatch> {
    pub(super) workspace: Entity<Workspace>,
    pub(super) request_broker: Entity<RequestBroker>,
    pub(super) project_id: String,
    pub(super) project_path: String,
    pub(super) layout_path: Vec<usize>,
    pub(super) backend: Arc<dyn TerminalBackend>,
    pub(super) terminals: TerminalsRegistry,
    terminal_pane: Option<Entity<TerminalPane<D>>>,
    pub(super) child_containers: HashMap<Vec<usize>, Entity<LayoutContainer<D>>>,
    pub(super) container_bounds_ref: Rc<RefCell<Bounds<Pixels>>>,
    pub(super) drop_animation: Option<(usize, f32)>,
    pub(super) active_drag: ActiveDrag,
    pub(super) tab_click_detector: ClickDetector<usize>,
    pub(super) empty_area_click_detector: ClickDetector<()>,
    pub(super) tab_rename_state: Option<RenameState<String>>,
    pub(super) action_dispatcher: Option<D>,
    pub(super) tab_scroll_handle: ScrollHandle,
    pub(super) last_scrolled_to_tab: Option<usize>,
    /// Deferred window-move latch: set on mouse-down in the empty tab-strip area,
    /// consumed on the next mouse-move to call `start_window_move` (title-bar
    /// drag, so a plain click doesn't move the window).
    pub(super) title_should_move: bool,
    /// Live editor viewers of this project, keyed by layout slot id. The
    /// viewer belongs to the slot, not to this container — see
    /// [`crate::layout::editor_registry`].
    pub(super) editors: EditorRegistry,
    /// Browser pane entity for a `Browser` leaf (lazily created on first render).
    browser_pane: Option<Entity<crate::layout::browser_pane::BrowserPane>>,
    board_pane: Option<Entity<crate::layout::board_pane::BoardPane>>,
}

impl<D: ActionDispatch + Send + Sync> LayoutContainer<D> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        workspace: Entity<Workspace>,
        request_broker: Entity<RequestBroker>,
        project_id: String,
        project_path: String,
        layout_path: Vec<usize>,
        backend: Arc<dyn TerminalBackend>,
        terminals: TerminalsRegistry,
        editors: EditorRegistry,
        active_drag: ActiveDrag,
        action_dispatcher: Option<D>,
        cx: &mut Context<Self>,
    ) -> Self {
        // A pending tab-rename is delivered via a global set by the tab context
        // menu; the broker bump wakes every container so the one rendering that
        // terminal's tab bar can pick it up. Only re-render when one is pending
        // to avoid churn on the broker's other (frequent) notifications.
        cx.observe(&request_broker, |_this, _broker, cx| {
            if cx
                .try_global::<notmux_workspace::requests::PendingTabRename>()
                .is_some()
            {
                cx.notify();
            }
        })
        .detach();
        Self {
            workspace,
            request_broker,
            project_id,
            project_path,
            layout_path,
            backend,
            terminals,
            terminal_pane: None,
            child_containers: HashMap::new(),
            container_bounds_ref: Rc::new(RefCell::new(Bounds {
                origin: Point::default(),
                size: Size {
                    width: px(800.0),
                    height: px(600.0),
                },
            })),
            drop_animation: None,
            active_drag,
            tab_click_detector: ClickDetector::new(),
            empty_area_click_detector: ClickDetector::new(),
            tab_rename_state: None,
            action_dispatcher,
            tab_scroll_handle: ScrollHandle::new(),
            last_scrolled_to_tab: None,
            title_should_move: false,
            editors,
            browser_pane: None,
            board_pane: None,
        }
    }

    pub fn set_project_path(&mut self, path: String) {
        self.project_path = path;
    }

    /// The viewer for an `Editor` leaf, built on first use and kept in the
    /// project's [`EditorRegistry`] so it survives this container being
    /// rebuilt when layout paths shift. Returns the entity to render.
    fn ensure_file_viewer(
        &mut self,
        slot_id: &str,
        file_path: &str,
        diff: bool,
        cx: &mut Context<Self>,
    ) -> Entity<notmux_files::file_viewer::FileViewer> {
        let viewer = match self.editors.get(slot_id) {
            Some(viewer) => viewer,
            None => {
                // Git bridge, not the terminal bridge: the embedded editor's
                // syntax palette and surfaces must match the files/diff views.
                let t = notmux_ui::theme::git_theme(cx);
                let is_dark = t.is_dark();
                let fs: Arc<dyn notmux_files::project_fs::ProjectFs> = Arc::new(
                    notmux_files::project_fs::LocalProjectFs::new(std::path::PathBuf::from(
                        &self.project_path,
                    )),
                );
                let path = std::path::PathBuf::from(file_path);
                let viewer = cx.new(move |cx| {
                    notmux_files::file_viewer::FileViewer::new_embedded(
                        path, fs, 14.0, is_dark, t, false, cx,
                    )
                });
                self.editors.insert(slot_id, viewer.clone());
                viewer
            }
        };

        // Consume a pending goto-line handoff (file opened from a search
        // result) once this pane renders the matching file.
        let goto_line = cx
            .try_global::<notmux_workspace::requests::PendingEditorGoto>()
            .filter(|g| {
                g.project_id == self.project_id && g.file == file_path && g.diff == diff
            })
            .map(|g| g.line);
        if goto_line.is_some() {
            cx.remove_global::<notmux_workspace::requests::PendingEditorGoto>();
        }
        let workspace = self.workspace.clone();
        let project_id = self.project_id.clone();
        let path = self.layout_path.clone();
        viewer.update(cx, |v, cx| {
            if let Some(line) = goto_line {
                v.goto_line(line);
                cx.notify();
            }
            v.set_diff_mode(diff, cx);
            // The embedded viewer occludes the pane's own hitboxes, so it
            // reports clicks back to focus this pane in the workspace. The
            // viewer outlives this container, so the callback is re-armed on
            // every render with the current layout path.
            v.set_on_click_embedded(move |_window, cx| {
                workspace.update(cx, |ws, cx| {
                    ws.set_focused_terminal(project_id.clone(), path.clone(), cx);
                });
            });
        });
        viewer
    }

    /// Render an `Editor` leaf: its tab bar (when standalone) plus the file
    /// viewer body, mirroring `render_terminal` so it drags/splits identically.
    fn render_editor(
        &mut self,
        slot_id: String,
        file_path: String,
        diff: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let viewer = self.ensure_file_viewer(&slot_id, &file_path, diff, cx);
        let in_tab_group = self.is_in_tab_group(cx);

        // `min_w_0` + `overflow_hidden` let the split shrink the pane below the
        // viewer's intrinsic content width (long code lines), exactly like a
        // terminal pane.
        let mut container = div()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .relative()
            // Clicking anywhere in the pane focuses it in the workspace,
            // exactly like a terminal pane. Capture phase so inner widgets
            // that stop propagation (editor content, toolbar) can't swallow it.
            .capture_any_mouse_down({
                let workspace = self.workspace.clone();
                let project_id = self.project_id.clone();
                let path = self.layout_path.clone();
                move |_, _window, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_terminal(project_id.clone(), path.clone(), cx);
                    });
                }
            });
        if !in_tab_group {
            container = container.child(self.render_standalone_tab_bar(window, cx));
        }
        container.child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .relative()
                .overflow_hidden()
                .child(
                    AnyView::from(viewer)
                    .cached(StyleRefinement::default().size_full()),
                )
                // Same drop zones as a terminal pane — the editor is a drop
                // target addressed by its slot id.
                .child(self.render_drop_zones(Some(slot_id), cx, &self.active_drag.clone())),
        )
    }

    /// Lazily build (or rebuild after a slot change) the browser pane for a
    /// `Browser` leaf.
    fn ensure_browser_pane(&mut self, slot_id: &str, url: &str, cx: &mut Context<Self>) {
        let needs_new = match &self.browser_pane {
            None => true,
            Some(pane) => pane.read(cx).slot_id() != slot_id,
        };
        if needs_new {
            let workspace = self.workspace.clone();
            let terminals = self.terminals.clone();
            let project_id = self.project_id.clone();
            let slot_id = slot_id.to_string();
            let url = url.to_string();
            self.browser_pane = Some(cx.new(move |cx| {
                crate::layout::browser_pane::BrowserPane::new(
                    workspace, terminals, project_id, slot_id, url, cx,
                )
            }));
        }
    }

    /// Render a `Browser` leaf: its tab bar (when standalone) plus the
    /// browser pane, mirroring `render_editor` so it drags/splits identically.
    fn render_browser(
        &mut self,
        slot_id: String,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.ensure_browser_pane(&slot_id, &url, cx);
        let in_tab_group = self.is_in_tab_group(cx);

        let mut container = div()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .relative()
            // Clicking anywhere in the pane focuses it in the workspace,
            // exactly like a terminal pane. Capture phase so inner widgets
            // that stop propagation (editor content, toolbar) can't swallow it.
            .capture_any_mouse_down({
                let workspace = self.workspace.clone();
                let project_id = self.project_id.clone();
                let path = self.layout_path.clone();
                move |_, _window, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_terminal(project_id.clone(), path.clone(), cx);
                    });
                }
            });
        if !in_tab_group {
            container = container.child(self.render_standalone_tab_bar(window, cx));
        }
        container.child(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .relative()
                .overflow_hidden()
                .child(
                    AnyView::from(
                        self.browser_pane
                            .clone()
                            .expect("ensure_browser_pane sets Some"),
                    )
                    .cached(StyleRefinement::default().size_full()),
                )
                // Same drop zones as a terminal pane — the browser is a drop
                // target addressed by its slot id.
                .child(self.render_drop_zones(Some(slot_id), cx, &self.active_drag.clone())),
        )
    }

    /// Render a `Board` leaf: its tab bar (when standalone) plus the
    /// project's kanban board, dragging and splitting like a browser pane.
    fn render_board(&mut self, slot_id: String, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let stale = self
            .board_pane
            .as_ref()
            .is_none_or(|pane| pane.read(cx).slot_id() != slot_id);
        if stale {
            let workspace = self.workspace.clone();
            let project_id = self.project_id.clone();
            let slot = slot_id.clone();
            self.board_pane = Some(cx.new(move |cx| {
                crate::layout::board_pane::BoardPane::new(workspace, project_id, slot, cx)
            }));
        }
        let in_tab_group = self.is_in_tab_group(cx);
        let mut container = div()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .flex()
            .flex_col()
            .relative()
            .capture_any_mouse_down({
                let workspace = self.workspace.clone();
                let project_id = self.project_id.clone();
                let path = self.layout_path.clone();
                move |_, _window, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_terminal(project_id.clone(), path.clone(), cx);
                    });
                }
            });
        if !in_tab_group {
            container = container.child(self.render_standalone_tab_bar(window, cx));
        }
        let mut body = div().flex_1().min_h_0().min_w_0().relative().overflow_hidden();
        if let Some(pane) = self.board_pane.clone() {
            body = body.child(AnyView::from(pane).cached(StyleRefinement::default().size_full()));
        }
        container.child(body.child(self.render_drop_zones(Some(slot_id), cx, &self.active_drag.clone())))
    }

    fn ensure_terminal_pane(
        &mut self,
        slot_id: String,
        terminal_id: Option<String>,
        minimized: bool,
        detached: bool,
        cx: &mut Context<Self>,
    ) {
        let needs_new_pane = match &self.terminal_pane {
            None => true,
            Some(pane) => {
                let pane = pane.read(cx);
                pane.terminal_id() != terminal_id
                    || (terminal_id.is_none() && pane.slot_id() != slot_id)
            }
        };

        if needs_new_pane {
            let workspace = self.workspace.clone();
            let request_broker = self.request_broker.clone();
            let project_id = self.project_id.clone();
            let project_path = self.project_path.clone();
            let layout_path = self.layout_path.clone();
            let slot_id = slot_id.clone();
            let backend = self.backend.clone();
            let terminals = self.terminals.clone();
            let remote_ctx = self.action_dispatcher.clone();

            self.terminal_pane = Some(cx.new(move |cx| {
                TerminalPane::new(
                    workspace,
                    request_broker,
                    project_id,
                    project_path,
                    layout_path,
                    slot_id,
                    terminal_id,
                    minimized,
                    detached,
                    backend,
                    terminals,
                    remote_ctx,
                    cx,
                )
            }));
        } else if let Some(pane) = &self.terminal_pane {
            pane.update(cx, |pane, cx| {
                pane.set_minimized(minimized, cx);
                pane.set_detached(detached, cx);
            });
        }
    }

    pub(super) fn get_layout<'a>(&self, workspace: &'a Workspace) -> Option<&'a LayoutNode> {
        // In the pinned view this renders the project's independent pinned
        // arrangement instead of its main layout
        workspace
            .view_layout(&self.project_id)?
            .get_at_path(&self.layout_path)
    }

    pub(super) fn find_zoomed_child_index(
        &self,
        children: &[LayoutNode],
        cx: &Context<Self>,
    ) -> Option<usize> {
        let ws = self.workspace.read(cx);
        let (fs_project_id, fs_terminal_id) = ws.focus_manager.fullscreen_state()?;
        if fs_project_id != self.project_id {
            return None;
        }

        for (i, child) in children.iter().enumerate() {
            // Match against all pane ids (terminal ids + editor/browser slot
            // ids) so editor and browser panes zoom like terminals.
            let ids = child.collect_pane_ids();
            if ids.iter().any(|id| id == fs_terminal_id) {
                return Some(i);
            }
        }
        None
    }

    fn is_in_tab_group(&self, cx: &Context<Self>) -> bool {
        if self.layout_path.is_empty() {
            return false;
        }
        let parent_path = &self.layout_path[..self.layout_path.len() - 1];
        let ws = self.workspace.read(cx);
        if let Some(LayoutNode::Tabs { .. }) = ws
            .view_layout(&self.project_id)
            .and_then(|l| l.get_at_path(parent_path))
        {
            return true;
        }
        false
    }

    pub(super) fn start_tab_rename(
        &mut self,
        terminal_id: String,
        current_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tab_rename_state = Some(start_rename_with_blur(
            terminal_id,
            &current_name,
            "Tab name...",
            |this: &mut LayoutContainer<D>, _window, cx| {
                this.finish_tab_rename(cx);
            },
            window,
            cx,
        ));
        self.workspace
            .update(cx, |ws, cx| ws.clear_focused_terminal(cx));
        cx.notify();
    }

    pub(super) fn finish_tab_rename(&mut self, cx: &mut Context<Self>) {
        if let Some((terminal_id, new_name)) = finish_rename(&mut self.tab_rename_state, cx)
            && let Some(ref dispatcher) = self.action_dispatcher
        {
            dispatcher.dispatch(
                ActionRequest::RenameTerminal {
                    project_id: self.project_id.clone(),
                    terminal_id,
                    name: new_name,
                },
                cx,
            );
        }
        self.workspace
            .update(cx, |ws, cx| ws.restore_focused_terminal(cx));
        cx.notify();
    }

    pub(super) fn cancel_tab_rename(&mut self, cx: &mut Context<Self>) {
        cancel_rename(&mut self.tab_rename_state);
        self.workspace
            .update(cx, |ws, cx| ws.restore_focused_terminal(cx));
        cx.notify();
    }

    fn render_terminal(
        &mut self,
        slot_id: String,
        terminal_id: Option<String>,
        minimized: bool,
        detached: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.ensure_terminal_pane(slot_id, terminal_id.clone(), minimized, detached, cx);

        let in_tab_group = self.is_in_tab_group(cx);
        let is_zoomed = terminal_id.as_ref().is_some_and(|tid| {
            let ws = self.workspace.read(cx);
            ws.focus_manager
                .is_terminal_fullscreened(&self.project_id, tid)
        });

        let mut container = div().size_full().min_h_0().flex().flex_col().relative();

        if !in_tab_group && !is_zoomed {
            container = container.child(self.render_standalone_tab_bar(window, cx));
        }

        container.child(
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .child(
                    AnyView::from(
                        self.terminal_pane
                            .clone()
                            .expect("ensure_terminal_pane sets this to Some"),
                    )
                    .cached(StyleRefinement::default().size_full()),
                )
                .child(self.render_drop_zones(terminal_id, cx, &self.active_drag.clone())),
        )
    }

    fn render_drop_zones(
        &self,
        terminal_id: Option<String>,
        cx: &mut Context<Self>,
        active_drag: &ActiveDrag,
    ) -> impl IntoElement {
        let t = theme(cx);
        let highlight = with_alpha(t.border_active, 0.3);
        let project_id = self.project_id.clone();
        let tid = terminal_id.clone();
        let id_suffix = terminal_id.unwrap_or_else(|| format!("none-{:?}", self.layout_path));
        let dispatcher = self.action_dispatcher.clone();

        let make_zone =
            |zone: DropZone, id_suffix: &str, active_drag: &ActiveDrag| -> Stateful<Div> {
                let zone_id = format!("drop-zone-{}-{:?}", id_suffix, zone);
                let pid = project_id.clone();
                let this_tid = tid.clone();
                let active_drag_for_hover = active_drag.clone();
                let active_drag_for_drop = active_drag.clone();
                let dispatcher = dispatcher.clone();

                let zone_str = match zone {
                    DropZone::Top => "top",
                    DropZone::Bottom => "bottom",
                    DropZone::Left => "left",
                    DropZone::Right => "right",
                    DropZone::Center => "center",
                };

                let pid_for_hover = pid.clone();
                div()
                    .id(ElementId::Name(zone_id.into()))
                    .drag_over::<PaneDrag>(move |style, drag, _, _| {
                        if active_drag_for_hover.borrow().is_some() {
                            return style;
                        }
                        // Panes never move between projects — no highlight
                        if drag.project_id != pid_for_hover {
                            return style;
                        }
                        style.bg(highlight)
                    })
                    .on_drop(cx.listener({
                        let pid = pid.clone();
                        let this_tid = this_tid.clone();
                        move |_this, drag: &PaneDrag, _window, cx| {
                            if active_drag_for_drop.borrow().is_some() {
                                return;
                            }
                            // Panes never move between projects
                            if drag.project_id != pid {
                                return;
                            }
                            if Some(drag.terminal_id.as_str()) == this_tid.as_deref() {
                                return;
                            }
                            if let Some(ref target_id) = this_tid
                                && let Some(ref dispatcher) = dispatcher
                            {
                                dispatcher.dispatch(
                                    ActionRequest::MovePaneTo {
                                        project_id: drag.project_id.clone(),
                                        terminal_id: drag.terminal_id.clone(),
                                        target_project_id: pid.clone(),
                                        target_terminal_id: target_id.clone(),
                                        zone: zone_str.to_string(),
                                    },
                                    cx,
                                );
                            }
                        }
                    }))
            };

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .flex()
            .flex_row()
            .child(
                make_zone(DropZone::Left, &id_suffix, active_drag)
                    .w(relative(0.25))
                    .h_full(),
            )
            .child(
                div()
                    .w(relative(0.50))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        make_zone(DropZone::Top, &id_suffix, active_drag)
                            .w_full()
                            .h(relative(0.25)),
                    )
                    .child(
                        make_zone(DropZone::Center, &id_suffix, active_drag)
                            .w_full()
                            .h(relative(0.50)),
                    )
                    .child(
                        make_zone(DropZone::Bottom, &id_suffix, active_drag)
                            .w_full()
                            .h(relative(0.25)),
                    ),
            )
            .child(
                make_zone(DropZone::Right, &id_suffix, active_drag)
                    .w(relative(0.25))
                    .h_full(),
            )
    }

    fn render_split(
        &mut self,
        direction: SplitDirection,
        sizes: &[f32],
        children: &[LayoutNode],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let num_children = children.len();
        let project_id = self.project_id.clone();
        let layout_path = self.layout_path.clone();

        if let Some(zoomed_idx) = self.find_zoomed_child_index(children, cx) {
            let mut child_path = self.layout_path.clone();
            child_path.push(zoomed_idx);

            let container = self
                .child_containers
                .entry(child_path.clone())
                .or_insert_with(|| {
                    cx.new(|cx| {
                        LayoutContainer::new(
                            self.workspace.clone(),
                            self.request_broker.clone(),
                            self.project_id.clone(),
                            self.project_path.clone(),
                            child_path.clone(),
                            self.backend.clone(),
                            self.terminals.clone(),
                            self.editors.clone(),
                            self.active_drag.clone(),
                            self.action_dispatcher.clone(),
                            cx,
                        )
                    })
                })
                .clone();

            return div()
                .id(ElementId::Name(
                    format!("split-container-{}-{:?}", project_id, layout_path).into(),
                ))
                .size_full()
                .min_h_0()
                .min_w_0()
                .child(AnyView::from(container).cached(StyleRefinement::default().size_full()));
        }

        let is_horizontal = direction == SplitDirection::Horizontal;

        let valid_paths: std::collections::HashSet<Vec<usize>> = (0..num_children)
            .map(|i| {
                let mut path = self.layout_path.clone();
                path.push(i);
                path
            })
            .collect();
        self.child_containers
            .retain(|path, _| valid_paths.contains(path));

        let container_bounds_ref = self.container_bounds_ref.clone();

        // In the pinned view only subtrees containing pinned panes are shown
        let pin_filter = self
            .workspace
            .read(cx)
            .active_pin_filter(&self.project_id);

        let mut visible_children_info: Vec<(usize, f32)> = Vec::new();
        for (i, child) in children.iter().enumerate() {
            let pinned_visible = pin_filter
                .as_ref()
                .is_none_or(|pins| child.contains_pinned(pins));
            if !child.is_all_hidden() && pinned_visible {
                let size = sizes.get(i).copied().unwrap_or(100.0 / num_children as f32);
                visible_children_info.push((i, size));
            }
        }

        let total_visible_size: f32 = visible_children_info.iter().map(|(_, s)| s).sum();
        let normalized_sizes: Vec<f32> = if total_visible_size > 0.0 {
            visible_children_info
                .iter()
                .map(|(_, s)| s / total_visible_size * 100.0)
                .collect()
        } else {
            vec![100.0 / visible_children_info.len().max(1) as f32; visible_children_info.len()]
        };

        let mut elements: Vec<AnyElement> = Vec::new();

        for (visible_idx, (original_idx, _)) in visible_children_info.iter().enumerate() {
            let mut child_path = self.layout_path.clone();
            child_path.push(*original_idx);

            let container = self
                .child_containers
                .entry(child_path.clone())
                .or_insert_with(|| {
                    cx.new(|cx| {
                        LayoutContainer::new(
                            self.workspace.clone(),
                            self.request_broker.clone(),
                            self.project_id.clone(),
                            self.project_path.clone(),
                            child_path.clone(),
                            self.backend.clone(),
                            self.terminals.clone(),
                            self.editors.clone(),
                            self.active_drag.clone(),
                            self.action_dispatcher.clone(),
                            cx,
                        )
                    })
                })
                .clone();

            if visible_idx > 0 {
                let left_original_idx = visible_children_info[visible_idx - 1].0;
                let divider = render_split_divider(
                    self.workspace.clone(),
                    self.project_id.clone(),
                    left_original_idx,
                    *original_idx,
                    direction,
                    self.layout_path.clone(),
                    container_bounds_ref.clone(),
                    &self.active_drag,
                    self.action_dispatcher.clone(),
                    cx,
                );
                elements.push(divider.into_any_element());
            }

            let size_percent = normalized_sizes[visible_idx];
            let child_element = div()
                .flex_basis(relative(size_percent / 100.0))
                .min_w_0()
                .min_h_0()
                .child(AnyView::from(container).cached(StyleRefinement::default().size_full()))
                .into_any_element();

            elements.push(child_element);
        }

        div()
            .id(ElementId::Name(
                format!("split-container-{}-{:?}", project_id, layout_path).into(),
            ))
            .child(
                canvas(
                    {
                        let container_bounds_ref = container_bounds_ref.clone();
                        move |bounds, _window, _cx| {
                            *container_bounds_ref.borrow_mut() = bounds;
                        }
                    },
                    |_bounds, _prepaint, _window, _cx| {},
                )
                .absolute()
                .size_full(),
            )
            .flex()
            .when(is_horizontal, |d| d.flex_col())
            .flex_nowrap()
            .size_full()
            .min_h_0()
            .min_w_0()
            .children(elements)
    }
}

impl<D: ActionDispatch + Send + Sync> Render for LayoutContainer<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let workspace = self.workspace.read(cx);
        let layout = self.get_layout(workspace).cloned();

        match &layout {
            Some(LayoutNode::Terminal { .. }) => {
                self.browser_pane = None;
                if !self.child_containers.is_empty() {
                    self.child_containers.clear();
                }
            }
            Some(LayoutNode::Editor { .. }) => {
                self.terminal_pane = None;
                self.browser_pane = None;
                if !self.child_containers.is_empty() {
                    self.child_containers.clear();
                }
            }
            Some(LayoutNode::Browser { .. }) => {
                self.terminal_pane = None;
                if !self.child_containers.is_empty() {
                    self.child_containers.clear();
                }
            }
            Some(LayoutNode::Board { .. }) => {
                self.terminal_pane = None;
                self.browser_pane = None;
                if !self.child_containers.is_empty() {
                    self.child_containers.clear();
                }
            }
            Some(LayoutNode::Split { .. }) | Some(LayoutNode::Tabs { .. }) => {
                if self.terminal_pane.is_some() {
                    self.terminal_pane = None;
                }
                self.browser_pane = None;
            }
            None => {
                self.terminal_pane = None;
                self.browser_pane = None;
                self.child_containers.clear();
            }
        }
        if !matches!(layout, Some(LayoutNode::Board { .. })) {
            self.board_pane = None;
        }

        match layout {
            Some(LayoutNode::Terminal {
                slot_id,
                terminal_id,
                minimized,
                detached,
                ..
            }) => self
                .render_terminal(slot_id, terminal_id.clone(), minimized, detached, window, cx)
                .into_any_element(),

            Some(LayoutNode::Split {
                direction,
                ref sizes,
                ref children,
            }) => self
                .render_split(direction, sizes, children, window, cx)
                .into_any_element(),

            Some(LayoutNode::Tabs {
                ref children,
                active_tab,
            }) => self
                .render_tabs(children, active_tab, window, cx)
                .into_any_element(),

            Some(LayoutNode::Editor {
                slot_id,
                file_path,
                diff,
            }) => self
                .render_editor(slot_id, file_path, diff, window, cx)
                .into_any_element(),

            Some(LayoutNode::Browser { slot_id, url, .. }) => self
                .render_browser(slot_id, url, window, cx)
                .into_any_element(),

            Some(LayoutNode::Board { slot_id }) => self.render_board(slot_id, window, cx).into_any_element(),

            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(rgb(t.text_muted))
                .child("No layout")
                .into_any_element(),
        }
    }
}
