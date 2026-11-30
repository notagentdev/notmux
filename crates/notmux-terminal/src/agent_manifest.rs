//! herdr's manifest-driven agent screen detection, ported from herdr's
//! `src/detect/manifest.rs` (Apache-2.0; see `agent_manifests/README.md`).
//!
//! Each recognized agent has a TOML manifest of rules. A rule names a screen
//! region, a state and matcher gates (`contains`, `regex`, `line_regex`,
//! nested `all` / `any` / `not`); the highest-priority matching rule decides
//! the state. A known agent with no matching rule is `idle` (herdr's
//! `default_known_agent_idle_fallback`). A rule may instead say to keep the
//! previous state (`skip_state_update`), or carry an activity hint
//! (`waiting_background`, `error_capacity`, `error_disconnected`) that never
//! takes part in the state.

use notmux_core::agent_state::AgentState;
use regex::Regex;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

/// herdr's name for the state of a known agent no rule matched.
pub const DEFAULT_KNOWN_AGENT_IDLE_FALLBACK: &str = "default_known_agent_idle_fallback";

/// The bundled manifests, by NotMux kind id (herdr's `BUNDLED_MANIFESTS`).
const BUNDLED_MANIFESTS: &[(&str, &str)] = &[
    ("amp", include_str!("agent_manifests/amp.toml")),
    ("antigravity", include_str!("agent_manifests/antigravity.toml")),
    ("claude", include_str!("agent_manifests/claude.toml")),
    ("cline", include_str!("agent_manifests/cline.toml")),
    ("codex", include_str!("agent_manifests/codex.toml")),
    ("cursor", include_str!("agent_manifests/cursor.toml")),
    ("devin", include_str!("agent_manifests/devin.toml")),
    ("droid", include_str!("agent_manifests/droid.toml")),
    ("gemini", include_str!("agent_manifests/gemini.toml")),
    ("grok", include_str!("agent_manifests/grok.toml")),
    ("hermes", include_str!("agent_manifests/hermes.toml")),
    ("kilo", include_str!("agent_manifests/kilo.toml")),
    ("kimi", include_str!("agent_manifests/kimi.toml")),
    ("kiro", include_str!("agent_manifests/kiro.toml")),
    ("letta", include_str!("agent_manifests/letta.toml")),
    ("maki", include_str!("agent_manifests/maki.toml")),
    ("muse", include_str!("agent_manifests/muse.toml")),
    ("opencode", include_str!("agent_manifests/opencode.toml")),
    ("pi", include_str!("agent_manifests/pi.toml")),
    ("qodercli", include_str!("agent_manifests/qodercli.toml")),
    ("qwen", include_str!("agent_manifests/qwen.toml")),
    ("copilot", include_str!("agent_manifests/github-copilot.toml")),
];

/// The kinds with a bundled manifest, in herdr's order.
pub const MANIFEST_KINDS: [&str; 22] = [
    "amp",
    "antigravity",
    "claude",
    "cline",
    "codex",
    "cursor",
    "devin",
    "droid",
    "gemini",
    "grok",
    "hermes",
    "kilo",
    "kimi",
    "kiro",
    "letta",
    "maki",
    "muse",
    "opencode",
    "pi",
    "qodercli",
    "qwen",
    "copilot",
];

const MAX_RULES_PER_MANIFEST: usize = 128;
const MAX_GATE_DEPTH: usize = 8;
const MAX_TOTAL_GATES: usize = 512;
const MAX_MATCHERS_PER_GATE: usize = 32;
const MAX_TOTAL_MATCHERS: usize = 1024;
const MAX_MATCHER_CHARS: usize = 512;
const TOP_NON_EMPTY_LINES_ENGINE_VERSION: u32 = 3;
const ACTIVITY_RULES_ENGINE_VERSION: u32 = 4;
const MAX_TOP_REGION_LINE_COUNT: usize = u16::MAX as usize;

