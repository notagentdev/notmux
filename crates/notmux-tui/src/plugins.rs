//! Plugins (herdr's plugin v1): a directory with a `notmux-plugin.toml`
//! manifest and commands NotMux can launch — actions, event hooks, startup
//! hooks, panes and link handlers. The whole `notmux` CLI is the plugin API
//! (`NOTMUX_BIN_PATH`). Plugins are linked from a local directory or
//! installed from GitHub (`owner/repo[/subdir]`), are global to the user and
//! keep their config and state in their own directories.
//!
//! ```toml
//! id = "example.layout"
//! name = "Layout"
//! version = "0.1.0"
//! min_notmux_version = "0.2.0"
//! platforms = ["linux", "macos", "windows"]
//!
//! [[build]]                      # GitHub installs only
//! command = ["npm", "ci"]
//!
//! [[startup]]                    # when a server starts
//! command = ["node", "restore.js"]
//!
//! [[actions]]
//! id = "apply"
//! title = "Apply layout"
//! command = ["node", "apply.js"]
//!
//! [[events]]                     # pane.created, pane.exited, pane.closed,
//! on = "pane.agent_detected"     # pane.agent_detected, agent.state_changed,
//! command = ["./notify.sh"]      # worktree.created
//!
//! [[panes]]
//! id = "board"
//! title = "Board"
//! placement = "popup"            # overlay (default) | popup | split | tab | zoomed
//! width = "80%"
//! command = ["board"]
//!
//! [[link_handlers]]              # ctrl+click on a matching URL in a pane
//! id = "issue"
//! pattern = "^https://github\\.com/.+/issues/[0-9]+$"
//! action = "apply"
//! ```

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use toml_edit::{DocumentMut, Item};

pub const MANIFEST: &str = "notmux-plugin.toml";
pub const EVENTS: &[&str] = &[
    "pane.created",
    "pane.exited",
    "pane.closed",
    "pane.agent_detected",
    "agent.state_changed",
    "worktree.created",
];

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Entrypoint {
    pub id: String,
    pub title: String,
    pub command: Vec<String>,
    pub platforms: Option<Vec<String>>,
    /// Actions: where they apply (`workspace`, `pane`, …).
    pub contexts: Vec<String>,
    /// Events: the event name.
    pub on: String,
    /// Panes: placement and size.
    pub placement: String,
    pub width: Option<String>,
    pub height: Option<String>,
    /// Link handlers: URL pattern and the action to run.
    pub pattern: String,
    pub action: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub min_version: String,
    pub description: Option<String>,
    pub platforms: Option<Vec<String>>,
    pub build: Vec<Entrypoint>,
    pub startup: Vec<Entrypoint>,
    pub actions: Vec<Entrypoint>,
    pub events: Vec<Entrypoint>,
    pub panes: Vec<Entrypoint>,
    pub link_handlers: Vec<Entrypoint>,
}

fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '_' | '-'))
}

fn valid_local_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '-'))
}

pub fn current_platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

fn strings(item: Option<&Item>) -> Option<Vec<String>> {
    let array = item?.as_array()?;
    Some(array.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
}

fn entries(doc: &DocumentMut, key: &str, problems: &mut Vec<String>) -> Vec<Entrypoint> {
    let Some(tables) = doc.get(key).and_then(Item::as_array_of_tables) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, t) in tables.iter().enumerate() {
        let text = |k: &str| t.get(k).and_then(Item::as_str).map(str::to_string);
        let size = |k: &str| {
            t.get(k).and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_integer().map(|n| n.to_string())))
        };
        let entry = Entrypoint {
            id: text("id").unwrap_or_default(),
            title: text("title").unwrap_or_default(),
            command: strings(t.get("command")).unwrap_or_default(),
            platforms: strings(t.get("platforms")),
            contexts: strings(t.get("contexts")).unwrap_or_default(),
            on: text("on").unwrap_or_default(),
            placement: text("placement").unwrap_or_else(|| "overlay".into()),
            width: size("width"),
            height: size("height"),
            pattern: text("pattern").unwrap_or_default(),
            action: text("action").unwrap_or_default(),
        };
        let at = format!("{key}[{i}]");
        let needs_id = matches!(key, "actions" | "panes" | "link_handlers");
        if needs_id && !valid_local_id(&entry.id) {
            problems.push(format!("{at}: id must be letters, digits, : _ - (no dots)"));
            continue;
        }
        if key != "link_handlers" && entry.command.is_empty() {
            problems.push(format!("{at}: command must be a non-empty argv list"));
            continue;
        }
        if key == "events" && !EVENTS.contains(&entry.on.as_str()) {
            problems.push(format!("{at}: unknown event {:?} ({})", entry.on, EVENTS.join(", ")));
            continue;
        }
        if key == "panes" && !matches!(entry.placement.as_str(), "overlay" | "popup" | "split" | "tab" | "zoomed") {
            problems.push(format!("{at}: unknown placement {:?}", entry.placement));
            continue;
        }
        if key == "link_handlers" && regex::Regex::new(&entry.pattern).is_err() {
            problems.push(format!("{at}: pattern is not a valid regular expression"));
            continue;
        }
        out.push(entry);
    }
    out
}

