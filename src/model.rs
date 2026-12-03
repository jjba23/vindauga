// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! What a display is, independent of the compositor that reported it.
//!
//! A [`Mode`] is a resolution and a refresh rate; an [`Output`] is a connector
//! with the modes it accepts and the state it is in; a [`State`] is the state
//! the editor wants instead.  Nothing here talks to a compositor, draws a
//! widget or reads a settings file, so the arithmetic that decides whether a
//! layout is sane can be tested without a session.

use serde::{Deserialize, Serialize};

/// The scale factors a compositor accepts, kept to the range both supported
/// backends can express.
pub const MIN_SCALE: f64 = 0.5;
pub const MAX_SCALE: f64 = 4.0;

/// A compositor's output transform: a rotation and an optional reflection.
///
/// Niri and wlr-output-management name these differently in their own
/// vocabularies (`90` and `Rotate90`, `flipped-90` and `Flipped90`), so the
/// parser accepts every spelling and the model keeps one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transform {
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

impl Transform {
    pub const ALL: [Transform; 8] = [
        Transform::Normal,
        Transform::Rotate90,
        Transform::Rotate180,
        Transform::Rotate270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];

    /// Read a transform from any of the spellings the two backends use.
    pub fn parse(name: &str) -> Option<Self> {
        let normalized: String = name
            .chars()
            .filter(|character| character.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();

        match normalized.as_str() {
            "normal" | "none" | "0" => Some(Transform::Normal),
            "90" | "rotate90" | "rot90" => Some(Transform::Rotate90),
            "180" | "rotate180" | "rot180" => Some(Transform::Rotate180),
            "270" | "rotate270" | "rot270" => Some(Transform::Rotate270),
            "flipped" | "flip" | "flipped0" => Some(Transform::Flipped),
            "flipped90" | "rotate90flipped" | "flippedrotate90" => Some(Transform::Flipped90),
            "flipped180" | "rotate180flipped" | "flippedrotate180" => Some(Transform::Flipped180),
            "flipped270" | "rotate270flipped" | "flippedrotate270" => Some(Transform::Flipped270),
            _ => None,
        }
    }

    /// The name this project writes in a settings file and in `dump`.
    pub fn name(self) -> &'static str {
        match self {
            Transform::Normal => "normal",
            Transform::Rotate90 => "90",
            Transform::Rotate180 => "180",
            Transform::Rotate270 => "270",
            Transform::Flipped => "flipped",
            Transform::Flipped90 => "flipped-90",
            Transform::Flipped180 => "flipped-180",
            Transform::Flipped270 => "flipped-270",
        }
    }

    /// A short label for a segmented button.
    pub fn label(self) -> &'static str {
        match self {
            Transform::Normal => "0°",
            Transform::Rotate90 => "90°",
            Transform::Rotate180 => "180°",
            Transform::Rotate270 => "270°",
            Transform::Flipped => "0° ↔",
            Transform::Flipped90 => "90° ↔",
            Transform::Flipped180 => "180° ↔",
            Transform::Flipped270 => "270° ↔",
        }
    }

    /// The rotation in degrees, ignoring the reflection.
    pub fn degrees(self) -> u16 {
        match self {
            Transform::Normal | Transform::Flipped => 0,
            Transform::Rotate90 | Transform::Flipped90 => 90,
            Transform::Rotate180 | Transform::Flipped180 => 180,
            Transform::Rotate270 | Transform::Flipped270 => 270,
        }
    }

    /// Whether the logical width and height trade places.
    pub fn swaps_axes(self) -> bool {
        matches!(
            self,
            Transform::Rotate90
                | Transform::Rotate270
                | Transform::Flipped90
                | Transform::Flipped270
        )
    }

    pub fn is_flipped(self) -> bool {
        matches!(
            self,
            Transform::Flipped
                | Transform::Flipped90
                | Transform::Flipped180
                | Transform::Flipped270
        )
    }

    /// This transform with the reflection turned on or off, keeping the angle.
    pub fn with_flipped(self, flipped: bool) -> Self {
        match (self.degrees(), flipped) {
            (0, false) => Transform::Normal,
            (0, true) => Transform::Flipped,
            (90, false) => Transform::Rotate90,
            (90, true) => Transform::Flipped90,
            (180, false) => Transform::Rotate180,
            (180, true) => Transform::Flipped180,
            (_, false) => Transform::Rotate270,
            (_, true) => Transform::Flipped270,
        }
    }

    /// The transform at a quarter turn, used by the rotation buttons.
    pub fn rotated(self, degrees: u16) -> Self {
        self.turn_to(degrees).with_flipped(self.is_flipped())
    }

    fn turn_to(self, degrees: u16) -> Self {
        match degrees % 360 {
            0 => Transform::Normal,
            90 => Transform::Rotate90,
            180 => Transform::Rotate180,
            _ => Transform::Rotate270,
        }
    }
}

