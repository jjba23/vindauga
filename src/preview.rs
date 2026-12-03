// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Optional screen contents for the arrangement canvas.
//!
//! The canvas draws a considered wallpaper by default; a person can ask it to
//! show what each display is actually showing instead.  The capture is made by
//! `grim`, which speaks the compositor's screencopy protocol, so nothing here
//! has to add a second protocol binding to the program.  `grim` is optional:
//! without it the switch explains itself and the canvas keeps its wallpaper.
//!
//! Captures are stills, not a video stream.  They are taken on demand and kept
//! in a temporary directory only until Cairo has read them, so nothing is
//! written to the person's state directory and nothing leaves the machine.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gtk::cairo::ImageSurface;

/// What one capture pass produced.
#[derive(Default)]
pub struct Captures {
    pub surfaces: HashMap<String, ImageSurface>,
    /// Outputs `grim` could not read, with the reason it gave.
    pub failures: Vec<String>,
}

/// Whether the `grim` that would take a capture is available.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();

    *AVAILABLE.get_or_init(|| {
        // grim has no --version; its --help exits 0 when the program is there.
        Command::new("grim")
            .arg("-h")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    })
}

/// Capture every named output, and read each PNG into a Cairo surface.
///
/// One unreadable output does not discard the others: a compositor may report
/// an output whose scanout cannot be copied, and the remaining displays are
/// still worth drawing.  An error is returned only when no output could be
/// captured at all.
pub fn capture(connectors: &[String]) -> Result<Captures, String> {
    if connectors.is_empty() {
        return Ok(Captures::default());
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory =
        std::env::temp_dir().join(format!("vindauga-preview-{}-{stamp}", std::process::id()));

    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("could not make a temporary directory: {error}"))?;

    let mut captures = Captures::default();
    let mut first_error = None;

    for connector in connectors {
        let path = directory.join(format!("{}.png", safe_name(connector)));
        let error = match run_grim(connector, &path) {
            Ok(()) => match read_png(&path) {
                Ok(surface) => {
                    captures.surfaces.insert(connector.clone(), surface);
                    let _ = std::fs::remove_file(&path);

                    continue;
                }
                Err(error) => error,
            },
            Err(error) => error,
        };

        let _ = std::fs::remove_file(&path);
        first_error.get_or_insert_with(|| error.clone());
        captures.failures.push(format!("{connector}: {error}"));
    }

    let _ = std::fs::remove_dir_all(&directory);

    if captures.surfaces.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }

    Ok(captures)
}

/// Run one capture with a deadline, so a wedged grim cannot freeze the window.
fn run_grim(connector: &str, path: &Path) -> Result<(), String> {
    let mut child = Command::new("grim")
        .args(["-t", "png", "-o", connector])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("could not start grim: {error}"))?;
    let deadline = Instant::now() + Duration::from_secs(4);

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut message = String::new();

                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut message);
                }

                if status.success() {
                    return Ok(());
                }

                let message = message.trim();

                return Err(if message.is_empty() {
                    format!("grim exited with {status}")
                } else {
                    message.to_owned()
                });
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();

                return Err("grim did not finish within four seconds".to_owned());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(error) => return Err(format!("could not wait for grim: {error}")),
        }
    }
}

fn read_png(path: &PathBuf) -> Result<ImageSurface, String> {
    let mut file = std::fs::File::open(path)
        .map_err(|error| format!("could not read the capture: {error}"))?;

    ImageSurface::create_from_png(&mut file)
        .map_err(|error| format!("could not decode the capture: {error}"))
}

/// A connector name is a compositor string; a file name is ours.  Keep the
/// familiar punctuation and replace everything else.
fn safe_name(connector: &str) -> String {
    connector
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connector_becomes_a_safe_file_name() {
        assert_eq!(safe_name("DP-1"), "DP-1");
        assert_eq!(safe_name("HDMI-A-1"), "HDMI-A-1");
        assert_eq!(safe_name("../../etc/passwd"), ".._.._etc_passwd");
    }

    #[test]
    fn no_outputs_is_not_an_error() {
        let captures = capture(&[]).expect("an empty list captures nothing");

        assert!(captures.surfaces.is_empty());
        assert!(captures.failures.is_empty());
    }
}
