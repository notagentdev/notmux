//! Persist a terminal's history to disk and seed it into the new terminal
//! after a restart, the way herdr does (`snapshot_history` /
//! `seed_history_ansi`): the body is the emulator's *rendered* content —
//! soft-wrapped rows joined into logical lines, styled with SGR, lines ended
//! by `\r\n` — not the raw PTY stream. Raw bytes carry width-dependent
//! redraws (zsh's PROMPT_SP padding, prompt repaints on every SIGWINCH) that
//! turn into garbage when replayed at any other width; rendered lines reflow
//! cleanly at every width. On restore the bytes feed the vte parser directly,
//! so the shell never sees them.
//!
//! Path layout: `{project_dir}/.notmux/scrollback/{snapshot_key}.snap`.

use std::path::{Path, PathBuf};

const SNAPSHOT_EXT: &str = "snap";
const SNAPSHOT_DIR: &str = ".notmux/scrollback";

/// File-format magic for notmux scrollback snapshots. Header layout:
///   [VRN5][u16 BE cols][u16 BE rows][u16 BE cwd_len][cwd_bytes...][history]
///
/// `cols`/`rows` are capture metadata for diagnostics only; the history is
/// width-independent and is not replayed at that size. `cwd` is the working
/// directory captured at quit time so the new shell starts where the last one
/// was.
///
/// `VRN5` intentionally invalidates earlier snapshots: `VRN4` held raw PTY
/// bytes, which replay into the garbled prompts described above. `VRNS`,
/// `VRN2` and `VRN3` were older formats.
const SNAPSHOT_MAGIC: &[u8; 4] = b"VRN5";
/// Fixed-size prefix: 4 magic + 2 cols + 2 rows + 2 cwd_len = 10 bytes.
const SNAPSHOT_FIXED_LEN: usize = 10;

/// Build the snapshot file key from a stable terminal slot id.
pub fn snapshot_key(slot_id: &str) -> String {
    slot_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn snapshot_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{}.{}", key, SNAPSHOT_EXT))
}

pub fn project_snapshot_dir(project_path: impl AsRef<Path>) -> PathBuf {
    project_path.as_ref().join(SNAPSHOT_DIR)
}

/// Wrap rendered history in a snapshot header. Empty history yields an empty
/// snapshot, which [`save`] treats as "delete".
pub fn encode(history: &[u8], cols: u16, rows: u16, cwd: Option<&str>) -> Vec<u8> {
    if history.is_empty() {
        return Vec::new();
    }

    let cwd_bytes: &[u8] = cwd.map(|s| s.as_bytes()).unwrap_or(&[]);
    let cwd_len_u16 = cwd_bytes.len().min(u16::MAX as usize) as u16;
    let cwd_bytes = &cwd_bytes[..cwd_len_u16 as usize];

    let mut out: Vec<u8> =
        Vec::with_capacity(SNAPSHOT_FIXED_LEN + cwd_bytes.len() + history.len());
    out.extend_from_slice(SNAPSHOT_MAGIC);
    out.extend_from_slice(&cols.to_be_bytes());
    out.extend_from_slice(&rows.to_be_bytes());
    out.extend_from_slice(&cwd_len_u16.to_be_bytes());
    out.extend_from_slice(cwd_bytes);
    out.extend_from_slice(history);
    out
}

