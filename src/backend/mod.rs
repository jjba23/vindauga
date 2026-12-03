// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The two ways this program can talk to a compositor.
//!
//! A Wayland session does not have one display protocol; it has whichever one
//! the compositor implements.  vindauga knows the two that cover the desktops
//! it was written for:
//!
//! - [`niri`], over the compositor's own IPC socket.  niri has no
//!   `wlr-output-management` global, but its `niri msg output` command changes
//!   an output at runtime and its `--json` report is a stable, documented
//!   interface.
//! - [`wlr`], the `wlr-output-management-unstable-v1` protocol.  LabWC, Sway,
//!   River, Wayfire and every other wlroots-based compositor that advertises
//!   the global speak it, and the protocol is designed for exactly this window.
//!
//! Both are asked for the same thing: the outputs as they are, and a layout
//! applied atomically enough that a person cannot be left looking at nothing.
//! What a backend cannot do is a [`Features`] flag, never a silent lie.

pub mod niri;
pub mod wlr;

use std::fmt;

use crate::layout::{Rect, Screen};
use crate::model::{Layout, Output};

/// What went wrong talking to a compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendError {
    /// No compositor speaking a protocol this program knows was found.
    Unavailable(String),
    /// The compositor was found, but refused or failed the request.
    Failed(String),
    /// The backend exists but this compositor version cannot do this.
    Unsupported(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::Unavailable(message)
            | BackendError::Failed(message)
            | BackendError::Unsupported(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for BackendError {}

/// What a backend can actually change.  The interface asks before it offers a
/// control, so a switch is never a decoration.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Features {
    pub vrr: bool,
    /// niri's third VRR state, where the output only syncs when a game asks.
    pub vrr_on_demand: bool,
    /// A compositor concept this program can set as "primary".
    pub primary: bool,
}

/// The protocol, by name, for a command line or a log line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Niri,
    Wlr,
}

impl Kind {
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "niri" => Some(Kind::Niri),
            "wlr" | "wlr-output-management" | "labwc" | "sway" | "river" | "wayfire" => {
                Some(Kind::Wlr)
            }
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Niri => "niri",
            Kind::Wlr => "wlr-output-management",
        }
    }
}

/// One compositor connection.
pub trait Backend {
    fn kind(&self) -> Kind;

    /// A backend and version, for the window's subtitle and error messages.
    fn detail(&self) -> String;

    fn features(&self) -> Features;

    /// The outputs as they are right now.
    fn outputs(&mut self) -> Result<Vec<Output>, BackendError>;

    /// Apply a layout.  Displays the layout does not mention keep what they
    /// have.
    fn apply(&mut self, layout: &Layout) -> Result<(), BackendError>;
}

/// Find the compositor this session is running on.
///
/// `preference` comes from `--backend`; without one, niri is tried first
/// because its socket is unambiguous, then the Wayland global that the other
/// compositors share.  The error names what was looked for, because "no
/// backend" is the one failure a person cannot debug from the window.
pub fn open(preference: Option<Kind>) -> Result<Box<dyn Backend>, BackendError> {
    match preference {
        Some(Kind::Niri) => Ok(Box::new(niri::Niri::connect()?)),
        Some(Kind::Wlr) => Ok(Box::new(wlr::Wlr::connect()?)),
        None => {
            let niri_error = match niri::Niri::connect() {
                Ok(backend) => return Ok(Box::new(backend)),
                Err(error) => error.to_string(),
            };

            match wlr::Wlr::connect() {
                Ok(backend) => Ok(Box::new(backend)),
                Err(wlr_error) => Err(BackendError::Unavailable(format!(
                    "no display backend found.\n\
                     niri: {niri_error}\n\
                     wlr-output-management: {wlr_error}\n\n\
                     {}",
                    session_hint()
                ))),
            }
        }
    }
}

/// What a person can check when detection failed.
pub fn session_hint() -> String {
    let mut hint = String::from("This session reports:");

    for name in ["XDG_CURRENT_DESKTOP", "WAYLAND_DISPLAY", "NIRI_SOCKET"] {
        let value = std::env::var(name).unwrap_or_else(|_| "(unset)".to_owned());

        hint.push_str(&format!("\n  {name}={value}"));
    }

    hint.push_str(
        "\n\nvindauga needs niri 25.05 or newer, or a compositor that implements \
         wlr-output-management (LabWC, Sway, River, Wayfire).  \
         Use --backend to choose one.",
    );

    hint
}

