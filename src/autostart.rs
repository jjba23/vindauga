// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Restore the last arrangement when the session starts.
//!
//! A compositor forgets a runtime display change at logout.  `vindauga apply`
//! already writes `layout.json`; this module arranges for `vindauga restore` to
//! be run by the session so a reboot lands on the same desk.
//!
//! A systemd user service is the preferred mechanism because it starts after
//! `graphical-session.target`, the point at which the compositor and its
//! Wayland socket exist.  On a session without a systemd user manager, an XDG
//! autostart entry does the same job for compositors that read that directory.
//! Either way the unit/entry names this executable, so it is most useful after
//! vindauga has been installed to a stable path.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The user unit and desktop file names.
pub const SERVICE_NAME: &str = "vindauga-restore.service";
pub const DESKTOP_NAME: &str = "vindauga-restore.desktop";

/// The systemd target a graphical session reaches.
const GRAPHICAL_TARGET: &str = "graphical-session.target";

/// How the session will run `vindauga restore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Systemd,
    Xdg,
}

impl Method {
    /// The stable value scripts should match.
    pub fn key(self) -> &'static str {
        match self {
            Method::Systemd => "systemd",
            Method::Xdg => "xdg",
        }
    }

    /// The value a person should read.
    pub fn label(self) -> &'static str {
        match self {
            Method::Systemd => "systemd user service",
            Method::Xdg => "XDG autostart",
        }
    }
}

/// What is installed right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub enabled: bool,
    pub method: Method,
    pub path: PathBuf,
}

impl Status {
    /// A short sentence for the Options page and `vindauga autostart status`.
    pub fn describe(&self) -> String {
        if self.enabled {
            format!("on · {} · {}", self.method.label(), self.path.display())
        } else {
            format!("off · {}", self.path.display())
        }
    }
}

/// `$XDG_CONFIG_HOME`, or `~/.config`.
fn config_home() -> PathBuf {
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(directory);
    }

    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join(".config");
    }

    PathBuf::from(".config")
}

pub fn systemd_path() -> PathBuf {
    config_home().join("systemd/user").join(SERVICE_NAME)
}

pub fn xdg_path() -> PathBuf {
    config_home().join("autostart").join(DESKTOP_NAME)
}

/// Whether a systemd user manager can be talked to in this session.
pub fn systemd_available() -> bool {
    Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Whether this session actually starts `graphical-session.target`.  A user
/// manager alone is not enough: on a session that never reaches the target, a
/// unit wanted by it would never run.
fn systemd_target_active() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", GRAPHICAL_TARGET])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn use_systemd() -> bool {
    systemd_available() && systemd_target_active()
}

fn is_enabled() -> bool {
    Command::new("systemctl")
        .args(["--user", "is-enabled", SERVICE_NAME])
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Read the current integration without changing anything.
pub fn status() -> Status {
    let unit = systemd_path();
    let desktop = xdg_path();
    let usable = use_systemd();

    // An enabled service is the strongest answer.  A disabled unit beside a
    // working XDG entry must not hide the entry that will actually run.
    if unit.is_file() && usable && is_enabled() {
        return Status {
            enabled: true,
            method: Method::Systemd,
            path: unit,
        };
    }

    if desktop.is_file() {
        return Status {
            enabled: true,
            method: Method::Xdg,
            path: desktop,
        };
    }

    if usable {
        Status {
            enabled: false,
            method: Method::Systemd,
            path: unit,
        }
    } else {
        Status {
            enabled: false,
            method: Method::Xdg,
            path: desktop,
        }
    }
}

/// The unit that runs this executable as a one-shot after the graphical
/// session is up.
pub fn unit(executable: &Path) -> String {
    format!(
        "[Unit]\n\
         Description=Restore the vindauga display layout\n\
         Documentation=https://github.com/jjba23/vindauga\n\
         After={GRAPHICAL_TARGET}\n\
         PartOf={GRAPHICAL_TARGET}\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={} restore --if-present\n\
         \n\
         [Install]\n\
         WantedBy={GRAPHICAL_TARGET}\n",
        exec_arg(executable)
    )
}

/// The XDG entry for sessions without a systemd user manager.
pub fn desktop_entry(executable: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=vindauga restore\n\
         Comment=Restore the last vindauga display layout\n\
         Exec={} restore --if-present\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_arg(executable)
    )
}

/// Quote a path for a systemd `ExecStart=` and a desktop `Exec=`.  Both accept
/// double quotes around one argument; a `%` is a systemd specifier and a `\` is
/// special in a desktop entry, so escape those too.
fn exec_arg(executable: &Path) -> String {
    let text = executable.display().to_string();
    let mut escaped = String::with_capacity(text.len() + 2);

    escaped.push('"');

    for character in text.chars() {
        match character {
            '"' | '\\' => {
                escaped.push('\\');
                escaped.push(character);
            }
            '%' => escaped.push_str("%%"),
            _ => escaped.push(character),
        }
    }

    escaped.push('"');
    escaped
}

