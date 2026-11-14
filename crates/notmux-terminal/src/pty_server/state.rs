//! What the server keeps on disk so terminals can be restored after the
//! server or the machine restarted: one JSON manifest (terminals, client
//! layouts) and one file of recent output per terminal.
//!
//! A restored terminal is started again by a client, with that client's
//! current environment — never with an environment saved here.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedState {
    pub version: u32,
    #[serde(default)]
    pub layouts: BTreeMap<String, String>,
    #[serde(default)]
    pub terminals: Vec<SavedTerminal>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedTerminal {
    pub terminal_id: String,
    pub seq: u64,
    pub cwd: Option<String>,
    /// Empty: the login shell.
    pub argv: Vec<String>,
    pub command: String,
    pub cols: u16,
    pub rows: u16,
    /// Byte offset at the end of the saved output.
    pub offset: u64,
}

pub struct StateFiles {
    manifest: PathBuf,
    replay_dir: PathBuf,
}

impl StateFiles {
    /// Files next to the socket: `<socket stem>.state.json` and
    /// `<socket stem>.replay/`.
    pub fn beside(socket: &Path) -> Self {
        Self {
            manifest: socket.with_extension("state.json"),
            replay_dir: socket.with_extension("replay"),
        }
    }

    pub fn load(&self) -> SavedState {
        let Ok(text) = std::fs::read_to_string(&self.manifest) else {
            return SavedState::default();
        };
        match serde_json::from_str::<SavedState>(&text) {
            Ok(state) if state.version == STATE_VERSION => state,
            Ok(state) => {
                log::warn!("server: ignoring state version {}", state.version);
                SavedState::default()
            }
            Err(e) => {
                log::warn!("server: unreadable state {}: {e}", self.manifest.display());
                SavedState::default()
            }
        }
    }

    /// Write atomically (temp file + rename), so a crash never leaves a
    /// half-written manifest.
    pub fn save(&self, state: &SavedState) -> std::io::Result<()> {
        let mut state = state.clone();
        state.version = STATE_VERSION;
        let json = serde_json::to_vec_pretty(&state).map_err(std::io::Error::other)?;
        write_atomic(&self.manifest, &json)
    }

    fn replay_path(&self, terminal_id: &str) -> Option<PathBuf> {
        // Ids come from clients: only plain names, never paths.
        let safe = !terminal_id.is_empty()
            && terminal_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        safe.then(|| self.replay_dir.join(format!("{terminal_id}.bin")))
    }

    pub fn save_replay(&self, terminal_id: &str, bytes: &[u8]) -> std::io::Result<()> {
        let Some(path) = self.replay_path(terminal_id) else {
            return Ok(());
        };
        std::fs::create_dir_all(&self.replay_dir)?;
        write_atomic(&path, bytes)
    }

    pub fn load_replay(&self, terminal_id: &str) -> Vec<u8> {
        self.replay_path(terminal_id)
            .and_then(|p| std::fs::read(p).ok())
            .unwrap_or_default()
    }

    pub fn remove_replay(&self, terminal_id: &str) {
        if let Some(path) = self.replay_path(terminal_id) {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Forget everything (after an explicit stop).
    pub fn clear(&self) {
        let _ = std::fs::remove_file(&self.manifest);
        let _ = std::fs::remove_dir_all(&self.replay_dir);
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_socket(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nmx-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir.join("notmux.sock")
    }

    #[test]
    fn manifest_and_replay_roundtrip() -> std::io::Result<()> {
        let files = StateFiles::beside(&temp_socket("roundtrip"));
        let mut state = SavedState::default();
        state.layouts.insert("tui".into(), "{\"tabs\":[]}".into());
        state.terminals.push(SavedTerminal {
            terminal_id: "abc-1".into(),
            seq: 3,
            cwd: Some("/tmp".into()),
            argv: vec!["claude".into()],
            command: "claude".into(),
            cols: 100,
            rows: 30,
            offset: 42,
        });
        files.save(&state)?;
        files.save_replay("abc-1", b"history")?;
        let loaded = files.load();
        assert_eq!(loaded.layouts, state.layouts);
        assert_eq!(loaded.terminals, state.terminals);
        assert_eq!(files.load_replay("abc-1"), b"history");
        files.clear();
        assert_eq!(files.load(), SavedState::default());
        Ok(())
    }

    #[test]
    fn terminal_ids_cannot_escape_the_replay_dir() -> std::io::Result<()> {
        let files = StateFiles::beside(&temp_socket("escape"));
        files.save_replay("../evil", b"x")?;
        assert!(files.replay_path("../evil").is_none());
        assert!(files.load_replay("../evil").is_empty());
        Ok(())
    }

    #[test]
    fn a_corrupt_manifest_loads_as_empty() -> std::io::Result<()> {
        let socket = temp_socket("corrupt");
        let files = StateFiles::beside(&socket);
        std::fs::write(socket.with_extension("state.json"), b"{not json")?;
        assert_eq!(files.load(), SavedState::default());
        Ok(())
    }
}