/// The screen, title and progress one evaluation reads.
#[derive(Debug, Clone, Copy)]
pub struct DetectionInput<'a> {
    /// The visible rows, joined by `\n`.
    pub screen: &'a str,
    /// The OSC window title; empty when none.
    pub osc_title: &'a str,
    /// The newest OSC 9;4 progress payload (`4;1;-1`); empty when none.
    pub osc_progress: &'a str,
}

/// What the manifest decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestDetection {
    pub state: AgentState,
    /// The winning rule; `None` for the idle fallback.
    pub rule: Option<String>,
    /// The text of the winning rule's region.
    pub region_text: String,
    /// The winning rule says to keep the previous state.
    pub skip_state_update: bool,
    pub visible_idle: bool,
    pub visible_blocker: bool,
    pub visible_working: bool,
}

/// Screen evidence that refines a state (herdr's `ActivityHintKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityKind {
    WaitingBackground,
    ErrorCapacity,
    ErrorDisconnected,
}

impl ActivityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActivityKind::WaitingBackground => "waiting_background",
            ActivityKind::ErrorCapacity => "error_capacity",
            ActivityKind::ErrorDisconnected => "error_disconnected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityHint {
    pub kind: ActivityKind,
    pub rule_id: String,
    /// The region line that carried the evidence, trimmed.
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct AgentManifest {
    #[serde(rename = "id")]
    _id: String,
    #[serde(rename = "version")]
    _version: Option<String>,
    min_engine_version: Option<u32>,
    #[serde(rename = "updated_at")]
    _updated_at: Option<String>,
    #[serde(default, rename = "aliases")]
    _aliases: Vec<String>,
    #[serde(default)]
    rules: Vec<ManifestRule>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct ManifestRule {
    id: String,
    state: Option<ManifestState>,
    #[serde(default)]
    priority: i32,
    #[serde(default = "default_region")]
    region: String,
    #[serde(default)]
    visible_idle: bool,
    #[serde(default)]
    visible_blocker: bool,
    #[serde(default)]
    visible_working: bool,
    #[serde(default)]
    skip_state_update: bool,
    #[serde(default)]
    all: Vec<ManifestGate>,
    #[serde(default)]
    any: Vec<ManifestGate>,
    #[serde(default, rename = "not")]
    not_gate: Vec<ManifestGate>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
    /// Annotation rules carry an activity hint instead of a state.
    #[serde(default)]
    activity: Option<ManifestActivity>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct ManifestGate {
    #[serde(default)]
    all: Vec<ManifestGate>,
    #[serde(default)]
    any: Vec<ManifestGate>,
    #[serde(default, rename = "not")]
    not_gate: Vec<ManifestGate>,
    #[serde(default)]
    contains: Vec<String>,
    #[serde(default)]
    regex: Vec<String>,
    #[serde(default)]
    line_regex: Vec<String>,
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ManifestState {
    Idle,
    Working,
    Blocked,
    Unknown,
}

impl From<ManifestState> for AgentState {
    fn from(value: ManifestState) -> Self {
        match value {
            ManifestState::Idle => AgentState::Idle,
            ManifestState::Working => AgentState::Working,
            ManifestState::Blocked => AgentState::Blocked,
            ManifestState::Unknown => AgentState::Unknown,
        }
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ManifestActivity {
    WaitingBackground,
    ErrorCapacity,
    ErrorDisconnected,
}

impl From<ManifestActivity> for ActivityKind {
    fn from(value: ManifestActivity) -> Self {
        match value {
            ManifestActivity::WaitingBackground => ActivityKind::WaitingBackground,
            ManifestActivity::ErrorCapacity => ActivityKind::ErrorCapacity,
            ManifestActivity::ErrorDisconnected => ActivityKind::ErrorDisconnected,
        }
    }
}

fn default_region() -> String {
    "whole_recent".to_string()
}

#[derive(Debug)]
struct CompiledGate {
    all: Vec<CompiledGate>,
    any: Vec<CompiledGate>,
    not_gate: Vec<CompiledGate>,
    contains: Vec<String>,
    regex: Vec<Regex>,
    line_regex: Vec<Regex>,
}

#[derive(Debug)]
struct LoadedManifest {
    rules: Vec<ManifestRule>,
    compiled: Vec<CompiledGate>,
}

/// Every bundled manifest, parsed, validated and compiled once. A manifest
/// that fails is left out (logged) and its agent reads as without rules.
fn manifests() -> &'static HashMap<&'static str, LoadedManifest> {
    static MANIFESTS: OnceLock<HashMap<&'static str, LoadedManifest>> = OnceLock::new();
    MANIFESTS.get_or_init(|| {
        BUNDLED_MANIFESTS
            .iter()
            .filter_map(|(kind, content)| match load(content) {
                Ok(loaded) => Some((*kind, loaded)),
                Err(e) => {
                    log::warn!("agent manifest {kind} not loaded: {e}");
                    None
                }
            })
            .collect()
    })
}

fn load(content: &str) -> Result<LoadedManifest, String> {
    let manifest = parse_manifest(content)?;
    let compiled = manifest
        .rules
        .iter()
        .map(|rule| {
            compile_gate(&gate_of_rule(rule)).map_err(|e| format!("rule {} could not be compiled: {e}", rule.id))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(LoadedManifest {
        rules: manifest.rules,
        compiled,
    })
}

/// Whether `kind` has a manifest.
pub fn has_manifest(kind: &str) -> bool {
    manifests().contains_key(kind)
}

/// Evaluate `kind`'s manifest; `None` when it has none.
pub fn detect(kind: &str, input: DetectionInput<'_>) -> Option<ManifestDetection> {
    let loaded = manifests().get(kind)?;
    let mut matched: Option<(&ManifestRule, &str)> = None;
    for (rule, gate) in loaded.rules.iter().zip(&loaded.compiled) {
        if rule.activity.is_some() {
            continue;
        }
        if matched.is_some_and(|(previous, _)| previous.priority >= rule.priority) {
            continue;
        }
        let text = region(input, &rule.region);
        if gate_matches(gate, text, &text.to_lowercase()) {
            matched = Some((rule, text));
        }
    }
    let Some((rule, text)) = matched else {
        return Some(ManifestDetection {
            state: AgentState::Idle,
            rule: None,
            region_text: String::new(),
            skip_state_update: false,
            visible_idle: false,
            visible_blocker: false,
            visible_working: false,
        });
    };
    let state = rule.state.map(AgentState::from).unwrap_or(AgentState::Unknown);
    Some(ManifestDetection {
        state,
        rule: Some(rule.id.clone()),
        region_text: text.to_string(),
        skip_state_update: rule.skip_state_update,
        visible_idle: rule.visible_idle && state == AgentState::Idle,
        visible_blocker: rule.visible_blocker && state == AgentState::Blocked,
        visible_working: rule.visible_working && state == AgentState::Working,
    })
}

/// Evaluate only `kind`'s annotation rules (herdr runs this on demand, never
/// per output chunk).
pub fn activity_hint(kind: &str, input: DetectionInput<'_>) -> Option<ActivityHint> {
    let loaded = manifests().get(kind)?;
    let mut matched: Option<(&ManifestRule, ManifestActivity, &str)> = None;
    for (rule, gate) in loaded.rules.iter().zip(&loaded.compiled) {
        let Some(activity) = rule.activity else {
            continue;
        };
        let text = region(input, &rule.region);
        if !gate_matches(gate, text, &text.to_lowercase()) {
            continue;
        }
        match matched {
            Some((previous, _, _)) if previous.priority >= rule.priority => {}
            _ => matched = Some((rule, activity, text)),
        }
    }
    let (rule, activity, text) = matched?;
    Some(ActivityHint {
        kind: activity.into(),
        rule_id: rule.id.clone(),
        detail: evidence_line(rule, text),
    })
}

fn evidence_line(rule: &ManifestRule, region_text: &str) -> Option<String> {
    let patterns: Vec<Regex> = rule
        .line_regex
        .iter()
        .chain(rule.regex.iter())
        .filter_map(|pattern| Regex::new(pattern).ok())
        .collect();
    region_text
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .find(|line| {
            let lower = line.to_lowercase();
            rule.contains.iter().any(|needle| lower.contains(&needle.to_lowercase()))
                || patterns.iter().any(|pattern| pattern.is_match(line))
        })
        .map(|line| line.chars().take(240).collect())
}

fn parse_manifest(content: &str) -> Result<AgentManifest, String> {
    let manifest = toml::from_str::<AgentManifest>(content).map_err(|e| e.to_string())?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

fn validate_manifest(manifest: &AgentManifest) -> Result<(), String> {
    if manifest.rules.is_empty() {
        return Err("manifest must contain at least one rule".to_string());
    }
    if manifest.rules.len() > MAX_RULES_PER_MANIFEST {
        return Err(format!(
            "manifest contains {} rules, max is {MAX_RULES_PER_MANIFEST}",
            manifest.rules.len()
        ));
    }
    let mut complexity = Complexity::default();
    for rule in &manifest.rules {
        if rule.id.trim().is_empty() {
            return Err("manifest rule id must not be empty".to_string());
        }
        if rule.skip_state_update {
            if rule.state != Some(ManifestState::Unknown) {
                return Err(format!("rule {} uses skip_state_update without state = \"unknown\"", rule.id));
            }
            if rule.visible_idle || rule.visible_blocker || rule.visible_working {
                return Err(format!("rule {} uses skip_state_update with visible state evidence", rule.id));
            }
        }
        if rule.activity.is_some() {
            if rule.state.is_some()
                || rule.skip_state_update
                || rule.visible_idle
                || rule.visible_blocker
                || rule.visible_working
            {
                return Err(format!("rule {} uses activity together with state evidence", rule.id));
            }
            if manifest
                .min_engine_version
                .is_some_and(|version| version < ACTIVITY_RULES_ENGINE_VERSION)
            {
                return Err(format!(
                    "rule {} uses activity but min_engine_version is below {ACTIVITY_RULES_ENGINE_VERSION}",
                    rule.id
                ));
            }
        }
        validate_region_name(&rule.region).map_err(|e| format!("rule {} uses invalid region: {e}", rule.id))?;
        if rule.region.trim().starts_with("top_non_empty_lines(")
            && manifest
                .min_engine_version
                .is_some_and(|version| version < TOP_NON_EMPTY_LINES_ENGINE_VERSION)
        {
            return Err(format!(
                "rule {} uses top_non_empty_lines but min_engine_version is below {TOP_NON_EMPTY_LINES_ENGINE_VERSION}",
                rule.id
            ));
        }
        validate_gate(&gate_of_rule(rule), "rule", 0, &mut complexity)
            .map_err(|e| format!("rule {} has invalid matcher gates: {e}", rule.id))?;
    }
    Ok(())
}

#[derive(Default)]
struct Complexity {
    gates: usize,
    matchers: usize,
}

fn validate_gate(gate: &ManifestGate, context: &str, depth: usize, complexity: &mut Complexity) -> Result<(), String> {
    count_gate(depth, context, complexity)?;
    validate_matcher_limits(gate, context, complexity)?;
    if !has_positive_matcher(gate) {
        return Err(format!("{context} must contain a positive matcher"));
    }
    validate_patterns(gate, context)?;
    for nested in &gate.all {
        validate_gate(nested, "all gate", depth + 1, complexity)?;
    }
    for nested in &gate.any {
        validate_gate(nested, "any gate", depth + 1, complexity)?;
    }
    for nested in &gate.not_gate {
        if !has_any_matcher(nested) {
            return Err(format!("{context} contains an empty not gate"));
        }
        validate_not_gate(nested, depth + 1, complexity)?;
    }
    Ok(())
}

fn validate_not_gate(gate: &ManifestGate, depth: usize, complexity: &mut Complexity) -> Result<(), String> {
    count_gate(depth, "not gate", complexity)?;
    validate_matcher_limits(gate, "not gate", complexity)?;
    if !has_any_matcher(gate) {
        return Err("not gate must contain a matcher".to_string());
    }
    validate_patterns(gate, "not gate")?;
    for nested in &gate.all {
        validate_gate(nested, "not all gate", depth + 1, complexity)?;
    }
    for nested in &gate.any {
        validate_gate(nested, "not any gate", depth + 1, complexity)?;
    }
    for nested in &gate.not_gate {
        validate_not_gate(nested, depth + 1, complexity)?;
    }
    Ok(())
}

fn count_gate(depth: usize, context: &str, complexity: &mut Complexity) -> Result<(), String> {
    if depth > MAX_GATE_DEPTH {
        return Err(format!("{context} exceeds max gate depth {MAX_GATE_DEPTH}"));
    }
    complexity.gates += 1;
    if complexity.gates > MAX_TOTAL_GATES {
        return Err(format!("manifest exceeds max gate count {MAX_TOTAL_GATES}"));
    }
    Ok(())
}

fn validate_matcher_limits(gate: &ManifestGate, context: &str, complexity: &mut Complexity) -> Result<(), String> {
    let count = gate.contains.len() + gate.regex.len() + gate.line_regex.len();
    if count > MAX_MATCHERS_PER_GATE {
        return Err(format!("{context} has {count} direct matchers, max is {MAX_MATCHERS_PER_GATE}"));
    }
    complexity.matchers += count;
    if complexity.matchers > MAX_TOTAL_MATCHERS {
        return Err(format!("manifest exceeds max matcher count {MAX_TOTAL_MATCHERS}"));
    }
    if gate
        .contains
        .iter()
        .chain(&gate.regex)
        .chain(&gate.line_regex)
        .any(|value| value.chars().count() > MAX_MATCHER_CHARS)
    {
        return Err(format!("{context} matcher exceeds max length {MAX_MATCHER_CHARS}"));
    }
    Ok(())
}

fn validate_patterns(gate: &ManifestGate, context: &str) -> Result<(), String> {
    for (field, patterns) in [("regex", &gate.regex), ("line_regex", &gate.line_regex)] {
        for pattern in patterns {
            Regex::new(pattern).map_err(|e| format!("{context} contains invalid {field} pattern {pattern:?}: {e}"))?;
        }
    }
    Ok(())
}

fn has_positive_matcher(gate: &ManifestGate) -> bool {
    !gate.contains.is_empty()
        || !gate.regex.is_empty()
        || !gate.line_regex.is_empty()
        || !gate.all.is_empty()
        || !gate.any.is_empty()
}

fn has_any_matcher(gate: &ManifestGate) -> bool {
    has_positive_matcher(gate) || !gate.not_gate.is_empty()
}

fn validate_region_name(spec: &str) -> Result<(), String> {
    let trimmed = spec.trim();
    match trimmed {
        "whole_recent"
        | "after_last_prompt_marker"
        | "before_current_prompt_marker"
        | "whole_recent_without_current_prompt_marker"
        | "current_prompt_block_marker"
        | "after_current_prompt_block_marker"
        | "prompt_box_body"
        | "above_prompt_box"
        | "last_non_empty_above_prompt_box"
        | "after_last_horizontal_rule"
        | "osc_title"
        | "osc_progress" => Ok(()),
        _ if region_count(trimmed, "bottom_lines").is_some()
            || region_count(trimmed, "bottom_non_empty_lines").is_some()
            || top_region_count(trimmed).is_some() =>
        {
            Ok(())
        }
        _ => Err(trimmed.to_string()),
    }
}

fn gate_of_rule(rule: &ManifestRule) -> ManifestGate {
    ManifestGate {
        all: rule.all.clone(),
        any: rule.any.clone(),
        not_gate: rule.not_gate.clone(),
        contains: rule.contains.clone(),
        regex: rule.regex.clone(),
        line_regex: rule.line_regex.clone(),
    }
}

fn compile_gate(gate: &ManifestGate) -> Result<CompiledGate, String> {
    let compile = |patterns: &[String]| -> Result<Vec<Regex>, String> {
        patterns
            .iter()
            .map(|pattern| Regex::new(pattern).map_err(|e| e.to_string()))
            .collect()
    };
    Ok(CompiledGate {
        all: gate.all.iter().map(compile_gate).collect::<Result<_, _>>()?,
        any: gate.any.iter().map(compile_gate).collect::<Result<_, _>>()?,
        not_gate: gate.not_gate.iter().map(compile_gate).collect::<Result<_, _>>()?,
        contains: gate.contains.iter().map(|needle| needle.to_lowercase()).collect(),
        regex: compile(&gate.regex)?,
        line_regex: compile(&gate.line_regex)?,
    })
}

fn gate_matches(gate: &CompiledGate, text: &str, lower: &str) -> bool {
    gate.contains.iter().all(|needle| lower.contains(needle))
        && gate.regex.iter().all(|regex| regex.is_match(text))
        && gate
            .line_regex
            .iter()
            .all(|regex| text.lines().any(|line| regex.is_match(line)))
        && gate.all.iter().all(|nested| gate_matches(nested, text, lower))
        && (gate.any.is_empty() || gate.any.iter().any(|nested| gate_matches(nested, text, lower)))
        && !gate.not_gate.iter().any(|nested| gate_matches(nested, text, lower))
}

fn region<'a>(input: DetectionInput<'a>, spec: &str) -> &'a str {
    let trimmed = spec.trim();
    match trimmed {
        "osc_title" => return input.osc_title,
        "osc_progress" => return input.osc_progress,
        _ => {}
    }
    let content = input.screen;
    match trimmed {
        "whole_recent" => content,
        "after_last_prompt_marker" => after_last_prompt_marker(content),
        "before_current_prompt_marker" => before_current_prompt_marker(content),
        "whole_recent_without_current_prompt_marker" => whole_recent_without_current_prompt_marker(content),
        "current_prompt_block_marker" => current_prompt_block_marker(content).unwrap_or(""),
        "after_current_prompt_block_marker" => after_current_prompt_block_marker(content).unwrap_or(""),
        "prompt_box_body" => prompt_box_body(content).unwrap_or(""),
        "above_prompt_box" => above_prompt_box(content),
        "last_non_empty_above_prompt_box" => last_non_empty_line(above_prompt_box(content)),
        "after_last_horizontal_rule" => after_last_horizontal_rule(content),
        _ => {
            if let Some(count) = region_count(trimmed, "bottom_lines") {
                return bottom_lines(content, count);
            }
            if let Some(count) = region_count(trimmed, "bottom_non_empty_lines") {
                return bottom_non_empty_lines(content, count);
            }
            if let Some(count) = top_region_count(trimmed) {
                return top_non_empty_lines(content, count);
            }
            ""
        }
    }
}

fn region_count(spec: &str, name: &str) -> Option<usize> {
    spec.strip_prefix(name)
        .and_then(|rest| rest.strip_prefix('('))
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|count| count.parse::<usize>().ok())
}

fn top_region_count(spec: &str) -> Option<usize> {
    let count = spec.strip_prefix("top_non_empty_lines")?.strip_prefix('(')?.strip_suffix(')')?;
    if count.starts_with('0') || !count.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    count.parse::<usize>().ok().filter(|count| *count <= MAX_TOP_REGION_LINE_COUNT)
}

fn bottom_lines(content: &str, count: usize) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(count);
    slice_from_line(content, &lines, start)
}

fn bottom_non_empty_lines(content: &str, count: usize) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    let Some(start) = lines
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, line)| !line.trim().is_empty())
        .take(count)
        .last()
        .map(|(index, _)| index)
    else {
        return "";
    };
    slice_from_line(content, &lines, start)
}

fn top_non_empty_lines(content: &str, count: usize) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    let Some(end) = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .take(count)
        .last()
        .map(|(index, _)| index)
    else {
        return "";
    };
    &content[..line_start(content, &lines, end + 1)]
}

