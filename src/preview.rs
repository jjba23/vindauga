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
//! in a private temporary directory only until the worker has read the PNG
//! bytes, so nothing is written to the person's state directory and nothing
//! leaves the machine.

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::Path;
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

/// The bytes a capture worker can carry back to the GTK thread.
#[derive(Default)]
pub struct CaptureBytes {
    pub images: HashMap<String, Vec<u8>>,
    pub failures: Vec<String>,
}

/// Whether the `grim` that would take a capture is available.
pub fn available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();

    *AVAILABLE.get_or_init(|| {
        // grim has no --version; its --help exits 0 when the program is there.
        // A wedged or fake grim must not hold up the window while the Options
        // page is being built either, so this probe has its own deadline.
        let Ok(mut child) = Command::new("grim")
            .arg("-h")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            return false;
        };
        let deadline = Instant::now() + Duration::from_secs(1);

        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.success(),
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();

                    return false;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(20)),
                Err(_) => return false,
            }
        }
    })
}

/// Capture every named output and return the PNG bytes a worker can carry to
/// the GTK thread; [`decode`] turns them into Cairo surfaces there.
///
/// One unreadable output does not discard the others: a compositor may report
/// an output whose scanout cannot be copied, and the remaining displays are
/// still worth drawing.  An error is returned only when no output could be
/// captured at all.
pub fn capture(connectors: &[String]) -> Result<CaptureBytes, String> {
    if connectors.is_empty() {
        return Ok(CaptureBytes::default());
    }

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let directory =
        std::env::temp_dir().join(format!("vindauga-preview-{}-{stamp}", std::process::id()));

    private_directory(&directory)
        .map_err(|error| format!("could not make a temporary directory: {error}"))?;

    let mut captures = CaptureBytes::default();
    let mut first_error = None;

    for connector in connectors {
        let path = directory.join(format!("{}.png", safe_name(connector)));
        let error = match run_grim(connector, &path) {
            Ok(()) => match std::fs::read(&path) {
                Ok(bytes) => {
                    captures.images.insert(connector.clone(), bytes);
                    let _ = std::fs::remove_file(&path);

                    continue;
                }
                Err(error) => format!("could not read the capture: {error}"),
            },
            Err(error) => error,
        };

        let _ = std::fs::remove_file(&path);
        first_error.get_or_insert_with(|| error.clone());
        captures.failures.push(format!("{connector}: {error}"));
    }

    let _ = std::fs::remove_dir_all(&directory);

    if captures.images.is_empty()
        && let Some(error) = first_error
    {
        return Err(error);
    }

    Ok(captures)
}

/// Decode one PNG on the GTK thread, where the surface will be used.
pub fn decode(bytes: &[u8]) -> Result<ImageSurface, String> {
    ImageSurface::create_from_png(&mut Cursor::new(bytes))
        .map_err(|error| format!("could not decode the capture: {error}"))
}

/// Create a capture directory that only this user can enter, so a screenshot
/// waiting for Cairo cannot be read by another account on the machine.
fn private_directory(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;

        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
    }

    #[cfg(not(unix))]
    std::fs::create_dir_all(path)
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

        assert!(captures.images.is_empty());
        assert!(captures.failures.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn capture_directories_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let path = std::env::temp_dir().join(format!(
            "vindauga-preview-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);

        private_directory(&path).expect("create private directory");

        let mode = std::fs::metadata(&path)
            .expect("stat private directory")
            .permissions()
            .mode()
            & 0o777;

        assert_eq!(mode, 0o700);

        let _ = std::fs::remove_dir_all(&path);
    }
}
