// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! A display configuration studio.
//!
//! vindauga reads the outputs a Wayland compositor reports, lets them be
//! arranged, scaled and mode-set in one window, and writes the result back
//! through the compositor's own protocol: niri's IPC socket, or the
//! `wlr-output-management` protocol that LabWC, Sway, River and Wayfire speak.
//! It has no compile-time dependency on a shell, and needs no shell to be
//! configured: it reads `$XDG_CONFIG_HOME/vindauga/settings.scm` itself,
//! evaluates it with libguile ([`guile`]), and turns the alist
//! `(vindauga config)` builds into [`Settings`].
//!
//! The parts that decide whether a layout is sane ([`model`], [`layout`]) are
//! pure; the parts that talk to a compositor are behind one trait
//! ([`backend`]); the parts that draw are one GTK window ([`ui`]).

use serde::{Deserialize, Serialize};

pub mod autostart;
pub mod backend;
pub mod editor;
pub mod guile;
pub mod identify;
pub mod layout;
pub mod model;
pub mod preview;
pub mod profile;
pub mod restore;
pub mod settings;
pub mod state;
pub mod transaction;
pub mod ui;

pub use model::{Layout, Mode, Output, State, Transform, Vrr};

/// The version this build reports, from the manifest that produced it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The GTK application id, shared by the window and the identify overlays.
pub const APPLICATION_ID: &str = "org.jointhefreeworld.vindauga";

/// The accent a fresh installation uses: a calm periwinkle that reads on both
/// a dark and a light background.
pub const DEFAULT_ACCENT: &str = "#7aa2f7";

pub const MIN_GRID: u32 = 0;
pub const MAX_GRID: u32 = 64;
pub const MIN_CONFIRM_SECONDS: u32 = 0;
pub const MAX_CONFIRM_SECONDS: u32 = 120;
pub const MIN_IDENTIFY_SECONDS: u32 = 1;
pub const MAX_IDENTIFY_SECONDS: u32 = 30;

/// Which palette the window uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Follow the desktop's own preference.
    #[default]
    Auto,
    Dark,
    Light,
}

impl Theme {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "auto" | "system" | "follow" => Some(Theme::Auto),
            "dark" | "night" => Some(Theme::Dark),
            "light" | "day" => Some(Theme::Light),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Theme::Auto => "auto",
            Theme::Dark => "dark",
            Theme::Light => "light",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Theme::Auto => "Follow the desktop",
            Theme::Dark => "Dark",
            Theme::Light => "Light",
        }
    }
}

/// The colours a settings file may name instead of writing hex.
const NAMED_COLOURS: &[(&str, &str)] = &[
    ("white", "#ffffff"),
    ("black", "#000000"),
    ("red", "#ff5f57"),
    ("orange", "#ff9f0a"),
    ("gold", "#ffd166"),
    ("yellow", "#ffd60a"),
    ("green", "#30d158"),
    ("teal", "#40c8c0"),
    ("cyan", "#64d2ff"),
    ("sky", "#5ac8fa"),
    ("blue", "#0a84ff"),
    ("purple", "#bf5af2"),
    ("pink", "#ff375f"),
    ("silver", "#c0c0c0"),
    ("grey", "#8e8e93"),
    ("gray", "#8e8e93"),
    ("slate", "#64748b"),
];

/// Read `#rgb`, `#rrggbb`, `#rrggbbaa` or one of the names above, and answer
/// the hex the stylesheet can use.
pub fn normalize_colour(text: &str) -> Option<String> {
    let trimmed = text.trim();

    if let Some(body) = trimmed.strip_prefix('#') {
        if !body.chars().all(|character| character.is_ascii_hexdigit()) {
            return None;
        }

        return match body.len() {
            3 => Some(
                format!(
                    "#{}",
                    body.chars()
                        .flat_map(|character| [character, character])
                        .collect::<String>()
                )
                .to_ascii_lowercase(),
            ),
            6 | 8 => Some(trimmed.to_ascii_lowercase()),
            _ => None,
        };
    }

    NAMED_COLOURS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(trimmed))
        .map(|(_, hex)| (*hex).to_owned())
}

/// How a profile names a mode: ask for the preferred one, or name one.
#[derive(Clone, Debug, PartialEq)]
pub enum ModeChoice {
    Auto,
    Fixed(Mode),
}

/// One display's rule in a profile.  A key that is absent leaves that part of
/// the display as it is, which is what makes a profile for a dock that only
/// says "eDP-1 off, DP-1 on" possible.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayRule {
    pub connector: String,
    pub enabled: Option<bool>,
    pub mode: Option<ModeChoice>,
    pub scale: Option<f64>,
    pub transform: Option<Transform>,
    pub position: Option<(i32, i32)>,
    pub vrr: Option<Vrr>,
    /// The display must be connected for this profile to be applied.  Rules
    /// are optional unless `#:required? #t` says otherwise; a missing required
    /// dock blocks an owning profile instead of disabling the rest of the desk.
    pub required: bool,
}

