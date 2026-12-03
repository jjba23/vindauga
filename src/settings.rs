// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The studio's own settings: a Scheme file read by this program.
//!
//! A studio that is configured by another program can be handed a command
//! line; a studio that is started by the session reads its own Scheme.  This
//! module is that second path, and it needs no other program: libguile
//! evaluates `$XDG_CONFIG_HOME/vindauga/settings.scm` (or `--config PATH`),
//! `(vindauga config)` builds the alist, and [`from_alist`] turns it into the
//! studio's own [`Settings`].
//!
//! A missing settings file is not an error: the program has defaults and the
//! window can create the file when it is wanted.  A file that raises is
//! reported and the defaults are used, exactly as a key the file and this
//! build disagree about leaves that value at its default.

use std::path::{Path, PathBuf};

use crate::guile::{Guile, GuileError, SchemeValue, scheme_string_literal};
use crate::model::{Layout, Mode, Transform, Vrr};
use crate::{DisplayRule, ModeChoice, Output, Profile, Settings, Theme, normalize_colour};

/// The starter file the Options page writes when a person asks for one.
pub const EXAMPLE: &str = include_str!("../scheme/vindauga/settings.example.scm");

/// The settings file a session reads when no path is given.
pub fn default_config_path() -> PathBuf {
    config_directory().join("vindauga/settings.scm")
}

/// `$XDG_CONFIG_HOME`, or `~/.config` when it is unset.
pub fn config_directory() -> PathBuf {
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(directory);
    }

    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".config");
    }

    PathBuf::from(".")
}

/// The directory `(vindauga config)` may live in, most specific first.
///
/// Only paths the user or the installer chose: a packaged studio must not load
/// whatever happens to sit beside the caller, so the working directory is never
/// a candidate.
pub fn scheme_paths() -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(directory) =
        std::env::var_os("VINDAUGA_SCHEME_DIR").filter(|value| !value.is_empty())
    {
        candidates.push(PathBuf::from(directory));
    }

    if let Ok(executable) = std::env::current_exe()
        && let Some(bin) = executable.parent()
        && let Some(prefix) = bin.parent()
    {
        candidates.push(prefix.join("share/guile/site/3.0"));
    }

    // A development build finds the checkout's own Scheme, which is where the
    // language is written; a packaged build never has this path.
    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scheme"));

    candidates.push(PathBuf::from("/usr/share/guile/site/3.0"));

    let mut paths = Vec::new();

    for candidate in candidates {
        let directory = std::fs::canonicalize(&candidate).unwrap_or(candidate);

        if directory.is_dir() && !paths.contains(&directory) {
            paths.push(directory);
        }
    }

    paths
}

/// Write the starter settings file, if there is not one already.  Answers
/// whether a file was written.
pub fn create_example(path: &Path) -> Result<bool, String> {
    if path.exists() {
        return Ok(false);
    }

    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory)
            .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
    }

    std::fs::write(path, EXAMPLE)
        .map_err(|error| format!("could not write {}: {error}", path.display()))?;

    Ok(true)
}

/// A Guile runtime with the studio's configuration language on its load path.
///
/// One is created per process: Guile is global and thread-affine, so the
/// settings reader is created on the main thread and lives as long as the
/// window does.
pub struct Config {
    guile: Guile,
}

impl Config {
    pub fn open() -> Result<Self, String> {
        let guile = Guile::init(&scheme_paths()).map_err(|error| describe("start Guile", error))?;

        Ok(Self { guile })
    }

    /// Read `config` and return what it describes.
    pub fn read(&self, config: &Path) -> Result<Settings, String> {
        if !config.is_file() {
            return Err(format!("no settings file at {}", config.display()));
        }

        // Every read starts from the defaults, so a file that no longer calls
        // `(vindauga!)` cannot keep the configuration the previous save asked
        // for.  Best effort: a build without the Scheme module reports that
        // from the load below, where the message can name the file.
        let _ = self.guile.reset_settings();

        self.guile
            .load(config)
            .map_err(|error| describe(&format!("read {}", config.display()), error))?;

        let value = self
            .guile
            .settings()
            .map_err(|error| describe("read the settings", error))?;

        match value {
            SchemeValue::Alist(entries) => Ok(from_alist(&entries)),
            // A settings file that evaluates to nothing is a studio with the
            // defaults; only a shape the reader cannot use is an error.
            SchemeValue::Other | SchemeValue::List(_) => Ok(Settings::default()),
            other => Err(format!(
                "(vindauga-settings) answered {} instead of an alist of settings",
                other.kind()
            )),
        }
    }

