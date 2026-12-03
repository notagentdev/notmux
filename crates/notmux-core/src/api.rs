use crate::agent_state::{AgentState, AgentStateSource};
use crate::keys::SpecialKey;
use crate::theme::FolderColor;
use crate::types::{DiffMode, SplitDirection};
use serde::{Deserialize, Serialize};

// ── API request/response types ──────────────────────────────────────────────

/// GET /health response
#[derive(Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
    pub uptime_secs: u64,
}

/// GET /v1/state response
#[derive(Clone, Serialize, Deserialize)]
pub struct StateResponse {
    pub state_version: u64,
    pub projects: Vec<ApiProject>,
    pub focused_project_id: Option<String>,
    pub fullscreen_terminal: Option<ApiFullscreen>,
    #[serde(default)]
    pub project_order: Vec<String>,
    #[serde(default)]
    pub folders: Vec<ApiFolder>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiGitStatus {
    pub branch: Option<String>,
    pub lines_added: usize,
    pub lines_removed: usize,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ApiProject {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(alias = "is_visible")]
    pub show_in_overview: bool,
    pub layout: Option<ApiLayoutNode>,
    pub terminal_names: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_status: Option<ApiGitStatus>,
    #[serde(default)]
    pub folder_color: FolderColor,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<ApiServiceInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_info: Option<ApiWorktreeMetadata>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_ids: Vec<String>,
    /// Live per-terminal runtime state (agent lifecycle, notification, OSC
    /// title), keyed by terminal id. Only terminals of this project's layout
    /// and pinned arrangement appear; absent entries mean "plain shell".
    #[serde(default, skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub terminal_states: std::collections::HashMap<String, ApiTerminalState>,
}

/// Runtime state of one terminal as seen by `/v1/state`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiTerminalState {
    /// Effective agent lifecycle state; `None` when no agent occupies the
    /// terminal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_state: Option<AgentState>,
    /// Who last set the state (hook report or screen detection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_source: Option<AgentStateSource>,
    /// Identified agent kind (`claude`, `codex`, …) when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<String>,
    /// The pending badge text, if the terminal has an undismissed
    /// notification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification: Option<ApiNotification>,
    /// The shell sits at its prompt with unseen output (existing
    /// waiting-for-input heuristic).
    #[serde(default)]
    pub waiting_for_input: bool,
    /// Latest OSC 0/2 title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The orchestration run behind a managed pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_run: Option<ApiManagedRun>,
}