impl Manifest {
    pub fn parse(text: &str) -> Result<(Manifest, Vec<String>), String> {
        let doc = text.parse::<DocumentMut>().map_err(|e| format!("{MANIFEST}: {e}"))?;
        let text = |k: &str| doc.get(k).and_then(Item::as_str).map(str::to_string);
        let mut problems = Vec::new();
        let manifest = Manifest {
            id: text("id").ok_or("id is required")?,
            name: text("name").ok_or("name is required")?,
            version: text("version").ok_or("version is required")?,
            min_version: text("min_notmux_version").ok_or("min_notmux_version is required")?,
            description: text("description"),
            platforms: strings(doc.get("platforms")),
            build: entries(&doc, "build", &mut problems),
            startup: entries(&doc, "startup", &mut problems),
            actions: entries(&doc, "actions", &mut problems),
            events: entries(&doc, "events", &mut problems),
            panes: entries(&doc, "panes", &mut problems),
            link_handlers: entries(&doc, "link_handlers", &mut problems),
        };
        if !valid_plugin_id(&manifest.id) {
            return Err(format!("invalid plugin id {:?} (letters, digits, . : _ -)", manifest.id));
        }
        for handler in &manifest.link_handlers {
            if !manifest.actions.iter().any(|a| a.id == handler.action) {
                problems.push(format!("link handler {} names unknown action {:?}", handler.id, handler.action));
            }
        }
        if manifest.platforms.is_none() {
            problems.push("no top-level platforms declared".into());
        }
        Ok((manifest, problems))
    }

    pub fn load(dir: &Path) -> Result<(Manifest, Vec<String>), String> {
        let text = std::fs::read_to_string(dir.join(MANIFEST))
            .map_err(|e| format!("{}: {e}", dir.join(MANIFEST).display()))?;
        Self::parse(&text)
    }

    /// Whether `entry` (or the plugin) runs on this platform.
    pub fn runs_here(&self, entry: Option<&Entrypoint>) -> bool {
        let list = entry.and_then(|e| e.platforms.as_ref()).or(self.platforms.as_ref());
        list.is_none_or(|l| l.iter().any(|p| p == current_platform()))
    }
}

/// A registered plugin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Registered {
    pub id: String,
    pub root: PathBuf,
    /// GitHub shorthand for installed plugins; `None` when linked.
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

fn enabled() -> bool {
    true
}

/// The plugins directory and registry under the NotMux config directory.
#[derive(Clone, Debug)]
pub struct Plugins {
    pub base: PathBuf,
}

impl Plugins {
    pub fn new(config_dir: &Path) -> Self {
        Self {
            base: config_dir.join("plugins"),
        }
    }

    fn registry_path(&self) -> PathBuf {
        self.base.join("registry.json")
    }

    pub fn registered(&self) -> Vec<Registered> {
        std::fs::read_to_string(self.registry_path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, list: &[Registered]) -> Result<(), String> {
        std::fs::create_dir_all(&self.base).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        let tmp = self.registry_path().with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, self.registry_path()).map_err(|e| e.to_string())
    }

    pub fn config_dir(&self, id: &str) -> PathBuf {
        self.base.join("config").join(id)
    }

    pub fn state_dir(&self, id: &str) -> PathBuf {
        self.base.join("state").join(id)
    }

    pub fn logs_dir(&self, id: &str) -> PathBuf {
        self.state_dir(id).join("logs")
    }

    pub fn installs_dir(&self) -> PathBuf {
        self.base.join("installs")
    }

