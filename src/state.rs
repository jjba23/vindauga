// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! What survives a restart.
//!
//! Two small files under `$XDG_STATE_HOME/vindauga`:
//!
//! - `ui.json` holds the choices a person made *in the window* (theme, accent,
//!   snapping, automatic apply, the screen-contents preview) and the window's
//!   own size.  The settings file provides the starting values; what the window
//!   remembers wins afterwards, because it is the more recent instruction.
//! - `layout.json` holds the last arrangement that was kept, so `vindauga
//!   restore` can put a dock's two screens back at login.  A compositor forgets
//!   a runtime change at logout; this is the file that remembers it.  Applying
//!   does not write it until Keep, so a reverted layout is never restored.
//!
//! Neither is configuration: deleting either one is safe and returns the
//! studio to its settings file and defaults.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::model::Layout;
use crate::{Settings, Theme};

/// `$XDG_STATE_HOME`, or `~/.local/state`.
pub fn state_directory() -> PathBuf {
    if let Some(directory) = std::env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(directory).join("vindauga");
    }

    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".local/state/vindauga");
    }

    PathBuf::from(".vindauga")
}

pub fn ui_path() -> PathBuf {
    state_directory().join("ui.json")
}

pub fn layout_path() -> PathBuf {
    state_directory().join("layout.json")
}

/// The window's remembered choices.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiState {
    pub theme: Option<Theme>,
    pub accent: Option<String>,
    pub snap: Option<bool>,
    pub grid: Option<u32>,
    pub confirm_seconds: Option<u32>,
    pub show_all_modes: Option<bool>,
    pub identify_seconds: Option<u32>,
    /// Whether the canvas draws a capture of each display's contents.  Off by
    /// default: it runs grim, and a screenshot of the desktop is a choice.
    pub preview: Option<bool>,
    /// Whether an edit is applied after a short pause.  Apply still offers its
    /// Keep/Revert countdown, so this is not a way around the safety net.
    pub auto_apply: Option<bool>,
    /// Whether the first Keep has already offered to restore at login.  Once
    /// set, turning the feature off is a choice the window respects.
    pub login_restore_offered: Option<bool>,
    pub window_width: Option<i32>,
    pub window_height: Option<i32>,
    pub selected: Option<String>,
}

impl UiState {
    /// Read what the window remembers, or nothing when the file is absent or
    /// unreadable.  A state file is a convenience, never a reason not to start.
    pub fn load() -> Self {
        std::fs::read(ui_path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = write_json(&ui_path(), self);
    }

    /// The effective settings: the file, with the window's remembered choices
    /// on top.
    pub fn apply(&self, mut settings: Settings) -> Settings {
        if let Some(theme) = self.theme {
            settings.theme = theme;
        }

        if let Some(accent) = &self.accent
            && let Some(colour) = crate::normalize_colour(accent)
        {
            settings.accent = colour;
        }

        if let Some(snap) = self.snap {
            settings.snap = snap;
        }

        if let Some(grid) = self.grid {
            settings.grid = grid;
        }

        if let Some(seconds) = self.confirm_seconds {
            settings.confirm_seconds = seconds;
        }

        if let Some(show) = self.show_all_modes {
            settings.show_all_modes = show;
        }

        if let Some(seconds) = self.identify_seconds {
            settings.identify_seconds = seconds;
        }

        settings.normalized()
    }

    /// The reverse: the settings a window is showing, made rememberable.
    pub fn remember(&mut self, settings: &Settings) {
        self.theme = Some(settings.theme);
        self.accent = Some(settings.accent.clone());
        self.snap = Some(settings.snap);
        self.grid = Some(settings.grid);
        self.confirm_seconds = Some(settings.confirm_seconds);
        self.show_all_modes = Some(settings.show_all_modes);
        self.identify_seconds = Some(settings.identify_seconds);
    }
}

/// The last arrangement that was kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedLayout {
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub saved_at: u64,
    #[serde(default)]
    pub layout: Layout,
}

impl SavedLayout {
    pub fn load() -> Option<Self> {
        let saved: Self = serde_json::from_slice(&std::fs::read(layout_path()).ok()?).ok()?;

        if saved.layout.is_empty() {
            None
        } else {
            Some(saved)
        }
    }

    pub fn new(backend: &str, layout: Layout) -> Self {
        Self {
            backend: backend.to_owned(),
            saved_at: now(),
            layout,
        }
    }

    pub fn save(&self) -> Result<(), String> {
        write_json(&layout_path(), self)
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Write JSON beside its destination and rename it into place, so a crash
/// halfway through a save leaves the previous file rather than half of two.
fn write_json<T: Serialize>(path: &std::path::Path, value: &T) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| format!("{} has no directory", path.display()))?;

    std::fs::create_dir_all(directory)
        .map_err(|error| format!("could not create {}: {error}", directory.display()))?;

    let temporary = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;

    std::fs::write(&temporary, bytes)
        .map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
    std::fs::rename(&temporary, path)
        .map_err(|error| format!("could not replace {}: {error}", path.display()))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_directory_is_under_xdg_state_home() {
        assert!(state_directory().ends_with("vindauga"));
        assert!(ui_path().ends_with("ui.json"));
        assert!(layout_path().ends_with("layout.json"));
    }

    #[test]
    fn remembered_choices_win_over_the_file() {
        let ui = UiState {
            theme: Some(Theme::Light),
            grid: Some(24),
            ..UiState::default()
        };
        let settings = ui.apply(Settings::default());

        assert_eq!(settings.theme, Theme::Light);
        assert_eq!(settings.grid, 24);
        assert_eq!(settings.accent, Settings::default().accent);
    }

    #[test]
    fn an_empty_state_changes_nothing() {
        assert_eq!(
            UiState::default().apply(Settings::default()),
            Settings::default()
        );
    }

    #[test]
    fn preview_and_auto_apply_survive_a_round_trip() {
        let ui = UiState {
            preview: Some(true),
            auto_apply: Some(true),
            ..UiState::default()
        };
        let bytes = serde_json::to_vec(&ui).unwrap();
        let back: UiState = serde_json::from_slice(&bytes).unwrap();

        assert_eq!(back, ui);
    }
}