impl DisplayRule {
    /// This rule applied to one output's current state.
    pub fn apply(&self, output: &Output, mut state: State) -> State {
        if let Some(enabled) = self.enabled {
            state.enabled = enabled;
        }

        if let Some(choice) = &self.mode {
            state.mode = match choice {
                // A disabled head may have dropped its mode objects.  Keep the
                // mode already in the state (when there is one) rather than
                // turning a re-enable into a no-op.
                ModeChoice::Auto => output.resolve_mode(None).or_else(|| state.mode.clone()),
                // Keep a fixed request even when the output has no close
                // mode.  If modes are advertised, the layout is then refused
                // rather than silently switched to a different resolution;
                // if there are none, wlr can use set_custom_mode.
                ModeChoice::Fixed(wanted) => output
                    .resolve_mode(Some(wanted))
                    .or_else(|| Some(wanted.clone())),
            };
        }

        if let Some(scale) = self.scale {
            state.scale = scale.clamp(model::MIN_SCALE, model::MAX_SCALE);
        }

        if let Some(transform) = self.transform {
            state.transform = transform;
        }

        if let Some(position) = self.position {
            state.position = position;
        }

        if let Some(vrr) = self.vrr {
            state.vrr = if output.vrr_supported { vrr } else { Vrr::Off };
        }

        state
    }
}

/// A named arrangement a settings file declares.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Profile {
    pub name: String,
    /// Turn off every display the profile does not mention.
    pub disable_others: bool,
    pub displays: Vec<DisplayRule>,
}

impl Profile {
    /// This profile as a layout for the outputs that are connected now.
    ///
    /// Displays the profile does not mention keep what they have unless
    /// `disable_others` is set.  Rules for displays that are not connected are
    /// reported back instead of being an error here: a dock profile is written
    /// for a dock that is not plugged in right now.  This is the low-level
    /// layout resolution; callers that apply a profile must use
    /// [`profile::preflight`], which enforces `#:required? #t` rules.
    pub(crate) fn resolve(&self, outputs: &[Output]) -> (Layout, Vec<String>) {
        let mut layout = Layout::from_outputs(outputs);

        let mut missing = Vec::new();

        for rule in &self.displays {
            let Some(output) = outputs
                .iter()
                .find(|output| output.connector == rule.connector)
            else {
                missing.push(rule.connector.clone());
                continue;
            };
            let state = layout
                .get(&rule.connector)
                .cloned()
                .unwrap_or_else(|| output.state());

            layout.insert(rule.connector.clone(), rule.apply(output, state));
        }

        if self.disable_others {
            for output in outputs {
                let named = self
                    .displays
                    .iter()
                    .any(|rule| rule.connector == output.connector);

                if !named && let Some(state) = layout.get(&output.connector).cloned() {
                    layout.insert(
                        output.connector.clone(),
                        State {
                            enabled: false,
                            ..state
                        },
                    );
                }
            }
        }

        (layout, missing)
    }
}

/// Everything a settings file can say about the studio itself.  The layout is
/// not in here: a layout is what the window edits, and what a [`Profile`]
/// declares.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub theme: Theme,
    pub accent: String,
    pub snap: bool,
    /// The grid a dragged display falls onto, in logical pixels.  Zero turns
    /// grid snapping off.
    pub grid: u32,
    /// How long an applied layout waits for a person to keep it before it is
    /// reverted.  Zero keeps it immediately.
    pub confirm_seconds: u32,
    /// Show every mode, not just the ones a person would want.
    pub show_all_modes: bool,
    pub identify_seconds: u32,
    /// The profile `vindauga restore` applies when no name is given.
    pub default_profile: Option<String>,
    pub profiles: Vec<Profile>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            accent: DEFAULT_ACCENT.to_owned(),
            snap: true,
            grid: 8,
            confirm_seconds: 15,
            show_all_modes: false,
            identify_seconds: 3,
            default_profile: None,
            profiles: Vec::new(),
        }
    }
}

impl Settings {
    /// The accent as a hex string the stylesheet can interpolate.
    pub fn accent_colour(&self) -> String {
        normalize_colour(&self.accent).unwrap_or_else(|| DEFAULT_ACCENT.to_owned())
    }

    pub fn profile(&self, name: &str) -> Option<&Profile> {
        self.profiles.iter().find(|profile| profile.name == name)
    }

    pub fn profile_names(&self) -> Vec<&str> {
        self.profiles
            .iter()
            .map(|profile| profile.name.as_str())
            .collect()
    }

    /// The profile `restore` should use: the default one when it exists, else
    /// the first the file declares.
    pub fn default_profile(&self) -> Option<&Profile> {
        self.default_profile
            .as_deref()
            .and_then(|name| self.profile(name))
            .or_else(|| self.profiles.first())
    }

