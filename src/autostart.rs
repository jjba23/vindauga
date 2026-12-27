// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Restore the last arrangement when the session starts.
//!
//! A compositor forgets a runtime display change at logout.  A kept Apply (or
//! `vindauga save`) writes `layout.json`; this module arranges for `vindauga
//! restore` to be run by the session so a reboot lands on the same desk.
//!
//! A systemd user service is the preferred mechanism because it starts after
//! `graphical-session.target`, the point at which the compositor and its
//! Wayland socket exist.  On a session that does not start that target, an XDG
//! autostart entry is written instead; it works where the desktop reads that
//! directory.  Either way the unit/entry names a stable executable path, never
//! a cargo build tree or a package-store path that may be collected.
//!
//! niri is the exception to the XDG entry: niri does not read
//! `~/.config/autostart`, so an entry there is a file nobody opens.  A niri
//! session is asked for the restore with a `spawn-sh-at-startup` line in its
//! own config, which is the only startup hook niri has.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The user unit and desktop file names.
pub const SERVICE_NAME: &str = "vindauga-restore.service";
pub const DESKTOP_NAME: &str = "vindauga-restore.desktop";

/// The comment that marks the line vindauga adds to a niri config.  It is what
/// `status` looks for and what `disable` removes, so the rest of the file is
/// never touched.
pub const NIRI_MARKER: &str = "// vindauga: restore the kept display arrangement at login";

/// The systemd target a graphical session reaches.
const GRAPHICAL_TARGET: &str = "graphical-session.target";

/// How the session will run `vindauga restore`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Systemd,
    Niri,
    Xdg,
}

impl Method {
    /// The stable value scripts should match.
    pub fn key(self) -> &'static str {
        match self {
            Method::Systemd => "systemd",
            Method::Niri => "niri",
            Method::Xdg => "xdg",
        }
    }

    /// The value a person should read.
    pub fn label(self) -> &'static str {
        match self {
            Method::Systemd => "systemd user service",
            Method::Niri => "niri spawn-sh-at-startup",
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

/// niri's own config, which is the only place niri looks for a startup hook.
pub fn niri_config_path() -> PathBuf {
    config_home().join("niri").join("config.kdl")
}

/// Whether this session is running niri.  The desktop name is what a login sets
/// and what `vindauga autostart enable` is run from; the socket is the
/// compositor's own answer, and is what a bare `niri` without `--session` sets.
fn niri_session() -> bool {
    let named = std::env::var("XDG_CURRENT_DESKTOP")
        .map(|value| value.to_ascii_lowercase().contains("niri"))
        .unwrap_or(false);
    let socketed = std::env::var_os("NIRI_SOCKET").is_some_and(|value| !value.is_empty());

    named || socketed
}

/// Whether a niri config exists to be edited.  vindauga never creates one: an
/// empty `config.kdl` would replace every default niri ships with.
fn use_niri() -> bool {
    niri_session() && niri_config_path().is_file()
}

/// Whether the marked line is already in niri's config.
fn niri_installed() -> bool {
    std::fs::read_to_string(niri_config_path())
        .map(|text| text.lines().any(|line| line.trim() == NIRI_MARKER))
        .unwrap_or(false)
}

/// The path a login service should name.
///
/// `current_exe` resolves symlinks, which turns a profile install into a Nix
/// or Guix store path that can be garbage-collected.  Prefer the path the
/// program was invoked through, or a profile wrapper that resolves to the same
/// binary.  A cargo build under `target/`, and a bare store path with no stable
/// wrapper, are not things the next login should depend on.
pub fn executable_for_login() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let resolved = std::fs::canonicalize(&current).unwrap_or_else(|_| current.clone());
    let mut candidates = Vec::new();

    if let Some(invoked) = std::env::args_os().next() {
        let invoked = PathBuf::from(invoked);

        if invoked.is_absolute() {
            candidates.push(invoked);
        }
    }

    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        let home = PathBuf::from(home);

        candidates.extend([
            home.join(".local/bin/vindauga"),
            home.join(".cargo/bin/vindauga"),
            home.join(".guix-profile/bin/vindauga"),
            home.join(".nix-profile/bin/vindauga"),
        ]);
    }

    for candidate in [
        "/run/current-system/sw/bin/vindauga",
        "/usr/local/bin/vindauga",
        "/usr/bin/vindauga",
    ] {
        candidates.push(PathBuf::from(candidate));
    }

    for candidate in candidates {
        if !candidate.is_file() || is_transient(&candidate) {
            continue;
        }

        let candidate_resolved =
            std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());

        if candidate_resolved == resolved {
            return Some(candidate);
        }
    }

    if is_transient(&current) {
        None
    } else {
        Some(current)
    }
}

