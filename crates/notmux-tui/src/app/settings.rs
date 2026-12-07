//! herdr's settings dialog (`client/shell/settings.rs`,
//! `settings_overlay.rs`): the sections as tabs, a list of choices in each,
//! `↵ apply` and `esc close`. The selected theme shows at once and esc
//! brings the old one back; a theme applied closes the dialog, the other
//! sections stay open. Choices are stored in `tui.toml`.

use super::*;
use notmux_agent_hooks::Integration;
use toml_edit::Value;

/// A section of the settings dialog (herdr's `ClientSettingsSection`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingsSection {
    Theme,
    Indicators,
    Sound,
    Toast,
    Integrations,
}

impl SettingsSection {
    pub(crate) const ALL: [Self; 5] = [Self::Theme, Self::Indicators, Self::Sound, Self::Toast, Self::Integrations];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::Indicators => "indicators",
            Self::Sound => "sound",
            Self::Toast => "toasts",
            Self::Integrations => "integrations",
        }
    }
}

/// The choices of the indicator, sound and toast sections (herdr's).
pub(crate) const INDICATOR_CHOICES: [&str; 2] = ["color dots  ● ● ● ○ ·", "distinct symbols  × ◐ ✓ ○ ·"];
pub(crate) const SOUND_CHOICES: [&str; 2] = ["on", "off"];
pub(crate) const TOAST_CHOICES: [&str; 4] = ["off", "inside notmux", "via terminal", "via system"];

/// The open settings dialog.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub(crate) section: SettingsSection,
    pub(crate) selected: usize,
    /// The theme when the dialog opened: marked, and back on esc.
    pub(crate) original_theme: String,
    /// The agents notmux installs hooks for, read when their section
    /// opens and after an install.
    pub(crate) integrations: Vec<Integration>,
    /// What the last install did (herdr's `integration_messages`).
    pub(crate) integration_messages: Vec<String>,
}

/// herdr's `install_recommended_integrations`: every agent that needs it,
/// a message each.
fn install_recommended(integrations: &[Integration], install: impl Fn(&str) -> Result<(), String>) -> Vec<String> {
    integrations
        .iter()
        .filter(|integration| integration.needs_install())
        .map(|integration| match install(integration.label) {
            Ok(()) => format!("installed {}", integration.label),
            Err(error) => format!("{}: {error}", integration.label),
        })
        .collect()
}

/// herdr's `normalized_theme_name`.
pub(crate) fn normalized_theme_name(name: &str) -> String {
    name.to_lowercase().replace([' ', '_'], "-")
}

fn theme_index(name: &str) -> usize {
    let normalized = normalized_theme_name(name);
    Palette::NAMES
        .iter()
        .position(|candidate| normalized_theme_name(candidate) == normalized)
        .unwrap_or(0)
}

fn toast_index(delivery: config::Delivery) -> usize {
    match delivery {
        config::Delivery::Off => 0,
        config::Delivery::Herdr => 1,
        config::Delivery::Terminal => 2,
        config::Delivery::System => 3,
    }
}

impl App {
    pub(super) fn open_settings(&mut self) {
        self.mode = Mode::Settings(Settings {
            section: SettingsSection::Theme,
            selected: theme_index(&self.config.theme.name),
            original_theme: self.config.theme.name.clone(),
            integrations: Vec::new(),
            integration_messages: Vec::new(),
        });
    }

    fn settings_selected_for(&self, section: SettingsSection) -> usize {
        match section {
            SettingsSection::Theme => theme_index(&self.config.theme.name),
            SettingsSection::Indicators => usize::from(self.config.ui.symbol_indicators),
            SettingsSection::Sound => usize::from(!self.config.ui.sound.enabled),
            SettingsSection::Toast => toast_index(self.config.ui.toast.delivery),
            SettingsSection::Integrations => 0,
        }
    }

    pub(crate) fn settings_choice_count(settings: &Settings) -> usize {
        match settings.section {
            SettingsSection::Theme => Palette::NAMES.len(),
            SettingsSection::Indicators => INDICATOR_CHOICES.len(),
            SettingsSection::Sound => SOUND_CHOICES.len(),
            SettingsSection::Toast => TOAST_CHOICES.len(),
            SettingsSection::Integrations => settings.integrations.len(),
        }
    }

    fn select_settings_section(&self, settings: &mut Settings, section: SettingsSection) {
        settings.section = section;
        settings.selected = self.settings_selected_for(section);
        // herdr asks for the list each time the section opens.
        if section == SettingsSection::Integrations {
            settings.integrations = notmux_agent_hooks::integrations();
            settings.integration_messages.clear();
        }
    }

    fn move_settings_section(&self, settings: &mut Settings, delta: isize) {
        let all = SettingsSection::ALL;
        let current = all.iter().position(|s| *s == settings.section).unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(all.len() as isize) as usize;
        if let Some(section) = all.get(next) {
            self.select_settings_section(settings, *section);
        }
    }

    /// Select choice `index` (clamped); a theme shows at once.
    fn select_settings_choice(&mut self, settings: &mut Settings, index: usize) {
        let count = Self::settings_choice_count(settings);
        settings.selected = index.min(count.saturating_sub(1));
        if settings.section == SettingsSection::Theme {
            self.preview_theme(settings.selected);
        }
    }

    fn move_settings_selection(&mut self, settings: &mut Settings, delta: isize) {
        let count = Self::settings_choice_count(settings) as isize;
        let index = (settings.selected as isize + delta).clamp(0, (count - 1).max(0)) as usize;
        self.select_settings_choice(settings, index);
    }