    /// Read a settings file when it exists, and answer the defaults when it
    /// does not.  A file that exists and raises is still an error, because a
    /// person who wrote one wants to know it is not being read.
    pub fn read_optional(&self, config: &Path) -> Result<Settings, String> {
        if config.is_file() {
            self.read(config)
        } else {
            Ok(Settings::default())
        }
    }
}

/// One `(vindauga config)` alist as the studio's own settings.
///
/// A key the language does not know is ignored, and a value of the wrong type
/// leaves that setting at its default: a settings file is a place to add a key
/// before the program learns it, not a contract that stops the window.
/// Values the module *does* know are checked in `scheme/vindauga/config.scm`,
/// where a typo can be reported with the list of names that would have worked.
pub fn from_alist(entries: &[(String, SchemeValue)]) -> Settings {
    let mut settings = Settings::default();

    for (key, value) in entries {
        match key.as_str() {
            "theme" => {
                if let Some(theme) = text(value).as_deref().and_then(Theme::parse) {
                    settings.theme = theme;
                }
            }
            "accent" => {
                if let Some(colour) = text(value).as_deref().and_then(normalize_colour) {
                    settings.accent = colour;
                }
            }
            "snap?" => {
                if let Some(snap) = flag(value) {
                    settings.snap = snap;
                }
            }
            "grid" => {
                if let Some(grid) = integer(value) {
                    settings.grid = grid;
                }
            }
            "confirm-seconds" => {
                if let Some(seconds) = integer(value) {
                    settings.confirm_seconds = seconds;
                }
            }
            "show-all-modes?" => {
                if let Some(show) = flag(value) {
                    settings.show_all_modes = show;
                }
            }
            "identify-seconds" => {
                if let Some(seconds) = integer(value) {
                    settings.identify_seconds = seconds;
                }
            }
            "default-profile" => {
                settings.default_profile = text(value);
            }
            "profiles" => {
                if let SchemeValue::List(items) = value {
                    settings.profiles = items.iter().filter_map(profile).collect();
                }
            }
            // A key this build does not know: the settings file is still valid.
            _ => {}
        }
    }

    settings.normalized()
}

fn profile(value: &SchemeValue) -> Option<Profile> {
    let SchemeValue::Alist(entries) = value else {
        return None;
    };
    let mut profile = Profile::default();

    for (key, value) in entries {
        match key.as_str() {
            "name" => profile.name = text(value)?,
            "disable-others?" => profile.disable_others = flag(value).unwrap_or(false),
            "displays" => {
                if let SchemeValue::List(displays) = value {
                    profile.displays = displays.iter().filter_map(display_rule).collect();
                }
            }
            _ => {}
        }
    }

    Some(profile)
}

fn display_rule(value: &SchemeValue) -> Option<DisplayRule> {
    let SchemeValue::Alist(entries) = value else {
        return None;
    };
    let mut connector = None;
    let mut rule = DisplayRule {
        connector: String::new(),
        enabled: None,
        mode: None,
        scale: None,
        transform: None,
        position: None,
        vrr: None,
        required: false,
    };

    for (key, value) in entries {
        match key.as_str() {
            "connector" => connector = text(value),
            "enabled?" => rule.enabled = flag(value),
            "mode" => {
                // The Scheme language has already checked the spelling.  An
                // alist made by hand has not, so an unreadable mode leaves the
                // display alone instead of silently asking for the preferred
                // mode and hiding the typo.
                let choice = text(value).and_then(|name| {
                    if name.eq_ignore_ascii_case("auto") || name.eq_ignore_ascii_case("preferred") {
                        Some(ModeChoice::Auto)
                    } else {
                        Mode::parse(&name).map(ModeChoice::Fixed)
                    }
                });

                rule.mode = choice;
            }
            "scale" => rule.scale = number(value),
            "transform" => rule.transform = text(value).as_deref().and_then(Transform::parse),
            "position" => rule.position = position(value),
            "vrr" => rule.vrr = vrr(value),
            "required?" => rule.required = flag(value).unwrap_or(false),
            _ => {}
        }
    }

    rule.connector = connector?;

    Some(rule)
}

fn flag(value: &SchemeValue) -> Option<bool> {
    match value {
        SchemeValue::Bool(flag) => Some(*flag),
        _ => None,
    }
}

/// A string or a symbol, which is how the language writes a name: `'off` for
/// a VRR mode and `"off"` for the same mode are one value.
fn text(value: &SchemeValue) -> Option<String> {
    match value {
        SchemeValue::Text(text) | SchemeValue::Symbol(text) => {
            Some(text.trim().to_owned()).filter(|text| !text.is_empty())
        }
        _ => None,
    }
}