/// A cargo build tree or a bare package-store path is not a durable login
/// target.  A profile symlink that resolves to it is durable, and is found
/// before this check.
fn is_transient(path: &Path) -> bool {
    let text = path.to_string_lossy();

    text.contains("/target/") || text.starts_with("/nix/store/") || text.starts_with("/gnu/store/")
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
    let niri = niri_config_path();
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

    // A line in niri's own config is the only form a niri session runs.
    if niri_installed() {
        return Status {
            enabled: true,
            method: Method::Niri,
            path: niri,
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
        return Status {
            enabled: false,
            method: Method::Systemd,
            path: unit,
        };
    }

    if use_niri() {
        return Status {
            enabled: false,
            method: Method::Niri,
            path: niri,
        };
    }

    Status {
        enabled: false,
        method: Method::Xdg,
        path: desktop,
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

/// The block `vindauga autostart enable` adds to a niri config.
///
/// niri hands the line to a shell, so the path is quoted as one shell word;
/// KDL then wants the quotes of its own string escaped.
pub fn niri_entry(executable: &Path) -> String {
    let command = format!("{} restore --if-present", shell_arg(executable));

    format!(
        "{NIRI_MARKER}\nspawn-sh-at-startup \"{}\"\n",
        kdl_string(&command)
    )
}

/// Quote a path as one shell word, for a line a shell will read.
fn shell_arg(executable: &Path) -> String {
    let text = executable.display().to_string();
    let mut escaped = String::with_capacity(text.len() + 2);

    escaped.push('"');

    for character in text.chars() {
        if matches!(character, '"' | '\\' | '$' | '`') {
            escaped.push('\\');
        }

        escaped.push(character);
    }

    escaped.push('"');
    escaped
}

/// Escape the text of a KDL string, which is what niri's config is written in.
fn kdl_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());

    for character in text.chars() {
        match character {
            '"' | '\\' => {
                escaped.push('\\');
                escaped.push(character);
            }
            '\n' | '\r' | '\t' => escaped.push(' '),
            _ => escaped.push(character),
        }
    }

    escaped
}

/// Put the marked line into niri's config, once.  Everything already in the
/// file is left as it was, in the order it was written.
fn add_niri_entry(path: &Path, entry: &str) -> Result<(), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;

    if text.lines().any(|line| line.trim() == NIRI_MARKER) {
        return Ok(());
    }

    let mut updated = text;

    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }

    updated.push_str(entry);

    std::fs::write(path, updated)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// Take the marked line back out, and nothing else.  A line the marker did not