fn after_last_prompt_marker(content: &str) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    let Some(index) = lines.iter().rposition(|line| codex_prompt_line(line)) else {
        return content;
    };
    slice_from_line(content, &lines, index + 1)
}

fn before_current_prompt_marker(content: &str) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    let Some(index) = current_codex_prompt_index(&lines) else {
        return content;
    };
    &content[..line_start(content, &lines, index)]
}

fn whole_recent_without_current_prompt_marker(content: &str) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    if current_codex_prompt_index(&lines).is_some() { "" } else { content }
}

fn current_prompt_block_marker(content: &str) -> Option<&str> {
    let lines: Vec<&str> = content.lines().collect();
    let prompt = current_codex_prompt_index(&lines)?;
    lines[..prompt].iter().rev().find(|line| codex_block_marker_line(line)).copied()
}

fn after_current_prompt_block_marker(content: &str) -> Option<&str> {
    let lines: Vec<&str> = content.lines().collect();
    let prompt = current_codex_prompt_index(&lines)?;
    let block = lines[..prompt].iter().rposition(|line| codex_block_marker_line(line))?;
    Some(slice_from_line(content, &lines, block))
}

fn current_codex_prompt_index(lines: &[&str]) -> Option<usize> {
    let prompt = lines.iter().rposition(|line| codex_prompt_line(line))?;
    if lines[prompt + 1..].iter().any(|line| codex_block_marker_line(line)) {
        return None;
    }
    Some(prompt)
}