fn number(value: &SchemeValue) -> Option<f64> {
    match value {
        SchemeValue::Integer(number) => Some(*number as f64),
        SchemeValue::Number(number) if number.is_finite() => Some(*number),
        _ => None,
    }
}

fn integer(value: &SchemeValue) -> Option<u32> {
    match value {
        SchemeValue::Integer(number) => u32::try_from((*number).clamp(0, i64::from(u32::MAX))).ok(),
        SchemeValue::Number(number) if number.is_finite() => {
            Some(number.clamp(0.0, f64::from(u32::MAX)) as u32)
        }
        _ => None,
    }
}

/// `(list 0 0)`, and the alist a hand-written file may use instead.
fn position(value: &SchemeValue) -> Option<(i32, i32)> {
    match value {
        SchemeValue::List(items) if items.len() == 2 => {
            Some((coordinate(&items[0])?, coordinate(&items[1])?))
        }
        SchemeValue::Alist(entries) => {
            let mut x = None;
            let mut y = None;

            for (key, value) in entries {
                match key.as_str() {
                    "x" => x = coordinate(value),
                    "y" => y = coordinate(value),
                    _ => {}
                }
            }

            Some((x?, y?))
        }
        _ => None,
    }
}

fn coordinate(value: &SchemeValue) -> Option<i32> {
    match value {
        SchemeValue::Integer(value) => i32::try_from(*value).ok(),
        SchemeValue::Number(value) if value.is_finite() => Some(*value as i32),
        _ => None,
    }
}

fn vrr(value: &SchemeValue) -> Option<Vrr> {
    match value {
        SchemeValue::Bool(flag) => Some(if *flag { Vrr::On } else { Vrr::Off }),
        other => text(other).as_deref().and_then(Vrr::parse),
    }
}

fn describe(what: &str, error: GuileError) -> String {
    format!("could not {what}: {error}")
}

/// The arrangement on screen as a `(profile ...)` form a settings file can
/// take, which is what `vindauga dump` prints.
pub fn layout_as_profile(layout: &Layout, outputs: &[Output], name: &str) -> String {
    let mut text = format!("(profile {}\n", scheme_string_literal(name));

    for output in outputs {
        let Some(state) = layout.get(&output.connector) else {
            continue;
        };
        let mode = match &state.mode {
            Some(mode) => scheme_string_literal(&mode.key()),
            None => "'auto".to_owned(),
        };

        text.push_str(&format!(
            "  (output {}\n\
             \x20   #:enabled? {}\n\
             \x20   #:mode {}\n\
             \x20   #:scale {}\n\
             \x20   #:transform '{}\n\
             \x20   #:position '({} . {})\n\
             \x20   #:vrr '{})\n",
            scheme_string_literal(&output.connector),
            if state.enabled { "#t" } else { "#f" },
            mode,
            float(state.scale),
            state.transform.name(),
            state.position.0,
            state.position.1,
            state.vrr.name(),
        ));
    }

    text.push_str(")\n");

    text
}

/// A declared profile as the Scheme form it was written as, so the window can
/// copy it back to a settings file.
pub fn profile_as_scheme(profile: &Profile) -> String {
    let mut text = format!("(profile {}", scheme_string_literal(&profile.name));

    if profile.disable_others {
        text.push_str("\n  #:disable-others? #t");
    }

    for display in &profile.displays {
        text.push_str(&format!(
            "\n  (output {}",
            scheme_string_literal(&display.connector)
        ));

        if let Some(enabled) = display.enabled {
            text.push_str(&format!(
                "\n    #:enabled? {}",
                if enabled { "#t" } else { "#f" }
            ));
        }

        if let Some(choice) = &display.mode {
            match choice {
                ModeChoice::Auto => text.push_str("\n    #:mode 'auto"),
                ModeChoice::Fixed(mode) => text.push_str(&format!(
                    "\n    #:mode {}",
                    scheme_string_literal(&mode.key())
                )),
            }
        }

        if let Some(scale) = display.scale {
            text.push_str(&format!("\n    #:scale {}", float(scale)));
        }

        if let Some(transform) = display.transform {
            text.push_str(&format!("\n    #:transform '{}", transform.name()));
        }

        if let Some(position) = display.position {
            text.push_str(&format!(
                "\n    #:position '({} . {})",
                position.0, position.1
            ));
        }

        if let Some(vrr) = display.vrr {
            text.push_str(&format!("\n    #:vrr '{}", vrr.name()));
        }

        if display.required {
            text.push_str("\n    #:required? #t");
        }

        text.push(')');
    }

    text.push_str(")\n");

    text
}

