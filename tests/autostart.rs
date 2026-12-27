// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The login-restore command, exercised in a throwaway XDG tree with a fake
//! `systemctl`.  Nothing here touches the real user manager.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    root: PathBuf,
    config: PathBuf,
    state: PathBuf,
    home: PathBuf,
    empty_bin: PathBuf,
    fake_bin: PathBuf,
    launcher: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "vindauga-autostart-test-{}-{name}",
            std::process::id()
        ));
        let config = root.join("config");
        let state = root.join("state");
        let home = root.join("home");
        let empty_bin = root.join("empty-bin");
        let fake_bin = root.join("fake-bin");
        let launcher = root.join("bin/vindauga");

        let _ = fs::remove_dir_all(&root);

        for directory in [&config, &state, &home, &empty_bin, &fake_bin] {
            fs::create_dir_all(directory).expect("create sandbox directory");
        }

        fs::create_dir_all(launcher.parent().expect("launcher directory"))
            .expect("create launcher directory");

        // A symlink outside target/ is the stable path a login service should
        // name; the test harness uses one so it exercises the same guard as an
        // installed binary.
        #[cfg(unix)]
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_vindauga"), &launcher)
            .expect("link test binary");

        let systemctl = fake_bin.join("systemctl");
        let script = format!(
            "#!{}\n\
             if [ -n \"$FAKE_LOG\" ]; then printf '%s\\n' \"$*\" >> \"$FAKE_LOG\"; fi\n\
             case \"$*\" in\n\
               *show-environment*) exit 0 ;;\n\
               *is-enabled*) exit \"${{FAKE_IS_ENABLED:-0}}\" ;;\n\
               *enable*) exit \"${{FAKE_ENABLE_STATUS:-0}}\" ;;\n\
               *disable*) exit \"${{FAKE_DISABLE_STATUS:-0}}\" ;;\n\
               *is-active*) exit \"${{FAKE_TARGET_STATUS:-0}}\" ;; *) exit 0 ;;\n\
             esac\n",
            find_shell().display()
        );

        fs::write(&systemctl, script).expect("write fake systemctl");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;

            fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755))
                .expect("make fake systemctl executable");
        }

        Self {
            root,
            config,
            state,
            home,
            empty_bin,
            fake_bin,
            launcher,
        }
    }

    fn unit(&self) -> PathBuf {
        self.config.join("systemd/user/vindauga-restore.service")
    }

    fn desktop(&self) -> PathBuf {
        self.config.join("autostart/vindauga-restore.desktop")
    }

    fn run_with_env(&self, path: &Path, arguments: &[&str], extra: &[(&str, &str)]) -> Output {
        let mut command = Command::new(&self.launcher);

        command
            .args(arguments)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("XDG_STATE_HOME", &self.state)
            .env("HOME", &self.home)
            .env("PATH", path)
            // The sandbox is a session of its own: whatever desktop the test
            // runner happens to be inside must not pick the mechanism.
            .env_remove("NIRI_SOCKET")
            .env_remove("XDG_CURRENT_DESKTOP")
            .env_remove("WAYLAND_DISPLAY");

        for (name, value) in extra {
            command.env(name, value);
        }

        command.output().expect("run vindauga")
    }

    fn run(&self, path: &Path, arguments: &[&str]) -> Output {
        self.run_with_env(path, arguments, &[])
    }

    fn run_fake(&self, arguments: &[&str]) -> Output {
        self.run(&self.fake_bin, arguments)
    }

    fn run_without_systemd(&self, arguments: &[&str]) -> Output {
        self.run(&self.empty_bin, arguments)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The test process's PATH is the one a Guix build gives it; `/bin/sh` is not
/// guaranteed to exist inside a build sandbox, so name the absolute shell that
/// is actually available.
fn find_shell() -> PathBuf {
    for name in ["bash", "sh"] {
        if let Some(path) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&path) {
                let candidate = directory.join(name);

                if candidate.is_file() {
                    return candidate;
                }
            }
        }
    }

    PathBuf::from("/bin/sh")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn a_systemd_round_trip_writes_reports_and_removes_the_unit() {
    let sandbox = Sandbox::new("systemd");

    let enabled = sandbox.run_fake(&["autostart", "enable"]);

    assert!(enabled.status.success(), "{}", stderr(&enabled));
    assert!(sandbox.unit().is_file());
    assert!(!sandbox.desktop().exists());

    let status = sandbox.run_fake(&["autostart", "status", "--json"]);
    let json: serde_json::Value =
        serde_json::from_str(stdout(&status).trim()).expect("status is JSON");

    assert_eq!(json["enabled"], true);
    assert_eq!(json["method"], "systemd");
    assert_eq!(json["label"], "systemd user service");

    let disabled = sandbox.run_fake(&["autostart", "disable"]);

    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert!(!sandbox.unit().exists());

    let status = sandbox.run_fake(&["autostart", "status", "--json"]);
    let json: serde_json::Value =
        serde_json::from_str(stdout(&status).trim()).expect("status is JSON");

    assert_eq!(json["enabled"], false);
}

