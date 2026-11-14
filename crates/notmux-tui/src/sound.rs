//! Notification sounds, played by the local client (herdr's `[ui.sound]`):
//! a custom file when configured, else the platform's own sound. Playback
//! runs in the background and never blocks the UI.

use crate::config::Sound as SoundConfig;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Set to silence every sound (tests, scripts).
pub const DISABLE_ENV: &str = "NOTMUX_NO_SOUND";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    /// An agent finished.
    Done,
    /// An agent needs input.
    Request,
}

/// The file for `sound`: the specific path, the shared one, or none.
pub fn custom_path(config: &SoundConfig, sound: Sound) -> Option<PathBuf> {
    let specific = match sound {
        Sound::Done => config.done_path.clone(),
        Sound::Request => config.request_path.clone(),
    };
    specific.or_else(|| config.path.clone())
}

/// The platform's built-in sound for `sound`, when it exists.
fn builtin(sound: Sound) -> Option<PathBuf> {
    let candidates: &[&str] = if cfg!(target_os = "macos") {
        match sound {
            Sound::Done => &["/System/Library/Sounds/Glass.aiff"],
            Sound::Request => &["/System/Library/Sounds/Ping.aiff"],
        }
    } else if cfg!(windows) {
        match sound {
            Sound::Done => &[r"C:\Windows\Media\Windows Notify System Generic.wav"],
            Sound::Request => &[r"C:\Windows\Media\Windows Notify Messaging.wav"],
        }
    } else {
        match sound {
            Sound::Done => &["/usr/share/sounds/freedesktop/stereo/complete.oga"],
            Sound::Request => &["/usr/share/sounds/freedesktop/stereo/message.oga"],
        }
    };
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

pub fn play(config: &SoundConfig, sound: Sound) {
    if std::env::var_os(DISABLE_ENV).is_some() || cfg!(test) {
        return;
    }
    let custom = custom_path(config, sound);
    std::thread::spawn(move || {
        if let Some(path) = custom
            && play_file(&path)
        {
            return;
        }
        if let Some(path) = builtin(sound) {
            play_file(&path);
        }
    });
}

/// Run the first available player; `true` when one played the file.
fn play_file(path: &Path) -> bool {
    let players: Vec<(String, Vec<String>)> = if cfg!(target_os = "macos") {
        vec![("afplay".into(), vec![])]
    } else if cfg!(windows) {
        let script = format!(
            "Add-Type -AssemblyName presentationCore; $p = New-Object System.Windows.Media.MediaPlayer; \
             $p.Open([uri]'{}'); $p.Play(); Start-Sleep -Seconds 3",
            path.display().to_string().replace('\'', "''")
        );
        vec![(
            "powershell.exe".into(),
            vec!["-NoProfile".into(), "-NonInteractive".into(), "-Command".into(), script],
        )]
    } else {
        // Not bare aplay: it does not decode mp3.
        vec![
            ("paplay".into(), vec![]),
            ("pw-play".into(), vec![]),
            ("ffplay".into(), vec!["-nodisp".into(), "-autoexit".into(), "-loglevel".into(), "quiet".into()]),
            ("mpg123".into(), vec!["-q".into()]),
            ("mpv".into(), vec!["--no-video".into(), "--really-quiet".into()]),
        ]
    };
    for (program, args) in players {
        let mut command = Command::new(&program);
        command.args(&args);
        if !cfg!(windows) {
            command.arg(path);
        }
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if status.is_ok_and(|s| s.success()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specific_paths_win_over_the_shared_one() {
        let mut config = SoundConfig::default();
        assert_eq!(custom_path(&config, Sound::Done), None);
        config.path = Some(PathBuf::from("/a.mp3"));
        config.request_path = Some(PathBuf::from("/r.mp3"));
        assert_eq!(custom_path(&config, Sound::Done), Some(PathBuf::from("/a.mp3")));
        assert_eq!(custom_path(&config, Sound::Request), Some(PathBuf::from("/r.mp3")));
        assert!(config.plays_for("claude"));
        assert!(!config.plays_for("droid"));
    }
}
