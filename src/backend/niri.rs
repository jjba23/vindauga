// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The niri backend.
//!
//! niri does not implement `wlr-output-management`; it has its own IPC socket,
//! and since 25.05 that socket can change an output at runtime:
//!
//! ```text
//! niri msg output DP-1 mode "2560x1440@165.000"
//! niri msg output DP-1 scale 1.25
//! niri msg output DP-1 position set 0 0
//! ```
//!
//! The report from `niri msg --json outputs` is what niri itself documents for
//! scripts, so this backend reads that instead of reimplementing the socket
//! protocol: the values arrive already resolved into logical positions, scales
//! and mode indices, and a failure is the compositor's own message rather than
//! this program's guess at it.
//!
//! The commands are per-output and therefore not atomic.  A layout that fails
//! halfway is reported with the output that failed, and the window's revert is
//! what puts the desk back.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;

use super::{Backend, BackendError, Features, Kind, planned_screens};
use crate::model::{Layout, Mode, Output, Transform, Vrr};

/// The version that learned `niri msg output`.
const RUNTIME_OUTPUT_SINCE: (u32, u32) = (25, 5);

pub struct Niri {
    version: String,
    runtime_output: bool,
}

#[derive(Debug, Deserialize)]
struct RawOutput {
    name: String,
    #[serde(default)]
    make: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    serial: Option<String>,
    #[serde(default)]
    physical_size: Option<(i32, i32)>,
    #[serde(default)]
    modes: Vec<RawMode>,
    #[serde(default)]
    current_mode: Option<usize>,
    #[serde(default)]
    vrr_supported: bool,
    #[serde(default)]
    vrr_enabled: bool,
    #[serde(default)]
    logical: Option<RawLogical>,
    /// Newer niri reports this explicitly; older versions imply it from
    /// whether the output has a logical rectangle.
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawMode {
    width: u32,
    height: u32,
    refresh_rate: u32,
    #[serde(default)]
    is_preferred: bool,
}

#[derive(Debug, Deserialize)]
struct RawLogical {
    x: i32,
    y: i32,
    #[serde(default = "one")]
    scale: f64,
    #[serde(default)]
    transform: Option<String>,
}

fn one() -> f64 {
    1.0
}

impl Niri {
    pub fn connect() -> Result<Self, BackendError> {
        let socket = std::env::var_os("NIRI_SOCKET").ok_or_else(|| {
            BackendError::Unavailable(
                "NIRI_SOCKET is not set, so this is not a niri session".to_owned(),
            )
        })?;

        if !Path::new(&socket).exists() {
            return Err(BackendError::Unavailable(format!(
                "NIRI_SOCKET points at {}, which is not there",
                Path::new(&socket).display()
            )));
        }

        let version = run(&["version"]).map_err(|error| match error {
            BackendError::Failed(message) => BackendError::Unavailable(message),
            other => other,
        })?;
        let version = version.trim().to_owned();

        Ok(Self {
            runtime_output: runtime_output_available(&version),
            version,
        })
    }

    fn command(&self, arguments: &[&str]) -> Result<String, BackendError> {
        run(arguments)
    }

    /// One command, recording what it was so a failure names the output and
    /// the setting rather than only niri's stderr.
    fn change(
        &self,
        connector: &str,
        action: &str,
        arguments: &[&str],
    ) -> Result<(), BackendError> {
        let mut full = vec!["output", connector, action];

        full.extend_from_slice(arguments);

        self.command(&full)
            .map(|_| ())
            .map_err(|error| match error {
                BackendError::Failed(message) => {
                    BackendError::Failed(format!("{connector}: {action} failed: {message}"))
                }
                other => other,
            })
    }
}

impl Backend for Niri {
    fn kind(&self) -> Kind {
        Kind::Niri
    }

    fn detail(&self) -> String {
        self.version.clone()
    }

    fn features(&self) -> Features {
        Features {
            vrr: true,
            vrr_on_demand: true,
            primary: false,
        }
    }

    fn outputs(&mut self) -> Result<Vec<Output>, BackendError> {
        let json = self.command(&["--json", "outputs"])?;

        parse_outputs(&json).map_err(BackendError::Failed)
    }

    fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
        if !self.runtime_output {
            return Err(BackendError::Unsupported(format!(
                "{} is too old to change an output at runtime; niri 25.05 added \
                 `niri msg output`.  Write the arrangement into niri's own config, \
                 or upgrade niri.",
                self.version
            )));
        }

        let outputs = self.outputs()?;

        // The same arithmetic the window used, repeated here so a profile
        // applied from the command line is refused before it is a desk with
        // two displays on top of each other.
        planned_screens(layout, &outputs).map_err(BackendError::Failed)?;