#[test]
fn without_a_user_manager_the_desktop_entry_is_used() {
    let sandbox = Sandbox::new("xdg");

    let enabled = sandbox.run_without_systemd(&["autostart", "enable"]);

    assert!(enabled.status.success(), "{}", stderr(&enabled));
    assert!(sandbox.desktop().is_file());
    assert!(!sandbox.unit().exists());

    let status = sandbox.run_without_systemd(&["autostart", "status", "--json"]);
    let json: serde_json::Value =
        serde_json::from_str(stdout(&status).trim()).expect("status is JSON");

    assert_eq!(json["enabled"], true);
    assert_eq!(json["method"], "xdg");

    let disabled = sandbox.run_without_systemd(&["autostart", "disable"]);

    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert!(!sandbox.desktop().exists());
}

#[test]
fn a_user_manager_without_the_graphical_target_uses_xdg() {
    let sandbox = Sandbox::new("no-target");

    let enabled = sandbox.run_with_env(
        &sandbox.fake_bin,
        &["autostart", "enable"],
        &[("FAKE_TARGET_STATUS", "1")],
    );

    assert!(
        enabled.status.success(),
        "{}: {}",
        stdout(&enabled),
        stderr(&enabled)
    );
    assert!(sandbox.desktop().is_file());
    assert!(!sandbox.unit().exists());

    let status = sandbox.run_with_env(
        &sandbox.fake_bin,
        &["autostart", "status", "--json"],
        &[("FAKE_TARGET_STATUS", "1")],
    );
    let json: serde_json::Value =
        serde_json::from_str(stdout(&status).trim()).expect("status is JSON");

    assert_eq!(json["enabled"], true);
    assert_eq!(json["method"], "xdg");
}

#[test]
fn a_failed_systemd_enable_keeps_the_working_xdg_entry() {
    let sandbox = Sandbox::new("rollback");

    let xdg = sandbox.run_without_systemd(&["autostart", "enable"]);

    assert!(xdg.status.success(), "{}", stderr(&xdg));
    assert!(sandbox.desktop().is_file());

    let failed = sandbox.run_with_env(
        &sandbox.fake_bin,
        &["autostart", "enable"],
        &[("FAKE_ENABLE_STATUS", "1")],
    );

    assert!(!failed.status.success(), "enable should have failed");
    assert!(
        stderr(&failed).contains("could not enable"),
        "{}",
        stderr(&failed)
    );
    assert!(!sandbox.unit().exists());
    assert!(
        sandbox.desktop().is_file(),
        "the working XDG entry was removed by a failed enable"
    );
}

#[test]
fn a_failed_replacement_restores_the_previous_unit_and_reenables_it() {
    let sandbox = Sandbox::new("replacement");
    let log = sandbox.root.join("systemctl.log");

    fs::create_dir_all(sandbox.unit().parent().expect("unit directory"))
        .expect("create unit directory");
    fs::write(sandbox.unit(), "old unit\n").expect("write previous unit");

    let failed = sandbox.run_with_env(
        &sandbox.fake_bin,
        &["autostart", "enable"],
        &[
            ("FAKE_ENABLE_STATUS", "1"),
            ("FAKE_IS_ENABLED", "0"),
            ("FAKE_LOG", log.to_str().expect("log path")),
        ],
    );

    assert!(!failed.status.success(), "enable should have failed");
    assert_eq!(
        fs::read_to_string(sandbox.unit()).expect("read restored unit"),
        "old unit\n"
    );

    let calls = fs::read_to_string(&log).expect("read systemctl log");
    let enables = calls
        .lines()
        .filter(|line| line.contains("enable vindauga-restore.service"))
        .count();

    assert!(
        enables >= 2,
        "the old enabled state was not restored: {calls}"
    );
}