    /// Enabled plugins whose manifest loads, with it.
    pub fn loaded(&self) -> Vec<(Registered, Manifest)> {
        self.registered()
            .into_iter()
            .filter(|r| r.enabled)
            .filter_map(|r| Manifest::load(&r.root).ok().map(|(m, _)| (r, m)))
            .filter(|(_, m)| m.runs_here(None))
            .collect()
    }

    /// Register a plugin directory; checks the manifest and the version.
    pub fn register(&self, root: &Path, source: Option<String>, commit: Option<String>, version: &str) -> Result<Manifest, String> {
        let (manifest, _) = Manifest::load(root)?;
        if crate::version_newer(&manifest.min_version, version) {
            return Err(format!(
                "{} needs notmux {} or newer (this is {version})",
                manifest.id, manifest.min_version
            ));
        }
        let mut list = self.registered();
        if source.is_some() && list.iter().any(|r| r.id == manifest.id && r.source.is_none()) {
            return Err(format!("{} is linked locally; unlink it first", manifest.id));
        }
        list.retain(|r| r.id != manifest.id);
        list.push(Registered {
            id: manifest.id.clone(),
            root: root.to_path_buf(),
            source,
            commit,
            enabled: true,
        });
        std::fs::create_dir_all(self.config_dir(&manifest.id)).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(self.logs_dir(&manifest.id)).map_err(|e| e.to_string())?;
        self.save(&list)?;
        Ok(manifest)
    }

    pub fn unregister(&self, id_or_source: &str) -> Result<Registered, String> {
        let mut list = self.registered();
        let Some(pos) = list
            .iter()
            .position(|r| r.id == id_or_source || r.source.as_deref() == Some(id_or_source))
        else {
            return Err(format!("no plugin {id_or_source}"));
        };
        let removed = list.remove(pos);
        self.save(&list)?;
        Ok(removed)
    }

    /// Find `plugin.id.action` (the action id is after the last dot).
    pub fn action(&self, qualified: &str) -> Option<(Registered, Manifest, Entrypoint)> {
        let (plugin, action) = qualified.rsplit_once('.')?;
        let (r, m) = self.loaded().into_iter().find(|(r, _)| r.id == plugin)?;
        let a = m.actions.iter().find(|a| a.id == action && m.runs_here(Some(a)))?.clone();
        Some((r, m, a))
    }

    pub fn pane(&self, plugin: &str, id: &str) -> Option<(Registered, Manifest, Entrypoint)> {
        let (r, m) = self.loaded().into_iter().find(|(r, _)| r.id == plugin)?;
        let p = m.panes.iter().find(|p| p.id == id && m.runs_here(Some(p)))?.clone();
        Some((r, m, p))
    }

    /// The first link handler matching `url`, in plugin and manifest order.
    pub fn link_handler(&self, url: &str) -> Option<(Registered, Entrypoint, Entrypoint)> {
        for (r, m) in self.loaded() {
            for handler in m.link_handlers.iter().filter(|h| m.runs_here(Some(h))) {
                if regex::Regex::new(&handler.pattern).is_ok_and(|re| re.is_match(url))
                    && let Some(action) = m.actions.iter().find(|a| a.id == handler.action)
                {
                    return Some((r, handler.clone(), action.clone()));
                }
            }
        }
        None
    }

    /// The runtime environment of a plugin command.
    pub fn env(&self, plugin: &Registered, extra: &[(String, String)]) -> Vec<(String, String)> {
        let mut env = vec![
            ("NOTMUX_ENV".to_string(), "1".to_string()),
            ("NOTMUX_PLUGIN_ID".to_string(), plugin.id.clone()),
            ("NOTMUX_PLUGIN_ROOT".to_string(), plugin.root.to_string_lossy().into_owned()),
            ("NOTMUX_PLUGIN_CONFIG_DIR".to_string(), self.config_dir(&plugin.id).to_string_lossy().into_owned()),
            ("NOTMUX_PLUGIN_STATE_DIR".to_string(), self.state_dir(&plugin.id).to_string_lossy().into_owned()),
        ];
        if let Ok(exe) = std::env::current_exe() {
            env.push(("NOTMUX_BIN_PATH".to_string(), exe.to_string_lossy().into_owned()));
        }
        env.extend(extra.iter().cloned());
        env
    }