        for (connector, wanted) in layout.iter() {
            let Some(output) = outputs.iter().find(|output| output.connector == *connector) else {
                return Err(BackendError::Failed(format!(
                    "{connector} is not connected"
                )));
            };
            let wanted = wanted.resolved(output);
            let current = output.state();

            if !wanted.enabled {
                if current.enabled {
                    self.change(connector, "off", &[])?;
                }

                continue;
            }

            if !current.enabled {
                self.change(connector, "on", &[])?;
            }

            if wanted
                .mode
                .as_ref()
                .is_some_and(|mode| !mode_same(mode, current.mode.as_ref()))
            {
                let key = wanted
                    .mode
                    .as_ref()
                    .map(Mode::key)
                    .unwrap_or_else(|| "auto".to_owned());

                self.change(connector, "mode", &[&key])?;
            }

            if (wanted.scale - current.scale).abs() > 0.0005 {
                let scale = trim_float(wanted.scale);

                self.change(connector, "scale", &[&scale])?;
            }

            if wanted.transform != current.transform {
                self.change(connector, "transform", &[wanted.transform.name()])?;
            }

            if wanted.vrr != current.vrr {
                match wanted.vrr {
                    Vrr::Off => self.change(connector, "vrr", &["off"])?,
                    Vrr::On => self.change(connector, "vrr", &["on"])?,
                    Vrr::OnDemand => self.change(connector, "vrr", &["on", "--on-demand"])?,
                }
            }

            if wanted.position != current.position || !current.enabled {
                let arguments = position_arguments(wanted.position.0, wanted.position.1);
                let references: Vec<&str> = arguments.iter().map(String::as_str).collect();

                self.change(connector, "position", &references)?;
            }
        }

        Ok(())
    }
}

fn mode_same(left: &Mode, right: Option<&Mode>) -> bool {
    right.is_some_and(|right| {
        left.width == right.width
            && left.height == right.height
            && left.refresh_mhz == right.refresh_mhz
    })
}

/// Parse `niri msg --json outputs` into the model.  Public because it is the
/// one part of this backend a test can exercise without a session.
pub fn parse_outputs(json: &str) -> Result<Vec<Output>, String> {
    let raw: BTreeMap<String, RawOutput> = serde_json::from_str(json)
        .map_err(|error| format!("niri's output report could not be read: {error}"))?;
    let mut outputs = Vec::with_capacity(raw.len());

    for (key, output) in raw {
        let mut modes: Vec<Mode> = output
            .modes
            .iter()
            .map(|mode| Mode {
                width: mode.width,
                height: mode.height,
                refresh_mhz: mode.refresh_rate,
                preferred: mode.is_preferred,
            })
            .collect();

        modes.sort();

        let current = output
            .current_mode
            .and_then(|index| output.modes.get(index))
            .map(|mode| Mode {
                width: mode.width,
                height: mode.height,
                refresh_mhz: mode.refresh_rate,
                preferred: mode.is_preferred,
            });
        let logical = output.logical.as_ref();
        let enabled = output.enabled.unwrap_or(logical.is_some());
        let description = format!("{} {}", output.make.trim(), output.model.trim())
            .trim()
            .to_owned();
        let name = output.name;
        let connector = if name.trim().is_empty() { key } else { name };

        outputs.push(Output {
            connector,
            description,
            make: output.make,
            model: output.model,
            serial: output.serial,
            physical_mm: output.physical_size.filter(|(w, h)| *w > 0 && *h > 0),
            modes,
            current,
            enabled,
            position: logical
                .map(|logical| (logical.x, logical.y))
                .unwrap_or((0, 0)),
            scale: logical.map(|logical| logical.scale).unwrap_or(1.0),
            transform: logical
                .and_then(|logical| logical.transform.as_deref())
                .and_then(Transform::parse)
                .unwrap_or(Transform::Normal),
            vrr: if output.vrr_supported && output.vrr_enabled {
                Vrr::On
            } else {
                Vrr::Off
            },
            vrr_supported: output.vrr_supported,
        });
    }

    Ok(outputs)
}

fn run(arguments: &[&str]) -> Result<String, BackendError> {
    let output = Command::new("niri")
        .arg("msg")
        .args(arguments)
        .output()
        .map_err(|error| BackendError::Unavailable(format!("could not run `niri msg`: {error}")))?;

    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let message = if message.is_empty() {
            format!("`niri msg {}` failed", arguments.join(" "))
        } else {
            message
        };

        return Err(BackendError::Failed(message));
    }

    String::from_utf8(output.stdout).map_err(|_| {
        BackendError::Failed("niri answered with something that is not UTF-8".to_owned())
    })
}

/// The arguments for `niri msg output <connector> position`.
///
/// niri parses this command line with clap; a negative coordinate would be
/// read as an option unless `--` ends the options first.  Keeping the argument
/// construction here makes that easy to test without touching a session.
fn position_arguments(x: i32, y: i32) -> Vec<String> {
    let x = x.to_string();
    let y = y.to_string();
    let mut arguments = vec!["set".to_owned()];

    if x.starts_with('-') || y.starts_with('-') {
        arguments.push("--".to_owned());
    }

    arguments.push(x);
    arguments.push(y);
    arguments
}