/// Variable refresh rate.  `OnDemand` is niri's third state; a compositor that
/// speaks wlr-output-management only has on and off.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Vrr {
    Off,
    On,
    OnDemand,
}

impl Vrr {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "off" | "disabled" | "disable" | "false" | "no" => Some(Vrr::Off),
            "on" | "enabled" | "enable" | "true" | "yes" | "always" => Some(Vrr::On),
            "on-demand" | "on_demand" | "ondemand" | "adaptive" | "auto" => Some(Vrr::OnDemand),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Vrr::Off => "off",
            Vrr::On => "on",
            Vrr::OnDemand => "on-demand",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Vrr::Off => "Off",
            Vrr::On => "Always on",
            Vrr::OnDemand => "On demand",
        }
    }

    pub fn is_on(self) -> bool {
        !matches!(self, Vrr::Off)
    }
}

/// One video mode: a resolution and the vertical refresh rate it runs at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Refresh rate in millihertz, the unit both protocols use.
    pub refresh_mhz: u32,
    #[serde(default)]
    pub preferred: bool,
}

impl Mode {
    pub fn new(width: u32, height: u32, refresh_mhz: u32) -> Self {
        Self {
            width,
            height,
            refresh_mhz,
            preferred: false,
        }
    }

    pub fn preferred(width: u32, height: u32, refresh_mhz: u32) -> Self {
        Self {
            width,
            height,
            refresh_mhz,
            preferred: true,
        }
    }

    /// Read `2560x1440`, `2560x1440@165`, `2560 × 1440 @ 59.999`.
    pub fn parse(text: &str) -> Option<Self> {
        let cleaned = text
            .to_ascii_lowercase()
            .replace(['×', '*'], "x")
            .replace(' ', "");
        let (size, refresh) = match cleaned.split_once('@') {
            Some((size, refresh)) => (size, Some(refresh)),
            None => (cleaned.as_str(), None),
        };
        let (width, height) = size.split_once('x')?;
        let width: u32 = width.parse().ok()?;
        let height: u32 = height.parse().ok()?;

        if width == 0 || height == 0 {
            return None;
        }

        let refresh_mhz = match refresh {
            Some(rate) => {
                let hertz: f64 = rate.parse().ok()?;

                if !(1.0..=1000.0).contains(&hertz) {
                    return None;
                }

                (hertz * 1000.0).round() as u32
            }
            None => 0,
        };

        Some(Self::new(width, height, refresh_mhz))
    }

    pub fn refresh_hz(&self) -> f64 {
        f64::from(self.refresh_mhz) / 1000.0
    }

    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub fn aspect(&self) -> f64 {
        f64::from(self.width) / f64::from(self.height)
    }

    /// `2560 × 1440`
    pub fn label(&self) -> String {
        format!("{} × {}", self.width, self.height)
    }

    /// `165 Hz`, `59.999 Hz`
    pub fn rate_label(&self) -> String {
        format!("{} Hz", Number::hertz(self.refresh_hz()))
    }

    /// `2560 × 1440 · 165 Hz`
    pub fn describe(&self) -> String {
        format!("{} · {}", self.label(), self.rate_label())
    }