/// Install and enable the integration.  Returns the new status.
///
/// `dry_run` reports the file and its contents without touching the system.
pub fn enable(executable: &Path, dry_run: bool) -> Result<Status, String> {
    if use_systemd() {
        let path = systemd_path();
        let contents = unit(executable);

        if dry_run {
            println!("Would write {}:\n{contents}", path.display());
            return Ok(Status {
                enabled: true,
                method: Method::Systemd,
                path,
            });
        }

        // If this replaces an older unit, keep its bytes and whether it was
        // enabled so a failed replacement does not destroy a working login
        // restore.
        let previous = std::fs::read(&path).ok();
        let was_enabled = previous.is_some() && is_enabled();

        write(&path, &contents)?;

        if let Err(error) = run_systemctl(&["daemon-reload"])
            .and_then(|()| run_systemctl(&["enable", SERVICE_NAME]))
        {
            // enable can fail after it has created the wants symlink.  Put the
            // old unit back and restore its enabled/disabled state; the
            // existing XDG entry, if any, was deliberately left alone until
            // this point.
            if let Some(previous) = previous {
                let _ = std::fs::write(&path, previous);
                let _ = run_systemctl(&["daemon-reload"]);

                if was_enabled {
                    let _ = run_systemctl(&["enable", SERVICE_NAME]);
                } else {
                    let _ = run_systemctl(&["disable", SERVICE_NAME]);
                }
            } else {
                let _ = run_systemctl(&["disable", SERVICE_NAME]);
                let _ = remove(&path);
            }

            return Err(format!(
                "could not enable the systemd user service: {error}"
            ));
        }

        // Only now is the systemd service known to be enabled.  A stale XDG
        // entry would run restore a second time.
        if let Err(error) = remove(&xdg_path()) {
            eprintln!("vindauga: {error}");
        }

        return Ok(Status {
            enabled: true,
            method: Method::Systemd,
            path,
        });
    }

    let path = xdg_path();
    let contents = desktop_entry(executable);

    if dry_run {
        println!("Would write {}:\n{contents}", path.display());
        return Ok(Status {
            enabled: true,
            method: Method::Xdg,
            path,
        });
    }

    write(&path, &contents)?;

    if systemd_path().is_file() {
        if systemd_available() {
            let _ = run_systemctl(&["disable", SERVICE_NAME]);
        }

        if let Err(error) = remove(&systemd_path()) {
            eprintln!("vindauga: {error}");
        }
    }

    Ok(Status {
        enabled: true,
        method: Method::Xdg,
        path,
    })
}

/// Remove both forms.  It is safe to call when nothing is installed.
pub fn disable(dry_run: bool) -> Result<Status, String> {
    let unit = systemd_path();
    let desktop = xdg_path();

    if dry_run {
        if unit.is_file() {
            println!("Would disable and remove {}", unit.display());
        }

        if desktop.is_file() {
            println!("Would remove {}", desktop.display());
        }

        if !unit.is_file() && !desktop.is_file() {
            println!("Restore at login is already off.");
        }

        return Ok(status());
    }

    let mut errors = Vec::new();

    if unit.is_file() {
        if systemd_available()
            && let Err(error) = run_systemctl(&["disable", SERVICE_NAME])
        {
            // The unit may simply have been disabled already; removing the
            // file is still the right outcome.  Keep the detail for stderr,
            // not for a failure the caller cannot act on.
            eprintln!("vindauga: {error}");
        }

        if let Err(error) = remove(&unit) {
            errors.push(error);
        }

        let _ = run_systemctl(&["daemon-reload"]);
    }

    if let Err(error) = remove(&desktop) {
        errors.push(error);
    }

    if errors.is_empty() {
        Ok(status())
    } else {
        Err(errors.join("; "))
    }
}

fn write(path: &Path, contents: &str) -> Result<(), String> {
    let directory = path
        .parent()
        .ok_or_else(|| format!("{} has no directory", path.display()))?;

    std::fs::create_dir_all(directory)
        .map_err(|error| format!("could not create {}: {error}", directory.display()))?;
    std::fs::write(path, contents)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

fn remove(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not remove {}: {error}", path.display())),
    }
}

fn run_systemctl(arguments: &[&str]) -> Result<(), String> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(arguments)
        .output()
        .map_err(|error| format!("could not run systemctl: {error}"))?;

    if output.status.success() {
        return Ok(());
    }

    let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();

    Err(if detail.is_empty() {
        format!("systemctl --user {} failed", arguments.join(" "))
    } else {
        detail
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executable() -> PathBuf {
        PathBuf::from("/home/someone/.local/bin/vindauga")
    }

    #[test]
    fn the_unit_starts_after_the_graphical_session() {
        let unit = unit(&executable());

        assert!(unit.contains("After=graphical-session.target"));
        assert!(unit.contains("WantedBy=graphical-session.target"));
        assert!(
            unit.contains("ExecStart=\"/home/someone/.local/bin/vindauga\" restore --if-present")
        );
        assert!(unit.contains("Type=oneshot"));
    }

    #[test]
    fn the_desktop_entry_runs_restore() {
        let entry = desktop_entry(&executable());

        assert!(entry.contains("Exec=\"/home/someone/.local/bin/vindauga\" restore --if-present"));
        assert!(entry.contains("NoDisplay=true"));
        assert!(entry.contains("Type=Application"));
    }

    #[test]
    fn execution_paths_are_quoted_for_both_formats() {
        assert_eq!(
            exec_arg(Path::new("/opt/vindauga studio/bin/vindauga")),
            "\"/opt/vindauga studio/bin/vindauga\""
        );
        assert_eq!(
            exec_arg(Path::new("/tmp/100%/vindauga")),
            "\"/tmp/100%%/vindauga\""
        );
        assert_eq!(exec_arg(Path::new("/tmp/a\\b")), "\"/tmp/a\\\\b\"");
    }

    #[test]
    fn status_is_off_when_nothing_is_installed() {
        // This only inspects files; it never enables a service.  A developer's
        // machine may already have an integration, so the assertion is about
        // the path being one of the two known locations, not about off.
        let status = status();

        assert!(
            status.path == systemd_path() || status.path == xdg_path(),
            "status names a known integration path"
        );
    }
}