    fn preview_theme(&mut self, index: usize) {
        if let Some(name) = Palette::NAMES.get(index) {
            self.config.theme.name = (*name).to_string();
            self.palette = self.config.palette();
        }
    }

    /// Close the dialog; the theme it opened with comes back.
    fn cancel_settings(&mut self, settings: Settings) {
        self.config.theme.name = settings.original_theme;
        self.palette = self.config.palette();
        self.mode = Mode::Terminal;
    }

    /// Store the selected choice and load the config again. A theme closes
    /// the dialog; the other sections keep it open.
    fn apply_settings(&mut self, mut settings: Settings) {
        let selected = settings.selected;
        // herdr's `↵ install`: the agents that need it, then the list again.
        if settings.section == SettingsSection::Integrations {
            let messages = install_recommended(&settings.integrations, notmux_agent_hooks::install_integration);
            settings.integrations = notmux_agent_hooks::integrations();
            settings.integration_messages = messages;
            self.mode = Mode::Settings(settings);
            return;
        }
        let (path, value): (&[&str], Value) = match settings.section {
            SettingsSection::Theme => {
                let Some(name) = Palette::NAMES.get(selected) else {
                    self.mode = Mode::Settings(settings);
                    return;
                };
                (&["theme", "name"], Value::from(*name))
            }
            SettingsSection::Indicators => (
                &["ui", "status_indicators"],
                Value::from(if selected == 0 { "dots" } else { "symbols" }),
            ),
            SettingsSection::Sound => (&["ui", "sound", "enabled"], Value::from(selected == 0)),
            SettingsSection::Toast => (
                &["ui", "toast", "delivery"],
                Value::from(match selected {
                    0 => "off",
                    1 => "herdr",
                    2 => "terminal",
                    _ => "system",
                }),
            ),
            SettingsSection::Integrations => return,
        };
        if let Err(e) = self.config.save_setting(path, value) {
            self.say(format!("{} not saved: {e}", path.join(".")));
            self.mode = Mode::Settings(settings);
            return;
        }
        let problems = self.load_config_again();
        if !problems.is_empty() {
            self.say(problems.join(" · "));
        }
        if settings.section == SettingsSection::Theme {
            self.mode = Mode::Terminal;
        } else {
            self.mode = Mode::Settings(settings);
        }
    }

    pub(super) fn settings_key(&mut self, key: KeyEvent, mut settings: Settings) {
        let plain = key.modifiers.is_empty();
        match key.code {
            KeyCode::Esc => return self.cancel_settings(settings),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') if plain => {
                self.move_settings_section(&mut settings, 1)
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h')
                if key.modifiers.difference(KeyModifiers::SHIFT).is_empty() =>
            {
                self.move_settings_section(&mut settings, -1)
            }
            KeyCode::Up | KeyCode::Char('k') if plain => self.move_settings_selection(&mut settings, -1),
            KeyCode::Down | KeyCode::Char('j') if plain => self.move_settings_selection(&mut settings, 1),
            KeyCode::Enter | KeyCode::Char(' ') if plain => return self.apply_settings(settings),
            _ => {}
        }
        self.mode = Mode::Settings(settings);
    }

    /// A press while the dialog is open (herdr's): a tab selects its
    /// section, a choice is selected (and applied, but for a theme), the
    /// buttons apply or close, a press outside the dialog closes it.
    pub(super) fn settings_mouse(&mut self, at: Position, mut settings: Settings) {
        match self.hit_at(at) {
            Some(Hit::SettingsTab(section)) => self.select_settings_section(&mut settings, section),
            Some(Hit::SettingsChoice(index)) => {
                self.select_settings_choice(&mut settings, index);
                if settings.section != SettingsSection::Theme {
                    return self.apply_settings(settings);
                }
            }
            Some(Hit::SettingsApply) => return self.apply_settings(settings),
            Some(Hit::SettingsPanel) => {}
            // The close button, or a press outside the dialog.
            _ => return self.cancel_settings(settings),
        }
        self.mode = Mode::Settings(settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_names_match_however_they_are_written() {
        assert_eq!(normalized_theme_name("Catppuccin Latte"), "catppuccin-latte");
        assert_eq!(theme_index("catppuccin_latte"), theme_index("catppuccin-latte"));
        assert_eq!(theme_index("no such theme"), 0);
    }

    #[test]
    fn install_takes_only_the_agents_that_need_it() {
        use notmux_agent_hooks::IntegrationState;
        let integration = |label, available, state| Integration { label, available, state };
        let list = [
            integration("claude", true, IntegrationState::Current),
            integration("codex", true, IntegrationState::Outdated),
            integration("pi", true, IntegrationState::NotInstalled),
            integration("kimi", false, IntegrationState::NotInstalled),
        ];
        let messages = install_recommended(&list, |label| {
            if label == "pi" { Err("read-only".to_string()) } else { Ok(()) }
        });
        assert_eq!(messages, vec!["installed codex".to_string(), "pi: read-only".to_string()]);
    }

    #[test]
    fn every_toast_delivery_has_its_choice() {
        let all = [
            config::Delivery::Off,
            config::Delivery::Herdr,
            config::Delivery::Terminal,
            config::Delivery::System,
        ];
        let indices: Vec<usize> = all.iter().map(|d| toast_index(*d)).collect();
        assert_eq!(indices, vec![0, 1, 2, 3]);
        assert_eq!(TOAST_CHOICES.len(), all.len());
    }
}