    /// Keep every value inside what the engine accepts.
    pub fn normalized(mut self) -> Self {
        self.accent = self.accent_colour();
        self.grid = self.grid.clamp(MIN_GRID, MAX_GRID);
        self.confirm_seconds = self
            .confirm_seconds
            .clamp(MIN_CONFIRM_SECONDS, MAX_CONFIRM_SECONDS);
        self.identify_seconds = self
            .identify_seconds
            .clamp(MIN_IDENTIFY_SECONDS, MAX_IDENTIFY_SECONDS);
        self.profiles
            .retain(|profile| !profile.name.trim().is_empty());
        self.profiles
            .dedup_by(|left, right| left.name == right.name);

        if self
            .default_profile
            .as_deref()
            .is_some_and(|name| self.profile(name).is_none())
        {
            self.default_profile = None;
        }

        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_read_every_spelling() {
        assert_eq!(normalize_colour("#7aa2f7"), Some("#7aa2f7".to_owned()));
        assert_eq!(normalize_colour("#AABBCC"), Some("#aabbcc".to_owned()));
        assert_eq!(normalize_colour("#abc"), Some("#aabbcc".to_owned()));
        assert_eq!(normalize_colour("gold"), Some("#ffd166".to_owned()));
        assert_eq!(normalize_colour("#12"), None);
        assert_eq!(normalize_colour("chartreuse"), None);
    }

    #[test]
    fn settings_keep_their_numbers_inside_the_bounds() {
        let settings = Settings {
            grid: 900,
            confirm_seconds: 900,
            identify_seconds: 0,
            accent: "not a colour".to_owned(),
            ..Settings::default()
        }
        .normalized();

        assert_eq!(settings.grid, MAX_GRID);
        assert_eq!(settings.confirm_seconds, MAX_CONFIRM_SECONDS);
        assert_eq!(settings.identify_seconds, MIN_IDENTIFY_SECONDS);
        assert_eq!(settings.accent, DEFAULT_ACCENT);
    }

    #[test]
    fn a_profile_leaves_the_displays_it_does_not_name_alone() {
        let outputs = vec![Output {
            connector: "eDP-1".to_owned(),
            description: "Laptop".to_owned(),
            make: String::new(),
            model: String::new(),
            serial: None,
            physical_mm: None,
            modes: vec![Mode::new(1920, 1080, 60_000)],
            current: Some(Mode::new(1920, 1080, 60_000)),
            enabled: true,
            position: (0, 0),
            scale: 1.0,
            transform: Transform::Normal,
            vrr: Vrr::Off,
            vrr_supported: false,
        }];
        let profile = Profile {
            name: "dock".to_owned(),
            disable_others: false,
            displays: vec![DisplayRule {
                connector: "DP-1".to_owned(),
                enabled: Some(true),
                mode: None,
                scale: Some(2.0),
                transform: None,
                position: None,
                vrr: None,
                required: false,
            }],
        };

        let (layout, missing) = profile.resolve(&outputs);

        assert!(layout.get("eDP-1").unwrap().enabled);
        assert_eq!(missing, vec!["DP-1".to_owned()]);
    }

    #[test]
    fn a_fixed_mode_can_bring_back_a_head_with_no_advertised_modes() {
        let output = Output {
            connector: "HDMI-A-1".to_owned(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial: None,
            physical_mm: None,
            modes: Vec::new(),
            current: None,
            enabled: false,
            position: (0, 0),
            scale: 1.0,
            transform: Transform::Normal,
            vrr: Vrr::Off,
            vrr_supported: false,
        };
        let profile = Profile {
            name: "wake".to_owned(),
            disable_others: false,
            displays: vec![DisplayRule {
                connector: "HDMI-A-1".to_owned(),
                enabled: Some(true),
                mode: Some(ModeChoice::Fixed(Mode::new(1920, 1080, 0))),
                scale: None,
                transform: None,
                position: Some((0, 0)),
                vrr: None,
                required: false,
            }],
        };

        let (layout, missing) = profile.resolve(std::slice::from_ref(&output));
        let state = layout.get("HDMI-A-1").unwrap();

        assert!(missing.is_empty());
        assert!(state.enabled);
        assert_eq!(state.mode, Some(Mode::new(1920, 1080, 0)));
    }

    #[test]
    fn a_profile_can_turn_off_everything_it_does_not_name() {
        let output = Output {
            connector: "eDP-1".to_owned(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial: None,
            physical_mm: None,
            modes: vec![Mode::new(1920, 1080, 60_000)],
            current: Some(Mode::new(1920, 1080, 60_000)),
            enabled: true,
            position: (0, 0),
            scale: 1.0,
            transform: Transform::Normal,
            vrr: Vrr::Off,
            vrr_supported: false,
        };
        let profile = Profile {
            name: "external".to_owned(),
            disable_others: true,
            displays: vec![],
        };

        let (layout, _) = profile.resolve(std::slice::from_ref(&output));

        assert!(!layout.get("eDP-1").unwrap().enabled);
    }
}