    /// The spelling niri's command line and configuration accept.
    pub fn key(&self) -> String {
        if self.refresh_mhz == 0 {
            format!("{}x{}", self.width, self.height)
        } else {
            format!("{}x{}@{:.3}", self.width, self.height, self.refresh_hz())
        }
    }

    /// Whether this mode is the one a rule asked for: same pixels, and a
    /// refresh rate within 1.5 Hz of the one written down.  A settings file
    /// says `60`, the panel reports `59.999`.
    pub fn matches(&self, wanted: &Mode) -> bool {
        self.width == wanted.width
            && self.height == wanted.height
            && (wanted.refresh_mhz == 0 || self.refresh_mhz.abs_diff(wanted.refresh_mhz) <= 1_500)
    }

    /// The closest surviving mode to `wanted` in the same resolution family.
    pub fn closest<'a>(modes: &'a [Mode], wanted: &Mode) -> Option<&'a Mode> {
        modes
            .iter()
            .filter(|mode| mode.width == wanted.width && mode.height == wanted.height)
            .min_by_key(|mode| mode.refresh_mhz.abs_diff(wanted.refresh_mhz))
    }

    /// The niri spelling of a mode, from a compositor's own key.
    pub fn niri_key(width: u32, height: u32, refresh_mhz: u32) -> String {
        Self::new(width, height, refresh_mhz).key()
    }
}

impl PartialOrd for Mode {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Mode {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.pixels()
            .cmp(&other.pixels())
            .then(self.refresh_mhz.cmp(&other.refresh_mhz))
            .then(self.width.cmp(&other.width))
    }
}

/// One output as the compositor reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Output {
    /// `eDP-1`, `DP-1`, `HDMI-A-1`.
    pub connector: String,
    /// A human-readable description, when the compositor has one.
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub make: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub serial: Option<String>,
    /// Physical size in millimetres, when known.
    #[serde(default)]
    pub physical_mm: Option<(i32, i32)>,
    pub modes: Vec<Mode>,
    /// The mode in use, if the output is enabled.
    #[serde(default)]
    pub current: Option<Mode>,
    pub enabled: bool,
    pub position: (i32, i32),
    pub scale: f64,
    pub transform: Transform,
    pub vrr: Vrr,
    pub vrr_supported: bool,
}

impl Output {
    /// What to put in a heading: the description when there is one, the
    /// connector otherwise.
    pub fn title(&self) -> String {
        let description = self.description.trim();

        if description.is_empty() {
            self.connector.clone()
        } else {
            description.to_owned()
        }
    }

    /// The manufacturer and model, when the compositor named both.
    pub fn make_and_model(&self) -> String {
        match (self.make.trim(), self.model.trim()) {
            ("", "") => String::new(),
            ("", model) => model.to_owned(),
            (make, "") => make.to_owned(),
            (make, model) => format!("{make} {model}"),
        }
    }

    /// The mode the output would use if it were asked for no particular one.
    pub fn preferred_mode(&self) -> Option<&Mode> {
        self.modes
            .iter()
            .find(|mode| mode.preferred)
            .or_else(|| self.modes.iter().max())
    }

    /// The mode that is actually showing, falling back to the preferred one.
    pub fn effective_mode(&self) -> Option<&Mode> {
        self.current.as_ref().or_else(|| self.preferred_mode())
    }

    /// The state this output is in, as the editor models it.
    pub fn state(&self) -> State {
        State {
            enabled: self.enabled,
            mode: self.current.clone(),
            scale: self.scale,
            transform: self.transform,
            position: self.position,
            vrr: self.vrr,
        }
    }

    /// Distinct resolutions, largest first.
    pub fn resolutions(&self) -> Vec<(u32, u32)> {
        let mut resolutions: Vec<(u32, u32)> = self
            .modes
            .iter()
            .map(|mode| (mode.width, mode.height))
            .collect();

        resolutions.sort_by_key(|(width, height)| u64::from(*width) * u64::from(*height));
        resolutions.dedup();
        resolutions.reverse();

        resolutions
    }