fn float(value: f64) -> String {
    let mut text = format!("{value:.4}");

    while text.ends_with('0') {
        text.pop();
    }

    if text.ends_with('.') {
        text.pop();
    }

    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_config_path_is_under_the_config_directory() {
        assert!(
            default_config_path()
                .to_string_lossy()
                .ends_with("vindauga/settings.scm")
        );
    }

    #[test]
    fn the_scheme_paths_never_include_the_working_directory() {
        for path in scheme_paths() {
            assert!(path.is_absolute(), "{} is relative", path.display());
        }
    }

    #[test]
    fn a_settings_file_that_says_nothing_keeps_the_defaults() {
        let settings = from_alist(&[]);

        assert_eq!(settings, Settings::default());
    }

    #[test]
    fn a_key_the_program_does_not_know_is_ignored() {
        let entries = vec![
            ("future-key".to_owned(), SchemeValue::Bool(true)),
            ("grid".to_owned(), SchemeValue::Integer(16)),
        ];

        assert_eq!(from_alist(&entries).grid, 16);
    }

    #[test]
    fn a_value_of_the_wrong_type_leaves_the_default() {
        let entries = vec![
            ("grid".to_owned(), SchemeValue::Text("coarse".to_owned())),
            ("theme".to_owned(), SchemeValue::Bool(true)),
        ];

        assert_eq!(from_alist(&entries).grid, Settings::default().grid);
        assert_eq!(from_alist(&entries).theme, Settings::default().theme);
    }

    #[test]
    fn a_profile_reads_its_displays() {
        let profile_value = SchemeValue::Alist(vec![
            ("name".to_owned(), SchemeValue::Text("desk".to_owned())),
            ("disable-others?".to_owned(), SchemeValue::Bool(true)),
            (
                "displays".to_owned(),
                SchemeValue::List(vec![SchemeValue::Alist(vec![
                    ("connector".to_owned(), SchemeValue::Text("DP-1".to_owned())),
                    (
                        "mode".to_owned(),
                        SchemeValue::Text("2560x1440@165".to_owned()),
                    ),
                    ("scale".to_owned(), SchemeValue::Number(1.25)),
                    ("transform".to_owned(), SchemeValue::Symbol("90".to_owned())),
                    (
                        "position".to_owned(),
                        SchemeValue::List(vec![
                            SchemeValue::Integer(0),
                            SchemeValue::Integer(1080),
                        ]),
                    ),
                    (
                        "vrr".to_owned(),
                        SchemeValue::Symbol("on-demand".to_owned()),
                    ),
                    ("required?".to_owned(), SchemeValue::Bool(true)),
                ])]),
            ),
        ]);
        let settings = from_alist(&[(
            "profiles".to_owned(),
            SchemeValue::List(vec![profile_value]),
        )]);

        let profile = settings.profile("desk").expect("the profile is read");

        assert!(profile.disable_others);
        assert_eq!(profile.displays.len(), 1);
        assert_eq!(profile.displays[0].connector, "DP-1");
        assert_eq!(profile.displays[0].scale, Some(1.25));
        assert_eq!(profile.displays[0].transform, Some(Transform::Rotate90));
        assert_eq!(profile.displays[0].position, Some((0, 1080)));
        assert_eq!(profile.displays[0].vrr, Some(Vrr::OnDemand));
        assert!(profile.displays[0].required);
        assert_eq!(
            profile.displays[0].mode,
            Some(ModeChoice::Fixed(Mode::new(2560, 1440, 165_000)))
        );
    }

    #[test]
    fn a_dump_is_a_profile_form_again() {
        let output = Output {
            connector: "DP-1".to_owned(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial: None,
            physical_mm: None,
            modes: vec![Mode::new(2560, 1440, 165_000)],
            current: Some(Mode::new(2560, 1440, 165_000)),
            enabled: true,
            position: (0, 0),
            scale: 1.0,
            transform: Transform::Normal,
            vrr: Vrr::Off,
            vrr_supported: false,
        };
        let mut layout = Layout::new();

        layout.insert("DP-1", output.state());

        let dumped = layout_as_profile(&layout, std::slice::from_ref(&output), "captured");

        assert!(dumped.starts_with("(profile \"captured\""));
        assert!(dumped.contains("(output \"DP-1\""));
        assert!(dumped.contains("#:mode \"2560x1440@165.000\""));
        assert!(dumped.contains("#:position '(0 . 0)"));
    }
}