/// The first `major.minor` in a version string, e.g. `26.04` in
/// `niri 26.04 (unknown commit)`.
fn version_pair(version: &str) -> Option<(u32, u32)> {
    version
        .split(|character: char| !character.is_ascii_digit() && character != '.')
        .find_map(|token| {
            let (major, minor) = token.split_once('.')?;
            let major: u32 = major.parse().ok()?;
            let minor: u32 = minor.parse().ok()?;

            Some((major, minor))
        })
}

fn runtime_output_available(version: &str) -> bool {
    version_pair(version).is_some_and(|pair| pair >= RUNTIME_OUTPUT_SINCE)
}

/// A scale without the trailing zeroes niri does not need: `1.25`, `2`.
pub fn trim_float(value: f64) -> String {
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

    const REPORT: &str = r#"{
      "eDP-1": {
        "name": "eDP-1",
        "make": "BOE",
        "model": "0x0BCA",
        "serial": null,
        "physical_size": [280, 190],
        "modes": [
          {"width": 2256, "height": 1504, "refresh_rate": 59999, "is_preferred": true},
          {"width": 1920, "height": 1200, "refresh_rate": 59999, "is_preferred": false},
          {"width": 1280, "height": 800, "refresh_rate": 59999, "is_preferred": false}
        ],
        "current_mode": 0,
        "is_custom_mode": false,
        "vrr_supported": false,
        "vrr_enabled": false,
        "logical": {"x": 0, "y": 0, "width": 1880, "height": 1253, "scale": 1.2, "transform": "Normal"}
      },
      "DP-1": {
        "name": "DP-1",
        "make": "Dell Inc.",
        "model": "DELL U2720Q",
        "serial": "ABC123",
        "physical_size": [600, 340],
        "modes": [
          {"width": 3840, "height": 2160, "refresh_rate": 60000, "is_preferred": true},
          {"width": 2560, "height": 1440, "refresh_rate": 165000, "is_preferred": false}
        ],
        "current_mode": 1,
        "is_custom_mode": false,
        "vrr_supported": true,
        "vrr_enabled": true,
        "logical": {"x": 1880, "y": 0, "width": 2560, "height": 1440, "scale": 1.0, "transform": "Rotate90"}
      }
    }"#;

    #[test]
    fn a_niri_report_becomes_the_model() {
        let outputs = parse_outputs(REPORT).expect("the report is read");

        assert_eq!(outputs.len(), 2);

        let laptop = outputs.iter().find(|o| o.connector == "eDP-1").unwrap();

        assert_eq!(laptop.description, "BOE 0x0BCA");
        assert_eq!(laptop.modes.len(), 3);
        assert_eq!(laptop.modes[2], Mode::preferred(2256, 1504, 59_999));
        assert_eq!(laptop.current, Some(Mode::preferred(2256, 1504, 59_999)));
        assert_eq!(laptop.scale, 1.2);
        assert!(laptop.enabled);
        assert!(!laptop.vrr_supported);

        let external = outputs.iter().find(|o| o.connector == "DP-1").unwrap();

        assert_eq!(external.current, Some(Mode::new(2560, 1440, 165_000)));
        assert_eq!(external.position, (1880, 0));
        assert_eq!(external.transform, Transform::Rotate90);
        assert_eq!(external.vrr, Vrr::On);
        assert_eq!(external.serial.as_deref(), Some("ABC123"));
    }

    #[test]
    fn a_disabled_output_is_still_listed() {
        let json = r#"{"HDMI-A-1": {"name": "HDMI-A-1", "make": "", "model": "",
            "modes": [{"width": 1920, "height": 1080, "refresh_rate": 60000,
                       "is_preferred": true}],
            "current_mode": null, "vrr_supported": false, "vrr_enabled": false,
            "logical": null}}"#;
        let outputs = parse_outputs(json).expect("the report is read");

        assert!(!outputs[0].enabled);
        assert_eq!(outputs[0].position, (0, 0));
        assert_eq!(outputs[0].scale, 1.0);
    }

    #[test]
    fn the_version_decides_whether_runtime_output_is_available() {
        assert!(runtime_output_available("niri 26.04 (unknown commit)"));
        assert!(runtime_output_available("niri 25.05"));
        assert!(!runtime_output_available("niri 25.02"));
        assert!(!runtime_output_available("niri 0.1.9"));
        assert_eq!(version_pair("niri 26.04 (unknown commit)"), Some((26, 4)));
    }

    #[test]
    fn a_negative_position_is_not_read_as_an_option() {
        assert_eq!(position_arguments(0, -40), vec!["set", "--", "0", "-40"]);
        assert_eq!(position_arguments(-176, 0), vec!["set", "--", "-176", "0"]);
        assert_eq!(position_arguments(0, 0), vec!["set", "0", "0"]);
        assert_eq!(position_arguments(1280, 720), vec!["set", "1280", "720"]);
    }

    #[test]
    fn scales_are_written_without_noise() {
        assert_eq!(trim_float(1.0), "1");
        assert_eq!(trim_float(1.25), "1.25");
        assert_eq!(trim_float(1.2), "1.2");
        assert_eq!(trim_float(2.0), "2");
    }
}