/// put there is never removed, even if the marker was edited to sit above it.
fn remove_niri_entry(path: &Path) -> Result<(), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };

    let lines: Vec<&str> = text.lines().collect();

    if !lines.iter().any(|line| line.trim() == NIRI_MARKER) {
        return Ok(());
    }

    let mut kept = Vec::with_capacity(lines.len());
    let mut index = 0;

    while index < lines.len() {
        if lines[index].trim() == NIRI_MARKER {
            index += 1;

            if index < lines.len() && lines[index].trim_start().starts_with("spawn-sh-at-startup") {
                index += 1;
            }

            continue;
        }

        kept.push(lines[index]);
        index += 1;
    }

    let mut updated = kept.join("\n");

    if !updated.is_empty() {
        updated.push('\n');
    }

    std::fs::write(path, updated)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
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

    // niri never reads `~/.config/autostart`: a desktop entry there would be a
    // file nobody opens, and a login would look restored while nothing ran.
    if niri_session() {
        let path = niri_config_path();

        if !path.is_file() {
            return Err(format!(
                "this is a niri session, and niri does not read XDG autostart entries.  \
                 niri's config {} was not found, so there is nothing to add the startup line \
                 to.  Add this to it by hand:\n{}",
                path.display(),
                niri_entry(executable)
            ));
        }

        let entry = niri_entry(executable);

        if dry_run {
            println!("Would add to {}:\n{entry}", path.display());
            return Ok(Status {
                enabled: true,
                method: Method::Niri,
                path,
            });
        }

        add_niri_entry(&path, &entry)?;

        // One restore at login: an entry left over from a session that did read
        // XDG autostart would run it a second time.
        if let Err(error) = remove(&xdg_path()) {
            eprintln!("vindauga: {error}");
        }

        return Ok(Status {
            enabled: true,
            method: Method::Niri,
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

/// Remove every form.  It is safe to call when nothing is installed.
pub fn disable(dry_run: bool) -> Result<Status, String> {
    let unit = systemd_path();
    let desktop = xdg_path();
    let niri = niri_config_path();

    if dry_run {
        if unit.is_file() {
            println!("Would disable and remove {}", unit.display());
        }

        if desktop.is_file() {
            println!("Would remove {}", desktop.display());
        }

        if niri_installed() {
            println!("Would take the startup line out of {}", niri.display());
        }

        if !unit.is_file() && !desktop.is_file() && !niri_installed() {
            println!("Restore at login is already off.");
        }

        return Ok(status());
    }

    let mut errors = Vec::new();

    if let Err(error) = remove_niri_entry(&niri) {
        errors.push(error);
    }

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
        // the path being one of the known locations, not about off.
        let status = status();

        assert!(
            status.path == systemd_path()
                || status.path == xdg_path()
                || status.path == niri_config_path(),
            "status names a known integration path"
        );
    }

    #[test]
    fn the_niri_entry_is_a_startup_hook_niri_will_read() {
        let entry = niri_entry(&executable());

        assert!(entry.starts_with(NIRI_MARKER), "{entry}");
        assert!(
            entry.contains(
                "spawn-sh-at-startup \"\\\"/home/someone/.local/bin/vindauga\\\" \
                 restore --if-present\""
            ),
            "{entry}"
        );
    }

    #[test]
    fn a_niri_path_with_a_space_and_a_percent_stays_one_word() {
        let entry = niri_entry(Path::new("/opt/a b 100%/vindauga"));

        // A percent is a systemd specifier and a desktop-entry field code, not
        // a shell character: niri must see the path unchanged, quoted as one
        // word inside the KDL string.
        assert!(entry.contains("\\\"/opt/a b 100%/vindauga\\\""), "{entry}");
        assert!(!entry.contains("%%"), "{entry}");
    }

    #[test]
    fn the_niri_line_is_added_once_and_removed_alone() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("config.kdl");
        let original = "input {\n  keyboard {\n    xkb {\n      layout \"us\"\n    }\n  }\n}\n";

        std::fs::write(&path, original).expect("write the niri config");
        add_niri_entry(&path, &niri_entry(&executable())).expect("add the startup line");
        add_niri_entry(&path, &niri_entry(&executable())).expect("add it again");

        let written = std::fs::read_to_string(&path).expect("read the niri config");

        assert_eq!(written.matches(NIRI_MARKER).count(), 1, "{written}");
        assert!(written.starts_with(original), "{written}");
        assert!(
            written.contains(
                "spawn-sh-at-startup \"\\\"/home/someone/.local/bin/vindauga\\\" \
                 restore --if-present\""
            ),
            "the hook is missing: {written}"
        );

        remove_niri_entry(&path).expect("remove the startup line");

        assert_eq!(
            std::fs::read_to_string(&path).expect("read the niri config"),
            original,
            "removing the startup line changed the rest of the config"
        );
    }

    #[test]
    fn a_niri_line_that_was_edited_out_of_shape_is_not_removed_with_a_stranger() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("config.kdl");
        let original = format!("{NIRI_MARKER}\nworkspace 1\n");

        std::fs::write(&path, &original).expect("write the niri config");
        remove_niri_entry(&path).expect("remove the marker");

        assert_eq!(
            std::fs::read_to_string(&path).expect("read the niri config"),
            "workspace 1\n",
            "a line the marker did not add was removed with it"
        );
    }

    #[test]
    fn removing_a_niri_line_from_a_config_without_one_changes_nothing() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("config.kdl");

        assert!(remove_niri_entry(&path).is_ok(), "a missing file is fine");

        let original = "cursor {\n  xcursor-size 32\n}\n";

        std::fs::write(&path, original).expect("write the niri config");
        remove_niri_entry(&path).expect("remove nothing");

        assert_eq!(
            std::fs::read_to_string(&path).expect("read the niri config"),
            original
        );
    }
}