/// Atomically write the captured bytes to `{dir}/{key}.snap`.
/// Empty input deletes any existing snapshot for this key.
pub fn save(dir: &Path, key: &str, bytes: &[u8]) -> std::io::Result<()> {
    let path = snapshot_path(dir, key);
    if bytes.is_empty() {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("snap.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Header-only metadata extracted from a snapshot file. Used by the
/// terminal-create path to read `cwd` *before* the PTY spawns, without
/// having to load the whole history (which is seeded later).
pub struct SnapshotMeta {
    pub original_cols: u16,
    pub original_rows: u16,
    pub cwd: Option<String>,
}

/// A loaded snapshot: the metadata plus the rendered history to seed.
pub struct LoadedSnapshot {
    pub original_cols: u16,
    pub original_rows: u16,
    pub cwd: Option<String>,
    pub bytes: Vec<u8>,
}

fn parse_header(raw: &[u8]) -> Option<(SnapshotMeta, usize)> {
    if raw.len() < SNAPSHOT_FIXED_LEN || &raw[..4] != SNAPSHOT_MAGIC {
        return None;
    }
    let original_cols = u16::from_be_bytes([raw[4], raw[5]]);
    let original_rows = u16::from_be_bytes([raw[6], raw[7]]);
    let cwd_len = u16::from_be_bytes([raw[8], raw[9]]) as usize;
    let body_start = SNAPSHOT_FIXED_LEN + cwd_len;
    if raw.len() < body_start {
        return None;
    }
    let cwd = if cwd_len == 0 {
        None
    } else {
        std::str::from_utf8(&raw[SNAPSHOT_FIXED_LEN..body_start])
            .ok()
            .map(|s| s.to_string())
    };
    Some((
        SnapshotMeta {
            original_cols,
            original_rows,
            cwd,
        },
        body_start,
    ))
}

/// Read just the snapshot header (no history) for callers that need `cwd`
/// before spawning the PTY. Returns `None` if the file is missing or has the
/// wrong magic.
pub fn peek_metadata(dir: &Path, key: &str) -> Option<SnapshotMeta> {
    let path = snapshot_path(dir, key);
    let mut buf = vec![0u8; SNAPSHOT_FIXED_LEN];
    use std::io::Read as _;
    let mut file = std::fs::File::open(&path).ok()?;
    file.read_exact(&mut buf).ok()?;
    let cwd_len = u16::from_be_bytes([buf[8], buf[9]]) as usize;
    if cwd_len > 0 {
        let mut cwd_buf = vec![0u8; cwd_len];
        file.read_exact(&mut cwd_buf).ok()?;
        buf.extend_from_slice(&cwd_buf);
    }
    parse_header(&buf).map(|(meta, _)| meta)
}

/// Read a snapshot if present and well-formed (correct magic). Snapshots in
/// older formats are silently rejected.
pub fn load(dir: &Path, key: &str) -> Option<LoadedSnapshot> {
    let path = snapshot_path(dir, key);
    let raw = std::fs::read(&path).ok()?;
    let (meta, body_start) = parse_header(&raw)?;
    let bytes = raw[body_start..].to_vec();
    if bytes.is_empty() {
        return None;
    }
    Some(LoadedSnapshot {
        original_cols: meta.original_cols,
        original_rows: meta.original_rows,
        cwd: meta.cwd,
        bytes,
    })
}

/// Delete the snapshot for `key` (silent on absence).
pub fn clear(dir: &Path, key: &str) {
    let _ = std::fs::remove_file(snapshot_path(dir, key));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("notmux-snapshot-{name}-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn encode_then_load_round_trips_history_and_cwd() -> std::io::Result<()> {
        let dir = temp_dir("roundtrip");
        let snapshot = encode(b"one\r\ntwo", 80, 24, Some("/tmp"));
        assert_eq!(&snapshot[..4], b"VRN5");
        save(&dir, "term", &snapshot)?;

        let loaded = load(&dir, "term");
        let _ = std::fs::remove_dir_all(&dir);
        let Some(loaded) = loaded else {
            panic!("snapshot should load");
        };
        assert_eq!(loaded.bytes, b"one\r\ntwo");
        assert_eq!(loaded.cwd.as_deref(), Some("/tmp"));
        assert_eq!((loaded.original_cols, loaded.original_rows), (80, 24));
        Ok(())
    }

    #[test]
    fn encode_of_empty_history_is_empty() {
        assert!(encode(b"", 80, 24, Some("/tmp")).is_empty());
    }

    #[test]
    fn load_rejects_older_formats() -> std::io::Result<()> {
        let dir = temp_dir("legacy");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(snapshot_path(&dir, "raw"), b"VRN4\0P\0\x18\0\0raw pty bytes")?;
        std::fs::write(snapshot_path(&dir, "grid"), b"VRNS\0P\0\x18\0\0legacy body")?;

        let raw = load(&dir, "raw");
        let grid = load(&dir, "grid");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(raw.is_none());
        assert!(grid.is_none());
        Ok(())
    }
}