/// A managed agent run as the API reports it beside a terminal.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ApiManagedRun {
    pub run_id: String,
    /// `root` or `worker`.
    pub role: String,
    pub harness: String,
    pub name: String,
    /// `busy`, `waiting`, `idle`, `stopped`, `starting` (workers).
    pub worker_state: String,
    /// `starting`, `running`, `exited`, `lost`.
    pub process_state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_starts: Option<u32>,
    /// State of the newest assignment (`running`, `succeeded`, `failed`,
    /// `cancelled`, `interrupted`, `queued`), workers only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_state: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ApiNotification {
    pub title: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiWorktreeMetadata {
    pub parent_project_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override: Option<FolderColor>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiServiceInfo {
    pub name: String,
    pub status: String, // "running", "stopped", "crashed", "starting", "restarting"
    pub terminal_id: Option<String>,
    #[serde(default)]
    pub ports: Vec<u16>,
    /// Exit code when status is "crashed"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u32>,
    /// Service kind: "notmux" or "docker_compose"
    #[serde(default = "default_service_kind")]
    pub kind: String,
    /// Docker service not listed in notmux.yaml filter
    #[serde(default)]
    pub is_extra: bool,
}

fn default_service_kind() -> String {
    "notmux".to_string()
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ApiFolder {
    pub id: String,
    pub name: String,
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub folder_color: FolderColor,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ApiLayoutNode {
    Terminal {
        terminal_id: Option<String>,
        minimized: bool,
        detached: bool,
    },
    Split {
        direction: SplitDirection,
        sizes: Vec<f32>,
        children: Vec<ApiLayoutNode>,
    },
    Tabs {
        children: Vec<ApiLayoutNode>,
        active_tab: usize,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ApiFullscreen {
    pub project_id: String,
    pub terminal_id: String,
}

/// POST /v1/actions request body (tagged enum)
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionRequest {
    SendText {
        terminal_id: String,
        text: String,
    },
    RunCommand {
        terminal_id: String,
        command: String,
    },
    SendSpecialKey {
        terminal_id: String,
        key: SpecialKey,
    },
    SplitTerminal {
        project_id: String,
        path: Vec<usize>,
        direction: SplitDirection,
    },
    CloseTerminal {
        project_id: String,
        terminal_id: String,
    },
    CloseTerminals {
        project_id: String,
        terminal_ids: Vec<String>,
    },
    FocusTerminal {
        project_id: String,
        terminal_id: String,
    },
    ReadContent {
        terminal_id: String,
    },
    Resize {
        terminal_id: String,
        cols: u16,
        rows: u16,
    },
    CreateTerminal {
        project_id: String,
    },
    UpdateSplitSizes {
        project_id: String,
        path: Vec<usize>,
        sizes: Vec<f32>,
    },
    ToggleMinimized {
        project_id: String,
        terminal_id: String,
    },
    SetFullscreen {
        project_id: String,
        terminal_id: Option<String>,
    },
    RenameTerminal {
        project_id: String,
        terminal_id: String,
        name: String,
    },
    AddTab {
        project_id: String,
        path: Vec<usize>,
        in_group: bool,
    },
    SetActiveTab {
        project_id: String,
        path: Vec<usize>,
        index: usize,
    },
    MoveTab {
        project_id: String,
        path: Vec<usize>,
        from_index: usize,
        to_index: usize,
    },
    MoveTerminalToTabGroup {
        project_id: String,
        terminal_id: String,
        target_path: Vec<usize>,
        position: Option<usize>,
        #[serde(default)]
        target_project_id: Option<String>,
    },
    MovePaneTo {
        project_id: String,
        terminal_id: String,
        target_project_id: String,
        target_terminal_id: String,
        zone: String,
    },
    GitStatus {
        project_id: String,
    },
    GitDiffSummary {
        project_id: String,
    },
    GitDiff {
        project_id: String,
        #[serde(default)]
        mode: DiffMode,
        #[serde(default)]
        ignore_whitespace: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
    },
    GitBranches {
        project_id: String,
    },
    GitFileContents {
        project_id: String,
        file_path: String,
        #[serde(default)]
        mode: DiffMode,
    },
    GitCommitLog {
        project_id: String,
        #[serde(default)]
        skip: usize,
        count: usize,
        #[serde(default)]
        branch: Option<String>,
    },
    GitListBranches {
        project_id: String,
    },
    GitWorkingTreeStatus {
        project_id: String,
    },
    GitStageFile {
        project_id: String,
        file_path: String,
    },
    GitUnstageFile {
        project_id: String,
        file_path: String,
    },
    GitStageAll {
        project_id: String,
    },
    GitUnstageAll {
        project_id: String,
    },
    GitDiscardFile {
        project_id: String,
        file_path: String,
        #[serde(default)]
        is_untracked: bool,
    },
    GitCommit {
        project_id: String,
        message: String,
        #[serde(default)]
        amend: bool,
        #[serde(default)]
        signoff: bool,
    },
    GitUncommit {
        project_id: String,
    },
    GitFetch {
        project_id: String,
    },
    GitPull {
        project_id: String,
    },
    GitPush {
        project_id: String,
    },
    AddProject {
        name: String,
        path: String,
    },
    ReorderProjectInFolder {
        folder_id: String,
        project_id: String,
        new_index: usize,
    },
    SetProjectColor {
        project_id: String,
        color: FolderColor,
    },
    SetFolderColor {
        folder_id: String,
        color: FolderColor,
    },
    StartService {
        project_id: String,
        service_name: String,
    },
    StopService {
        project_id: String,
        service_name: String,
    },
    RestartService {
        project_id: String,
        service_name: String,
    },
    StartAllServices {
        project_id: String,
    },
    StopAllServices {
        project_id: String,
    },
    ReloadServices {
        project_id: String,
    },
    CreateWorktree {
        project_id: String,
        branch: String,
        #[serde(default)]
        create_branch: bool,
    },
    ListFiles {
        project_id: String,
        #[serde(default)]
        show_ignored: bool,
        #[serde(default)]
        show_hidden: bool,
    },
    ReadFile {
        project_id: String,
        relative_path: String,
    },
    FileSize {
        project_id: String,
        relative_path: String,
    },
    SearchContent {
        project_id: String,
        query: String,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default = "default_search_mode")]
        mode: String,
        #[serde(default = "default_max_results")]
        max_results: usize,
        #[serde(default)]
        file_glob: Option<String>,
        #[serde(default)]
        context_lines: usize,
    },
    RenameFile {
        project_id: String,
        relative_path: String,
        new_name: String,
    },
    DeleteFile {
        project_id: String,
        relative_path: String,
    },
    CreateFile {
        project_id: String,
        relative_path: String,
    },
    CreateDirectory {
        project_id: String,
        relative_path: String,
    },
    RenameProject {
        project_id: String,
        name: String,
    },
    RenameProjectDirectory {
        project_id: String,
        new_name: String,
    },
    DeleteProject {
        project_id: String,
    },
    SetProjectShowInOverview {
        project_id: String,
        show: bool,
    },
    RemoveWorktreeProject {
        project_id: String,
        #[serde(default)]
        force: bool,
    },
    /// The app's "Close Worktree": with `merge`, stash (if dirty), fetch,
    /// rebase onto the default branch, merge, push and delete the branch as
    /// the worktree settings say; then the worktree hooks and its removal.
    CloseWorktree {
        project_id: String,
        #[serde(default)]
        merge: bool,
    },
    CreateFolder {
        name: String,
    },
    DeleteFolder {
        folder_id: String,
    },
    RenameFolder {
        folder_id: String,
        name: String,
    },
    MoveProjectToFolder {
        project_id: String,
        folder_id: String,
        #[serde(default)]
        position: Option<usize>,
    },
    MoveProjectOutOfFolder {
        project_id: String,
        top_level_index: usize,
    },
    Notify {
        #[serde(default)]
        terminal_id: Option<String>,
        title: String,
        #[serde(default)]
        body: String,
        /// Don't clear the agent-working spinner: a mid-turn attention ping
        /// (e.g. a side-effecting tool starting) rather than turn completion.
        #[serde(default)]
        keep_working: bool,
        /// Sticky notifications survive later non-sticky ones (only an
        /// explicit clear or a new sticky replaces the text). Used for
        /// needs-input badges that must outlive a turn-complete notification
        /// fired right after them (e.g. Antigravity's `suggested_responses`
        /// question, where the turn ends immediately after asking).
        #[serde(default)]
        sticky: bool,
        /// Lifecycle hint delivered with the badge: `blocked` for
        /// approval/question prompts so one hook process can raise the badge
        /// and mark the agent blocked. Absent for plain turn-complete
        /// notifications, which derive to `done`.
        #[serde(default)]
        state: Option<AgentState>,
    },
    ClearNotification {
        #[serde(default)]
        terminal_id: Option<String>,
    },
    SetAgentActivity {
        #[serde(default)]
        terminal_id: Option<String>,
        /// Legacy boolean (`working`/`idle`). Ignored when `state` is set.
        #[serde(default)]
        working: bool,
        /// Full lifecycle state; takes precedence over `working`.
        #[serde(default)]
        state: Option<AgentState>,
    },
    /// Read-only: how a terminal's agent state was determined.
    AgentExplain {
        terminal_id: String,
    },
    OpenBrowser {
        project_id: String,
        #[serde(default)]
        url: Option<String>,
    },
    }

fn default_search_mode() -> String {
    "literal".to_string()
}
fn default_max_results() -> usize {
    1000
}

/// POST /v1/browser request body — one automation command
/// against an embedded browser pane. `action` selects the verb, the optional
/// fields carry its parameters.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserRequest {
    /// The action to perform: list, open, back, forward, reload, snapshot,
    /// screenshot, wait, scroll, eval, get, is, click, dblclick, hover, focus,
    /// fill, type, press, check, uncheck, select, scroll_into_view
    pub action: String,

    /// Target browser pane (layout slot id). Defaults to the only open pane.
    #[serde(default)]
    pub pane: Option<String>,

    /// Project for `open` when no browser pane exists yet (a new pane is
    /// split off on the right, like the UI's OpenBrowser action).
    #[serde(default)]
    pub project_id: Option<String>,

    /// The terminal the request was issued from (the CLI fills it from
    /// `NOTMUX_TERMINAL_ID`). Scopes defaults to that terminal's project:
    /// its own browser pane is the implicit target, and `open` creates a
    /// new pane there — next to the caller in the pinned view when the
    /// caller is pinned, otherwise only inside that project — instead of in
    /// whatever project the user is currently looking at.
    #[serde(default)]
    pub terminal_id: Option<String>,

    /// Element ref from the latest snapshot (e.g. "e3"); required by element
    /// actions (click, fill, type, press, hover, focus, check, uncheck,
    /// select, scroll_into_view, get, is)
    #[serde(default)]
    pub element: Option<String>,

    /// URL for `open`
    #[serde(default)]
    pub url: Option<String>,

    /// Text for `fill` (empty text clears the field) and `type`
    #[serde(default)]
    pub text: Option<String>,

    /// Key for `press`, e.g. "Enter", "Escape", "Tab"
    #[serde(default)]
    pub key: Option<String>,

    /// Option values (or visible labels) for `select`
    #[serde(default)]
    pub values: Option<Vec<String>>,

    /// CSS selector for `wait` and for `get` with what=count
    #[serde(default)]
    pub selector: Option<String>,

    /// Property for `get` (url|title|text|html|value|attr|count|box) or `is`
    /// (visible|enabled|checked)
    #[serde(default)]
    pub what: Option<String>,

    /// Attribute name for `get` with what=attr
    #[serde(default)]
    pub attr: Option<String>,

    /// Horizontal scroll delta in pixels for `scroll`
    #[serde(default)]
    pub dx: Option<i64>,

    /// Vertical scroll delta in pixels for `scroll`
    #[serde(default)]
    pub dy: Option<i64>,

    /// Timeout in milliseconds for `wait` (default 5000, max 30000)
    #[serde(default)]
    pub timeout_ms: Option<u64>,

    /// JavaScript expression for `eval` (must evaluate to a JSON value)
    #[serde(default)]
    pub js: Option<String>,

    /// `snapshot`: include content roles too (headings, cells, list items),
    /// not just interactive elements
    #[serde(default)]
    pub full: Option<bool>,
}

/// POST /v1/pair request
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairRequest {
    pub code: String,
}

/// POST /v1/pair response
#[derive(Serialize, Deserialize)]
pub struct PairResponse {
    pub token: String,
    pub expires_in: u64,
}

/// Generic error response
#[derive(Serialize, Deserialize)]
pub struct ErrorResponse {
    pub error: String,
}

// ── Helper methods ──────────────────────────────────────────────────────────

impl ApiLayoutNode {
    /// Collect all terminal IDs from the layout tree
    pub fn collect_terminal_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        self.collect_terminal_ids_into(&mut ids);
        ids
    }

    fn collect_terminal_ids_into(&self, ids: &mut Vec<String>) {
        match self {
            ApiLayoutNode::Terminal { terminal_id, .. } => {
                if let Some(id) = terminal_id {
                    ids.push(id.clone());
                }
            }
            ApiLayoutNode::Split { children, .. } | ApiLayoutNode::Tabs { children, .. } => {
                for child in children {
                    child.collect_terminal_ids_into(ids);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_agent_payloads_still_parse() {
        // Hooks installed by older binaries send only `working` / no `state`.
        let legacy: ActionRequest =
            serde_json::from_str(r#"{"action":"set_agent_activity","terminal_id":"t1","working":true}"#)
                .unwrap();
        assert!(matches!(
            legacy,
            ActionRequest::SetAgentActivity { working: true, state: None, .. }
        ));
        let legacy: ActionRequest = serde_json::from_str(
            r#"{"action":"notify","terminal_id":"t1","title":"Codex","body":"Approval needed"}"#,
        )
        .unwrap();
        assert!(matches!(legacy, ActionRequest::Notify { state: None, .. }));
        let hinted: ActionRequest = serde_json::from_str(
            r#"{"action":"notify","title":"Codex","body":"Approval needed","state":"blocked"}"#,
        )
        .unwrap();
        assert!(matches!(
            hinted,
            ActionRequest::Notify { state: Some(AgentState::Blocked), .. }
        ));
    }

    #[test]
    fn terminal_states_are_optional_on_the_wire() {
        let json = r#"{"id":"p","name":"p","path":"/tmp","show_in_overview":true,"layout":null,"terminal_names":{}}"#;
        let p: ApiProject = serde_json::from_str(json).unwrap();
        assert!(p.terminal_states.is_empty());
        let back = serde_json::to_value(&p).unwrap();
        assert!(back.get("terminal_states").is_none());

        let json = r#"{"id":"p","name":"p","path":"/tmp","show_in_overview":true,"layout":null,"terminal_names":{},"terminal_states":{"t1":{"agent_state":"blocked","agent_kind":"claude","notification":{"title":"Claude Code","body":"Approval needed"}}}}"#;
        let p: ApiProject = serde_json::from_str(json).unwrap();
        let t1 = &p.terminal_states["t1"];
        assert_eq!(t1.agent_state, Some(AgentState::Blocked));
        assert_eq!(t1.agent_kind.as_deref(), Some("claude"));
        assert!(!t1.waiting_for_input);
    }

    #[test]
    fn state_response_round_trip() {
        let resp = StateResponse {
            state_version: 42,
            projects: vec![ApiProject {
                id: "p1".into(),
                name: "Test".into(),
                path: "/tmp".into(),
                show_in_overview: true,
                terminal_states: Default::default(),
                layout: Some(ApiLayoutNode::Split {
                    direction: SplitDirection::Horizontal,
                    sizes: vec![50.0, 50.0],
                    children: vec![
                        ApiLayoutNode::Terminal {
                            terminal_id: Some("t1".into()),
                            minimized: false,
                            detached: false,
                        },
                        ApiLayoutNode::Tabs {
                            active_tab: 0,
                            children: vec![ApiLayoutNode::Terminal {
                                terminal_id: Some("t2".into()),
                                minimized: true,
                                detached: true,
                            }],
                        },
                    ],
                }),
                terminal_names: [("t1".into(), "bash".into())].into_iter().collect(),
                git_status: None,
                folder_color: FolderColor::Blue,
                services: vec![],
                worktree_info: None,
                worktree_ids: vec![],
            }],
            focused_project_id: Some("p1".into()),
            fullscreen_terminal: None,
            project_order: vec!["folder1".into(), "p1".into()],
            folders: vec![ApiFolder {
                id: "folder1".into(),
                name: "My Folder".into(),
                project_ids: vec!["p2".into()],
                folder_color: FolderColor::Red,
            }],
        };
        let json = serde_json::to_string(&resp).unwrap();
        let parsed: StateResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.state_version, 42);
        assert_eq!(parsed.projects.len(), 1);
        assert_eq!(parsed.projects[0].id, "p1");
        assert!(matches!(parsed.projects[0].folder_color, FolderColor::Blue));
        assert!(parsed.fullscreen_terminal.is_none());
        assert_eq!(parsed.project_order, vec!["folder1", "p1"]);
        assert_eq!(parsed.folders.len(), 1);
        assert_eq!(parsed.folders[0].id, "folder1");
        assert!(matches!(parsed.folders[0].folder_color, FolderColor::Red));
    }

    #[test]
    fn state_response_backward_compat() {
        // Old server response without project_order/folders/folder_color
        let json = r#"{"state_version":1,"projects":[{"id":"p1","name":"Test","path":"/tmp","is_visible":true,"layout":null,"terminal_names":{}}],"focused_project_id":null,"fullscreen_terminal":null}"#;
        let parsed: StateResponse = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.project_order.len(), 0);
        assert_eq!(parsed.folders.len(), 0);
        assert!(matches!(
            parsed.projects[0].folder_color,
            FolderColor::Default
        ));
    }

    #[test]
    fn action_request_round_trip() {
        let actions = vec![
            ActionRequest::SendText {
                terminal_id: "t1".into(),
                text: "hello".into(),
            },
            ActionRequest::RunCommand {
                terminal_id: "t1".into(),
                command: "ls".into(),
            },
            ActionRequest::SendSpecialKey {
                terminal_id: "t1".into(),
                key: SpecialKey::Enter,
            },
            ActionRequest::SplitTerminal {
                project_id: "p1".into(),
                path: vec![0, 1],
                direction: SplitDirection::Vertical,
            },
            ActionRequest::CloseTerminal {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
            },
            ActionRequest::CloseTerminals {
                project_id: "p1".into(),
                terminal_ids: vec!["t1".into(), "t2".into()],
            },
            ActionRequest::FocusTerminal {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
            },
            ActionRequest::ReadContent {
                terminal_id: "t1".into(),
            },
            ActionRequest::Resize {
                terminal_id: "t1".into(),
                cols: 80,
                rows: 24,
            },
            ActionRequest::CreateTerminal {
                project_id: "p1".into(),
            },
            ActionRequest::UpdateSplitSizes {
                project_id: "p1".into(),
                path: vec![0],
                sizes: vec![60.0, 40.0],
            },
            ActionRequest::ToggleMinimized {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
            },
            ActionRequest::SetFullscreen {
                project_id: "p1".into(),
                terminal_id: Some("t1".into()),
            },
            ActionRequest::SetFullscreen {
                project_id: "p1".into(),
                terminal_id: None,
            },
            ActionRequest::RenameTerminal {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                name: "my-term".into(),
            },
            ActionRequest::AddTab {
                project_id: "p1".into(),
                path: vec![0, 1],
                in_group: true,
            },
            ActionRequest::SetActiveTab {
                project_id: "p1".into(),
                path: vec![0],
                index: 2,
            },
            ActionRequest::MoveTab {
                project_id: "p1".into(),
                path: vec![0],
                from_index: 0,
                to_index: 2,
            },
            ActionRequest::MoveTerminalToTabGroup {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                target_path: vec![1],
                position: Some(0),
                target_project_id: Some("p2".into()),
            },
            ActionRequest::MovePaneTo {
                project_id: "p1".into(),
                terminal_id: "t1".into(),
                target_project_id: "p1".into(),
                target_terminal_id: "t2".into(),
                zone: "left".into(),
            },
            ActionRequest::GitStatus {
                project_id: "p1".into(),
            },
            ActionRequest::GitDiffSummary {
                project_id: "p1".into(),
            },
            ActionRequest::GitDiff {
                project_id: "p1".into(),
                mode: DiffMode::WorkingTree,
                ignore_whitespace: false,
                file_path: None,
            },
            ActionRequest::GitBranches {
                project_id: "p1".into(),
            },
            ActionRequest::GitFileContents {
                project_id: "p1".into(),
                file_path: "src/main.rs".into(),
                mode: DiffMode::Staged,
            },
            ActionRequest::AddProject {
                name: "My Project".into(),
                path: "/home/user/projects/my-project".into(),
            },
            ActionRequest::ReorderProjectInFolder {
                folder_id: "f1".into(),
                project_id: "p1".into(),
                new_index: 2,
            },
            ActionRequest::SetProjectColor {
                project_id: "p1".into(),
                color: FolderColor::Green,
            },
            ActionRequest::SetFolderColor {
                folder_id: "f1".into(),
                color: FolderColor::Purple,
            },
            ActionRequest::StartService {
                project_id: "p1".into(),
                service_name: "vite".into(),
            },
            ActionRequest::StopService {
                project_id: "p1".into(),
                service_name: "vite".into(),
            },
            ActionRequest::RestartService {
                project_id: "p1".into(),
                service_name: "vite".into(),
            },
            ActionRequest::StartAllServices {
                project_id: "p1".into(),
            },
            ActionRequest::StopAllServices {
                project_id: "p1".into(),
            },
            ActionRequest::ReloadServices {
                project_id: "p1".into(),
            },
            ActionRequest::RenameFile {
                project_id: "p1".into(),
                relative_path: "src/main.rs".into(),
                new_name: "lib.rs".into(),
            },
            ActionRequest::DeleteFile {
                project_id: "p1".into(),
                relative_path: "src/main.rs".into(),
            },
            ActionRequest::CreateFile {
                project_id: "p1".into(),
                relative_path: "src/new.rs".into(),
            },
            ActionRequest::CreateDirectory {
                project_id: "p1".into(),
                relative_path: "src/new_dir".into(),
            },
            ActionRequest::RenameProject {
                project_id: "p1".into(),
                name: "New Name".into(),
            },
            ActionRequest::RenameProjectDirectory {
                project_id: "p1".into(),
                new_name: "new-dir".into(),
            },
            ActionRequest::DeleteProject {
                project_id: "p1".into(),
            },
            ActionRequest::SetProjectShowInOverview {
                project_id: "p1".into(),
                show: false,
            },
            ActionRequest::RemoveWorktreeProject {
                project_id: "p1".into(),
                force: true,
            },
            ActionRequest::CloseWorktree {
                project_id: "p1".into(),
                merge: true,
            },
            ActionRequest::CreateFolder {
                name: "My Folder".into(),
            },
            ActionRequest::DeleteFolder {
                folder_id: "f1".into(),
            },
            ActionRequest::RenameFolder {
                folder_id: "f1".into(),
                name: "Renamed".into(),
            },
            ActionRequest::MoveProjectToFolder {
                project_id: "p1".into(),
                folder_id: "f1".into(),
                position: Some(0),
            },
            ActionRequest::MoveProjectOutOfFolder {
                project_id: "p1".into(),
                top_level_index: 0,
            },
            ActionRequest::Notify {
                terminal_id: Some("t1".into()),
                title: "Test".into(),
                body: "Done".into(),
                keep_working: false,
                sticky: false,
                state: None,
            },
            ActionRequest::Notify {
                terminal_id: Some("t1".into()),
                title: "Claude Code".into(),
                body: "Approval needed".into(),
                keep_working: false,
                sticky: true,
                state: Some(AgentState::Blocked),
            },
            ActionRequest::SetAgentActivity {
                terminal_id: None,
                working: false,
                state: Some(AgentState::Blocked),
            },
            ActionRequest::AgentExplain {
                terminal_id: "t1".into(),
            },
            ];
        for action in actions {
            let json = serde_json::to_string(&action).unwrap();
            let _parsed: ActionRequest = serde_json::from_str(&json).unwrap();
        }
    }

    #[test]
    fn api_layout_node_collect_terminal_ids() {
        let layout = ApiLayoutNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![
                ApiLayoutNode::Terminal {
                    terminal_id: Some("t1".into()),
                    minimized: false,
                    detached: false,
                },
                ApiLayoutNode::Tabs {
                    active_tab: 0,
                    children: vec![
                        ApiLayoutNode::Terminal {
                            terminal_id: Some("t2".into()),
                            minimized: false,
                            detached: false,
                        },
                        ApiLayoutNode::Terminal {
                            terminal_id: None,
                            minimized: false,
                            detached: false,
                        },
                        ApiLayoutNode::Terminal {
                            terminal_id: Some("t3".into()),
                            minimized: false,
                            detached: true,
                        },
                    ],
                },
            ],
        };
        let ids = layout.collect_terminal_ids();
        assert_eq!(ids, vec!["t1", "t2", "t3"]);
    }

    #[test]
    fn api_service_info_ports_round_trip() {
        let svc = ApiServiceInfo {
            name: "vite".into(),
            status: "running".into(),
            terminal_id: Some("t1".into()),
            ports: vec![3000, 5173],
            exit_code: None,
            kind: "notmux".into(),
            is_extra: false,
        };
        let json = serde_json::to_string(&svc).unwrap();
        let parsed: ApiServiceInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.name, "vite");
        assert_eq!(parsed.ports, vec![3000, 5173]);

        // Test that ports defaults to empty when missing
        let json_no_ports = r#"{"name":"api","status":"stopped","terminal_id":null}"#;
        let parsed: ApiServiceInfo = serde_json::from_str(json_no_ports).unwrap();
        assert!(parsed.ports.is_empty());
    }
}