#[test]
fn restore_if_present_reports_an_unreadable_saved_layout() {
    let sandbox = Sandbox::new("unreadable");
    let layout = sandbox.state.join("vindauga/layout.json");

    fs::create_dir_all(layout.parent().expect("layout directory"))
        .expect("create layout directory");
    fs::write(&layout, "{ not json").expect("write a broken layout");

    let output = sandbox.run_without_systemd(&["restore", "--if-present"]);

    assert!(
        !output.status.success(),
        "a layout that could not be read was reported as restored"
    );
    assert!(
        stderr(&output).contains("could not read"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn restore_if_present_reports_a_layout_that_names_no_display() {
    let sandbox = Sandbox::new("empty-layout");
    let layout = sandbox.state.join("vindauga/layout.json");

    fs::create_dir_all(layout.parent().expect("layout directory"))
        .expect("create layout directory");
    fs::write(
        &layout,
        r#"{"backend":"wlr-output-management","saved_at":0,"layout":{"displays":{}}}"#,
    )
    .expect("write an empty layout");

    let output = sandbox.run_without_systemd(&["restore", "--if-present"]);

    assert!(
        !output.status.success(),
        "a layout with no display was reported as restored"
    );
    assert!(
        stderr(&output).contains("names no display"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_niri_session_gets_a_startup_line_in_niris_own_config() {
    let sandbox = Sandbox::new("niri");
    let niri_config = sandbox.config.join("niri/config.kdl");
    let original = "input {\n  keyboard {\n    xkb {\n      layout \"us\"\n    }\n  }\n}\n";

    fs::create_dir_all(niri_config.parent().expect("niri directory"))
        .expect("create the niri directory");
    fs::write(&niri_config, original).expect("write the niri config");

    let enabled = sandbox.run_with_env(
        &sandbox.empty_bin,
        &["autostart", "enable"],
        &[("XDG_CURRENT_DESKTOP", "niri")],
    );

    assert!(enabled.status.success(), "{}", stderr(&enabled));
    assert!(
        !sandbox.desktop().exists(),
        "a niri session never reads an XDG autostart entry"
    );

    let written = fs::read_to_string(&niri_config).expect("read the niri config");

    assert!(written.contains("spawn-sh-at-startup"), "{written}");
    assert!(written.contains("restore --if-present"), "{written}");
    assert!(written.starts_with(original), "{written}");

    let status = sandbox.run_with_env(
        &sandbox.empty_bin,
        &["autostart", "status", "--json"],
        &[("XDG_CURRENT_DESKTOP", "niri")],
    );
    let json: serde_json::Value =
        serde_json::from_str(stdout(&status).trim()).expect("status is JSON");

    assert_eq!(json["enabled"], true);
    assert_eq!(json["method"], "niri");

    let disabled = sandbox.run_with_env(
        &sandbox.empty_bin,
        &["autostart", "disable"],
        &[("XDG_CURRENT_DESKTOP", "niri")],
    );

    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert_eq!(
        fs::read_to_string(&niri_config).expect("read the niri config"),
        original,
        "disabling changed the rest of the niri config"
    );
}

#[test]
fn a_niri_session_without_a_config_is_told_the_line_to_add() {
    let sandbox = Sandbox::new("niri-no-config");
    let output = sandbox.run_with_env(
        &sandbox.empty_bin,
        &["autostart", "enable"],
        &[("XDG_CURRENT_DESKTOP", "niri")],
    );

    assert!(
        !output.status.success(),
        "an integration niri will not read was reported as installed"
    );
    assert!(
        stderr(&output).contains("spawn-sh-at-startup"),
        "{}",
        stderr(&output)
    );
    assert!(
        !sandbox.desktop().exists(),
        "a dead XDG entry was written for niri"
    );
}

#[test]
fn startup_restore_is_a_no_op_before_the_first_save() {
    let sandbox = Sandbox::new("fresh");

    let output = sandbox.run_without_systemd(&["restore", "--if-present"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stdout(&output).contains("Nothing is saved"));
    assert!(
        stderr(&output).is_empty(),
        "a fresh login should not report an error: {}",
        stderr(&output)
    );
    assert!(
        fs::read_dir(&sandbox.state)
            .expect("read state directory")
            .next()
            .is_none(),
        "a no-op startup restore must not create layout, transaction or history state"
    );
}