    /// The modes at one resolution, fastest first.
    pub fn modes_at(&self, width: u32, height: u32) -> Vec<&Mode> {
        let mut modes: Vec<&Mode> = self
            .modes
            .iter()
            .filter(|mode| mode.width == width && mode.height == height)
            .collect();

        modes.sort_by_key(|mode| std::cmp::Reverse(mode.refresh_mhz));

        modes
    }

    /// The closest mode to `wanted` that this output actually has.
    ///
    /// A fixed request that the output does not offer is not silently turned
    /// into a different resolution: it stays absent so the caller can refuse
    /// the layout.  The one exception is an output with no advertised modes at
    /// all (a disabled head): the wlr backend can still pass that request to
    /// `set_custom_mode`.
    pub fn resolve_mode(&self, wanted: Option<&Mode>) -> Option<Mode> {
        match wanted {
            Some(wanted) => Mode::closest(&self.modes, wanted)
                .cloned()
                .or_else(|| self.modes.is_empty().then(|| wanted.clone())),
            None => self.preferred_mode().cloned(),
        }
    }
}

/// The state the editor wants one output to be in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub enabled: bool,
    /// `None` asks for the preferred mode.
    pub mode: Option<Mode>,
    pub scale: f64,
    pub transform: Transform,
    /// Position in the compositor's logical coordinate space.
    pub position: (i32, i32),
    pub vrr: Vrr,
}

impl State {
    /// This state with a mode that the output actually accepts.
    pub fn resolved(&self, output: &Output) -> State {
        let mut resolved = self.clone();

        resolved.mode = output.resolve_mode(self.mode.as_ref());
        resolved.scale = self.scale.clamp(MIN_SCALE, MAX_SCALE);
        // A disabled head can advertise no modes, but an explicitly enabled
        // state with a fixed mode can still bring it back (wlr uses a custom
        // mode for that).  Leave the decision to planned_screens/apply, which
        // can report a missing mode instead of silently keeping the head off.
        resolved.enabled = self.enabled;

        resolved
    }

    /// The size this state occupies in the logical layout.
    pub fn logical_size(&self) -> (i32, i32) {
        logical_size(self.mode.as_ref(), self.scale, self.transform)
    }

    /// `2560 × 1440 · 165 Hz` for the mode this state asks for.
    pub fn describe(&self) -> String {
        match &self.mode {
            Some(mode) => mode.describe(),
            None => "Preferred mode".to_owned(),
        }
    }
}

/// The logical extent of a mode at a scale, after a transform.
pub fn logical_size(mode: Option<&Mode>, scale: f64, transform: Transform) -> (i32, i32) {
    let Some(mode) = mode else {
        return (0, 0);
    };
    let (width, height) = if transform.swaps_axes() {
        (mode.height, mode.width)
    } else {
        (mode.width, mode.height)
    };
    let scale = if scale.is_finite() {
        scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        1.0
    };

    (
        (f64::from(width) / scale).round().max(1.0) as i32,
        (f64::from(height) / scale).round().max(1.0) as i32,
    )
}

/// A layout: what every output should be doing.  Missing outputs are left as
/// the compositor has them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub displays: std::collections::BTreeMap<String, State>,
}

impl Layout {
    pub fn new() -> Self {
        Self::default()
    }

    /// The arrangement the compositor is reporting now.  A layout only needs
    /// each output's connector and state, so every caller can take the same
    /// snapshot instead of rebuilding this loop.
    pub fn from_outputs(outputs: &[Output]) -> Self {
        let mut layout = Self::new();

        for output in outputs {
            layout.insert(output.connector.clone(), output.state());
        }

        layout
    }

    /// The part of this layout whose connectors are connected now.  A restore
    /// sends only these entries to the compositor: niri rejects an output it
    /// cannot find, while wlr simply ignores it.
    pub fn present(&self, outputs: &[Output]) -> Self {
        let mut layout = Self::new();

        for output in outputs {
            if let Some(state) = self.get(&output.connector) {
                layout.insert(output.connector.clone(), state.clone());
            }
        }

        layout
    }