/// Turn a layout into the rectangles a compositor would have to lay out, and
/// refuse the ones no compositor should be asked for.
///
/// Every display is checked, including the ones the layout does not mention:
/// those stay where they are, and a moved display dropped on top of one would
/// otherwise be refused by the compositor with a much worse message.
pub fn planned_screens(layout: &Layout, outputs: &[Output]) -> Result<Vec<Screen>, String> {
    let mut screens = Vec::new();

    for output in outputs {
        let state = match layout.get(&output.connector) {
            Some(state) => state.resolved(output),
            None => output.state(),
        };

        if !state.enabled {
            continue;
        }

        let (width, height) = state.logical_size();

        if width <= 0 || height <= 0 {
            return Err(format!(
                "{} has no usable mode; choose a resolution for it first",
                output.connector
            ));
        }

        screens.push(Screen::new(
            &output.connector,
            state.position.0,
            state.position.1,
            width,
            height,
        ));
    }

    if screens.is_empty() {
        return Err("a configuration has to leave at least one display on".to_owned());
    }

    for (index, screen) in screens.iter().enumerate() {
        for other in screens.iter().skip(index + 1) {
            if screen.rect.intersects(other.rect) {
                return Err(format!(
                    "{} and {} overlap; move one of them apart",
                    screen.connector, other.connector
                ));
            }
        }
    }

    Ok(screens)
}

/// The box the arrangement occupies, for a caller that wants to log it.
pub fn layout_bounds(screens: &[Screen]) -> Option<Rect> {
    crate::layout::bounds(screens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Mode, State, Transform, Vrr};

    fn output(connector: &str) -> Output {
        Output {
            connector: connector.to_owned(),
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
        }
    }

    fn state(x: i32, y: i32) -> State {
        State {
            enabled: true,
            mode: Some(Mode::new(1920, 1080, 60_000)),
            scale: 1.0,
            transform: Transform::Normal,
            position: (x, y),
            vrr: Vrr::Off,
        }
    }

    #[test]
    fn a_layout_that_overlaps_is_refused_before_a_compositor_sees_it() {
        let outputs = vec![output("DP-1"), output("HDMI-A-1")];
        let mut layout = Layout::new();

        layout.insert("DP-1", state(0, 0));
        layout.insert("HDMI-A-1", state(100, 100));

        let error = planned_screens(&layout, &outputs).expect_err("overlap");

        assert!(error.contains("overlap"), "{error}");
    }

    #[test]
    fn a_layout_that_turns_everything_off_is_refused() {
        let outputs = vec![output("DP-1")];
        let mut layout = Layout::new();
        let mut off = state(0, 0);

        off.enabled = false;
        layout.insert("DP-1", off);

        assert!(planned_screens(&layout, &outputs).is_err());
    }

    #[test]
    fn an_untouched_display_is_included_in_the_overlap_check() {
        let outputs = vec![output("DP-1"), output("HDMI-A-1")];
        let mut layout = Layout::new();

        layout.insert("DP-1", state(0, 0));

        assert!(planned_screens(&layout, &outputs).is_err());
    }

    #[test]
    fn a_fixed_mode_plans_a_head_that_advertises_none() {
        let mut disabled = output("HEADLESS-2");

        disabled.modes.clear();
        disabled.current = None;
        disabled.enabled = false;
        disabled.position = (1920, 0);

        let outputs = vec![output("HEADLESS-1"), disabled];
        let mut layout = Layout::new();

        layout.insert("HEADLESS-1", state(0, 0));
        layout.insert(
            "HEADLESS-2",
            State {
                enabled: true,
                mode: Some(Mode::new(1920, 1080, 0)),
                ..state(1920, 0)
            },
        );

        let screens = planned_screens(&layout, &outputs).expect("fixed mode");

        assert_eq!(screens.len(), 2);
        assert_eq!(screens[1].connector, "HEADLESS-2");
    }

    #[test]
    fn an_unavailable_fixed_mode_is_refused_not_substituted() {
        let outputs = vec![output("DP-1")];
        let mut layout = Layout::new();

        layout.insert(
            "DP-1",
            State {
                enabled: true,
                mode: Some(Mode::new(3840, 2160, 60_000)),
                ..state(0, 0)
            },
        );

        let error = planned_screens(&layout, &outputs).expect_err("unsupported mode");

        assert!(error.contains("no usable mode"), "{error}");
    }

    #[test]
    fn a_sensible_layout_passes() {
        let outputs = vec![output("DP-1"), output("HDMI-A-1")];
        let mut layout = Layout::new();

        layout.insert("DP-1", state(0, 0));
        layout.insert("HDMI-A-1", state(1920, 0));

        let screens = planned_screens(&layout, &outputs).expect("two displays side by side");

        assert_eq!(screens.len(), 2);
        assert_eq!(layout_bounds(&screens).unwrap().width, 3840);
    }
}