fn codex_prompt_line(line: &str) -> bool {
    line == "›" || line.starts_with("› ")
}

fn codex_block_marker_line(line: &str) -> bool {
    line.starts_with('•') || line.starts_with('■') || line.starts_with('✗') || line.starts_with('✓')
}

fn prompt_box_body(content: &str) -> Option<&str> {
    let lines: Vec<&str> = content.lines().collect();
    let top = prompt_box_top_border_index(&lines)?;
    let start = line_start(content, &lines, top + 1);
    let end_index = lines[top + 1..]
        .iter()
        .position(|line| is_horizontal_rule(line))
        .map(|relative| top + 1 + relative)
        .unwrap_or(lines.len());
    let end = line_start(content, &lines, end_index);
    Some(&content[start.min(end)..end])
}

fn above_prompt_box(content: &str) -> &str {
    let lines: Vec<&str> = content.lines().collect();
    let Some(top) = prompt_box_top_border_index(&lines) else {
        return content;
    };
    &content[..line_start(content, &lines, top)]
}

fn after_last_horizontal_rule(content: &str) -> &str {
    let mut last_rule_end = 0usize;
    let mut offset = 0usize;
    for line in content.lines() {
        let next = offset + line.len() + 1;
        if is_horizontal_rule(line) {
            last_rule_end = next.min(content.len());
        }
        offset = next;
    }
    &content[last_rule_end..]
}