    pub fn insert(&mut self, connector: impl Into<String>, state: State) {
        self.displays.insert(connector.into(), state);
    }

    pub fn get(&self, connector: &str) -> Option<&State> {
        self.displays.get(connector)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &State)> {
        self.displays.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.displays.is_empty()
    }

    /// The connector of the display sitting at the origin, which is what the
    /// interface calls the origin display.
    pub fn origin(&self) -> Option<&str> {
        self.displays
            .iter()
            .filter(|(_, state)| state.enabled)
            .min_by_key(|(_, state)| {
                (
                    state.position.0.unsigned_abs() + state.position.1.unsigned_abs(),
                    state.position.1,
                    state.position.0,
                )
            })
            .filter(|(_, state)| state.position == (0, 0))
            .map(|(connector, _)| connector.as_str())
    }
}

/// Whether two states put a display in the same place with the same mode,
/// scale, transform and VRR setting.  The `preferred` flag is not part of the
/// comparison: it describes how the mode was chosen, not what it is.
pub fn same_state(left: &State, right: &State) -> bool {
    left.enabled == right.enabled
        && left.scale == right.scale
        && left.transform == right.transform
        && left.position == right.position
        && left.vrr == right.vrr
        && match (&left.mode, &right.mode) {
            (Some(left), Some(right)) => {
                left.width == right.width
                    && left.height == right.height
                    && left.refresh_mhz == right.refresh_mhz
            }
            (None, None) => true,
            _ => false,
        }
}

/// Whether two layouts describe exactly the same set of displays in the same
/// states.
pub fn same_arrangement(left: &Layout, right: &Layout) -> bool {
    left.iter().count() == right.iter().count()
        && left.iter().all(|(connector, state)| {
            right
                .get(connector)
                .is_some_and(|current| same_state(state, current))
        })
}

/// Print a number of hertz the way a person writes it: `60`, `59.999`.
struct Number;