    /// Run a plugin command in the background, its output going to the
    /// plugin's log; `what` names the log.
    pub fn spawn(&self, plugin: &Registered, argv: &[String], extra: &[(String, String)], what: &str) -> Result<(), String> {
        let Some((program, args)) = argv.split_first() else {
            return Err("empty command".into());
        };
        let logs = self.logs_dir(&plugin.id);
        std::fs::create_dir_all(&logs).map_err(|e| e.to_string())?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let log_path = logs.join(format!("{stamp}-{}.log", what.replace(['/', ' '], "_")));
        let log = std::fs::File::create(&log_path).map_err(|e| e.to_string())?;
        let err = log.try_clone().map_err(|e| e.to_string())?;
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&plugin.root)
            .envs(self.env(plugin, extra))
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(err));
        command
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{}: {program}: {e}", plugin.id))
    }

    /// Run the hooks for `event` with its JSON payload.
    pub fn fire(&self, event: &str, payload: &serde_json::Value) {
        for (r, m) in self.loaded() {
            for hook in m.events.iter().filter(|e| e.on == event && m.runs_here(Some(e))) {
                let extra = [
                    ("NOTMUX_PLUGIN_EVENT".to_string(), event.to_string()),
                    ("NOTMUX_PLUGIN_EVENT_JSON".to_string(), payload.to_string()),
                ];
                if let Err(e) = self.spawn(&r, &hook.command, &extra, &format!("event-{event}")) {
                    log::warn!("plugin event hook: {e}");
                }
            }
        }
    }

    /// Run every enabled plugin's startup hooks (server start).
    pub fn startup(&self) {
        for (r, m) in self.loaded() {
            for hook in m.startup.iter().filter(|h| m.runs_here(Some(h))) {
                let extra = [("NOTMUX_PLUGIN_EVENT".to_string(), "startup".to_string())];
                if let Err(e) = self.spawn(&r, &hook.command, &extra, "startup") {
                    log::warn!("plugin startup hook: {e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
id = "example.layout"
name = "Layout"
version = "0.1.0"
min_notmux_version = "0.1.0"
platforms = ["linux", "macos", "windows"]

[[actions]]
id = "apply"
title = "Apply"
command = ["sh", "apply.sh"]

[[actions]]
id = "bad.id"
command = ["x"]

[[events]]
on = "pane.agent_detected"
command = ["sh", "hook.sh"]

[[events]]
on = "nope"
command = ["x"]

[[panes]]
id = "board"
placement = "popup"
width = "80%"
height = 20
command = ["board"]

[[link_handlers]]
id = "issue"
pattern = "^https://github\\.com/.+/issues/[0-9]+$"
action = "apply"
"#;

    #[test]
    fn manifests_parse_and_report_problems() -> Result<(), String> {
        let (m, problems) = Manifest::parse(SAMPLE)?;
        assert_eq!(m.id, "example.layout");
        assert_eq!(m.actions.len(), 1);
        assert_eq!(m.events.len(), 1);
        assert_eq!(m.panes[0].height.as_deref(), Some("20"));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(Manifest::parse("name = \"x\"").is_err());
        Ok(())
    }

    #[test]
    fn registry_links_finds_actions_and_link_handlers() -> Result<(), String> {
        let dir = std::env::temp_dir().join(format!("nmx-plugins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("plugin");
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        std::fs::write(root.join(MANIFEST), SAMPLE).map_err(|e| e.to_string())?;
        let plugins = Plugins::new(&dir.join("config"));
        plugins.register(&root, None, None, "0.2.1")?;
        assert!(plugins.action("example.layout.apply").is_some());
        assert!(plugins.action("example.layout.nope").is_none());
        assert!(plugins.pane("example.layout", "board").is_some());
        let found = plugins.link_handler("https://github.com/a/b/issues/7");
        assert_eq!(found.map(|(_, h, a)| (h.id, a.id)), Some(("issue".to_string(), "apply".to_string())));
        assert!(plugins.link_handler("https://example.com").is_none());
        // Too new a minimum version is refused.
        std::fs::write(root.join(MANIFEST), SAMPLE.replace("min_notmux_version = \"0.1.0\"", "min_notmux_version = \"9.0.0\""))
            .map_err(|e| e.to_string())?;
        assert!(plugins.register(&root, None, None, "0.2.1").is_err());
        assert_eq!(plugins.unregister("example.layout").map(|r| r.id), Ok("example.layout".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