fn last_non_empty_line(content: &str) -> &str {
    content.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("")
}

fn prompt_box_top_border_index(lines: &[&str]) -> Option<usize> {
    let mut borders = 0;
    for index in (0..lines.len()).rev() {
        if is_horizontal_rule(lines[index]) {
            borders += 1;
            if borders == 2 {
                return Some(index);
            }
        }
    }
    None
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let rule_chars = trimmed.chars().take_while(|&ch| ch == '─').count();
    if rule_chars == 0 {
        return false;
    }
    let rule_bytes = trimmed
        .char_indices()
        .nth(rule_chars)
        .map(|(index, _)| index)
        .unwrap_or(trimmed.len());
    let suffix = trimmed[rule_bytes..].trim_start();
    suffix.is_empty() || rule_chars >= 3
}

fn slice_from_line<'a>(content: &'a str, lines: &[&str], index: usize) -> &'a str {
    &content[line_start(content, lines, index)..]
}

/// The byte offset where line `index` starts (lines split on `\n`).
fn line_start(content: &str, lines: &[&str], index: usize) -> usize {
    lines[..index.min(lines.len())]
        .iter()
        .map(|line| line.len() + 1)
        .sum::<usize>()
        .min(content.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(screen: &str) -> DetectionInput<'_> {
        DetectionInput {
            screen,
            osc_title: "",
            osc_progress: "",
        }
    }

    #[test]
    fn all_bundled_manifests_parse_and_validate() {
        for (kind, content) in BUNDLED_MANIFESTS {
            if let Err(e) = load(content) {
                panic!("{kind}: {e}");
            }
        }
        assert_eq!(manifests().len(), BUNDLED_MANIFESTS.len());
        for kind in MANIFEST_KINDS {
            assert!(has_manifest(kind), "{kind}");
        }
    }

    /// herdr's `known_agent_no_match_defaults_to_idle_fallback`.
    #[test]
    fn a_known_agent_without_a_matching_rule_is_idle() {
        let detection = detect("codex", input("nothing an agent would show")).filter(|d| d.rule.is_none());
        assert_eq!(detection.map(|d| d.state), Some(AgentState::Idle));
        assert!(detect("mystery", input("anything")).is_none());
    }

    /// herdr's `rule_semantics_apply_gates_priority_and_line_regex`.
    #[test]
    fn gates_priority_and_line_regex() {
        let manifest = r#"
id = "codex"

[[rules]]
id = "low"
state = "idle"
priority = 1
contains = ["ready"]

[[rules]]
id = "high"
state = "blocked"
priority = 10
line_regex = ['^Allow .*\?$']
all = [{ contains = ["yes"] }]
any = [{ contains = ["no"] }, { contains = ["cancel"] }]
not = [{ contains = ["ignored"] }]
"#;
        let loaded = load(manifest).map_err(|e| e.to_string());
        let Ok(loaded) = loaded else {
            panic!("{loaded:?}");
        };
        let pick = |screen: &str| -> Option<String> {
            let mut best: Option<&ManifestRule> = None;
            for (rule, gate) in loaded.rules.iter().zip(&loaded.compiled) {
                if gate_matches(gate, screen, &screen.to_lowercase())
                    && best.is_none_or(|b| b.priority < rule.priority)
                {
                    best = Some(rule);
                }
            }
            best.map(|r| r.id.clone())
        };
        assert_eq!(pick("ready\nAllow push?\nyes / no").as_deref(), Some("high"));
        assert_eq!(pick("ready\nAllow push?\nyes / no\nignored").as_deref(), Some("low"));
        assert_eq!(pick("ready\nplease Allow push? later\nyes / no").as_deref(), Some("low"));
    }

    #[test]
    fn manifest_validation_rejects_bad_manifests() {
        for bad in [
            "id = \"x\"\n",
            "id = \"x\"\n[[rules]]\nid = \"r\"\nstate = \"idle\"\nregion = \"middle\"\ncontains = [\"a\"]\n",
            "id = \"x\"\n[[rules]]\nid = \"r\"\nstate = \"idle\"\nregex = [\"(\"]\n",
            "id = \"x\"\n[[rules]]\nid = \"r\"\nstate = \"idle\"\nunknown = 1\ncontains = [\"a\"]\n",
            "id = \"x\"\n[[rules]]\nid = \"r\"\nstate = \"idle\"\nskip_state_update = true\ncontains = [\"a\"]\n",
            "id = \"x\"\n[[rules]]\nid = \"r\"\nactivity = \"error_capacity\"\nstate = \"idle\"\ncontains = [\"a\"]\n",
        ] {
            assert!(load(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn osc_regions_read_their_own_inputs() {
        let detection = detect(
            "claude",
            DetectionInput {
                screen: "",
                osc_title: "",
                osc_progress: "4;0",
            },
        );
        assert_eq!(detection.map(|d| d.state), Some(AgentState::Idle));
    }

    #[test]
    fn screen_regions() {
        let screen = "a\n\nb\n────────\nc\n\nd\n";
        assert_eq!(bottom_non_empty_lines(screen, 2), "c\n\nd\n");
        assert_eq!(top_non_empty_lines(screen, 2), "a\n\nb\n");
        assert_eq!(after_last_horizontal_rule(screen), "c\n\nd\n");
        assert_eq!(bottom_lines(screen, 1), "d\n");
        let codex = "• did it\n› next\n";
        assert_eq!(after_last_prompt_marker(codex), "");
        assert_eq!(before_current_prompt_marker(codex), "• did it\n");
    }
}