impl Number {
    fn hertz(value: f64) -> String {
        if (value - value.round()).abs() < 0.0005 {
            format!("{}", value.round() as i64)
        } else {
            let mut text = format!("{value:.3}");

            while text.ends_with('0') {
                text.pop();
            }

            text
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_backend_spelling_of_a_transform_is_read() {
        for name in ["90", "Rotate90", "rotate-90", " ROT90 "] {
            assert_eq!(Transform::parse(name), Some(Transform::Rotate90));
        }

        assert_eq!(Transform::parse("Flipped90"), Some(Transform::Flipped90));
        assert_eq!(Transform::parse("flipped-270"), Some(Transform::Flipped270));
        assert_eq!(Transform::parse("sideways"), None);
    }

    #[test]
    fn a_mode_reads_the_ways_a_person_writes_one() {
        assert_eq!(Mode::parse("2560x1440"), Some(Mode::new(2560, 1440, 0)));
        assert_eq!(
            Mode::parse("2560 × 1440 @ 165"),
            Some(Mode::new(2560, 1440, 165_000))
        );
        assert_eq!(
            Mode::parse("2256x1504@59.999"),
            Some(Mode::new(2256, 1504, 59_999))
        );
        assert_eq!(Mode::parse("zero by nothing"), None);
    }

    #[test]
    fn a_rate_is_printed_without_trailing_zeroes() {
        assert_eq!(Mode::new(1, 1, 60_000).rate_label(), "60 Hz");
        assert_eq!(Mode::new(1, 1, 59_999).rate_label(), "59.999 Hz");
        assert_eq!(Mode::new(1, 1, 59_940).rate_label(), "59.94 Hz");
    }

    #[test]
    fn the_niri_key_is_three_decimals() {
        assert_eq!(Mode::new(2560, 1440, 165_000).key(), "2560x1440@165.000");
        assert_eq!(Mode::new(1920, 1080, 60_000).key(), "1920x1080@60.000");
    }

    #[test]
    fn a_written_rate_matches_a_reported_one_within_a_rounding_step() {
        let written = Mode::parse("2560x1440@60").unwrap();

        assert!(Mode::new(2560, 1440, 59_999).matches(&written));
        assert!(Mode::new(2560, 1440, 60_000).matches(&written));
        assert!(!Mode::new(2560, 1440, 50_000).matches(&written));
        assert!(!Mode::new(2560, 1441, 60_000).matches(&written));
    }

    #[test]
    fn the_closest_mode_keeps_the_resolution() {
        let modes = vec![
            Mode::new(2560, 1440, 60_000),
            Mode::new(2560, 1440, 144_000),
            Mode::new(1920, 1080, 60_000),
        ];
        let wanted = Mode::parse("2560x1440@120").unwrap();

        assert_eq!(
            Mode::closest(&modes, &wanted),
            Some(&Mode::new(2560, 1440, 144_000))
        );
    }

    #[test]
    fn a_transform_swaps_axes_at_a_quarter_turn() {
        assert!(!Transform::Normal.swaps_axes());
        assert!(Transform::Rotate90.swaps_axes());
        assert!(!Transform::Rotate180.swaps_axes());
        assert!(Transform::Flipped270.swaps_axes());
        assert_eq!(Transform::Rotate90.rotated(180), Transform::Rotate180);
        assert_eq!(Transform::Flipped90.rotated(270), Transform::Flipped270);
        assert_eq!(
            Transform::Rotate180.with_flipped(true),
            Transform::Flipped180
        );
    }

    #[test]
    fn the_logical_size_divides_by_scale_and_turns_with_the_output() {
        let mode = Mode::new(2560, 1440, 165_000);

        assert_eq!(
            logical_size(Some(&mode), 1.0, Transform::Normal),
            (2560, 1440)
        );
        assert_eq!(
            logical_size(Some(&mode), 2.0, Transform::Normal),
            (1280, 720)
        );
        assert_eq!(
            logical_size(Some(&mode), 1.0, Transform::Rotate90),
            (1440, 2560)
        );
        assert_eq!(logical_size(None, 1.0, Transform::Normal), (0, 0));
    }

    #[test]
    fn a_fixed_mode_survives_an_output_that_has_dropped_its_modes() {
        let mut output = Output {
            connector: "HEADLESS-2".to_owned(),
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
        let wanted = Mode::new(1920, 1080, 0);

        assert_eq!(output.resolve_mode(Some(&wanted)), Some(wanted.clone()));

        let state = State {
            enabled: true,
            mode: Some(wanted.clone()),
            scale: 1.0,
            transform: Transform::Normal,
            position: (0, 0),
            vrr: Vrr::Off,
        }
        .resolved(&output);

        assert!(state.enabled);
        assert_eq!(state.mode, Some(wanted));

        // An auto choice has nothing to fall back on, so it stays absent; the
        // backend reports that instead of pretending the display came back.
        output.enabled = true;
        assert_eq!(output.preferred_mode(), None);
    }

    #[test]
    fn an_unavailable_fixed_mode_is_not_replaced_with_a_different_one() {
        let output = Output {
            connector: "HDMI-A-1".to_owned(),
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
        let unsupported = Mode::new(3840, 2160, 60_000);

        assert_eq!(output.resolve_mode(Some(&unsupported)), None);
    }

    #[test]
    fn the_origin_is_the_display_at_zero_zero() {
        let mut layout = Layout::new();

        layout.insert(
            "DP-1",
            State {
                enabled: true,
                mode: None,
                scale: 1.0,
                transform: Transform::Normal,
                position: (0, 0),
                vrr: Vrr::Off,
            },
        );
        layout.insert(
            "HDMI-A-1",
            State {
                enabled: true,
                mode: None,
                scale: 1.0,
                transform: Transform::Normal,
                position: (1920, 0),
                vrr: Vrr::Off,
            },
        );

        assert_eq!(layout.origin(), Some("DP-1"));
    }
}
