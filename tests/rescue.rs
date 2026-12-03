// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! `vindauga rescue`, exercised without a compositor.
//!
//! A rescue needs a backend to restore a displayed arrangement, but a missing
//! transaction and an interrupted Keep both have to work before any Wayland
//! socket is opened.  These tests deliberately remove the session variables and
//! use a throwaway state directory, so they cannot touch the real desk.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::json;

struct Sandbox {
    root: PathBuf,
    state: PathBuf,
    config: PathBuf,
    home: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "vindauga-rescue-test-{}-{name}",
            std::process::id()
        ));
        let state = root.join("state");
        let config = root.join("config");
        let home = root.join("home");

        let _ = fs::remove_dir_all(&root);

        for directory in [&state, &config, &home] {
            fs::create_dir_all(directory).expect("create sandbox directory");
        }

        Self {
            root,
            state,
            config,
            home,
        }
    }

    fn state_file(&self, name: &str) -> PathBuf {
        self.state.join("vindauga").join(name)
    }

    fn write_transaction(&self, phase: &str) {
        let before = json!({
            "displays": {
                "HEADLESS-1": {
                    "enabled": true,
                    "mode": {
                        "width": 1280,
                        "height": 720,
                        "refresh_mhz": 60000,
                        "preferred": false
                    },
                    "scale": 1.0,
                    "transform": "normal",
                    "position": [0, 0],
                    "vrr": "off"
                }
            }
        });
        let pending = json!({
            "displays": {
                "HEADLESS-1": {
                    "enabled": true,
                    "mode": {
                        "width": 1920,
                        "height": 1080,
                        "refresh_mhz": 60000,
                        "preferred": false
                    },
                    "scale": 1.0,
                    "transform": "normal",
                    "position": [0, 0],
                    "vrr": "off"
                }
            }
        });
        let transaction = json!({
            "id": "test-transaction",
            "backend": "wlr-output-management",
            "session": "",
            "owner_pid": 0,
            "started_at": 1,
            "updated_at": 2,
            "phase": phase,
            "before": before,
            "pending": pending
        });
        let path = self.state_file("transaction.json");

        fs::create_dir_all(path.parent().expect("the state directory"))
            .expect("create the transaction directory");
        fs::write(
            path,
            serde_json::to_vec_pretty(&transaction).expect("serialize the transaction"),
        )
        .expect("write the transaction");
    }

    fn run(&self, arguments: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_vindauga"))
            .args(arguments)
            .env("XDG_CONFIG_HOME", &self.config)
            .env("XDG_STATE_HOME", &self.state)
            .env("HOME", &self.home)
            .env_remove("NIRI_SOCKET")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("XDG_SESSION_ID")
            .output()
            .expect("run vindauga")
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_output(output: &Output) -> serde_json::Value {
    serde_json::from_str(stdout(output).trim()).expect("the output is JSON")
}

fn mode(path: &Path, width: u64) -> bool {
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(path).expect("read the saved layout"))
            .expect("the saved layout is JSON");

    saved["layout"]["displays"]["HEADLESS-1"]["mode"]["width"] == width
}

#[test]
fn rescue_without_a_transaction_needs_no_compositor() {
    let sandbox = Sandbox::new("nothing");

    let output = sandbox.run(&["rescue", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(json_output(&output), json!({ "pending": false }));
}

#[test]
fn history_without_a_settled_transaction_is_quiet() {
    let sandbox = Sandbox::new("history-empty");

    let output = sandbox.run(&["history", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(json_output(&output), json!({ "transactions": [] }));
}

#[test]
fn rescue_finishes_an_interrupted_keep_without_a_compositor() {
    let sandbox = Sandbox::new("keep");

    sandbox.write_transaction("keeping");

    let output = sandbox.run(&["rescue", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));

    let report = json_output(&output);

    assert_eq!(report["pending"], true);
    assert_eq!(report["action"], "kept");
    assert_eq!(report["phase"], "keeping");
    assert!(!sandbox.state_file("transaction.json").exists());
    assert!(mode(&sandbox.state_file("layout.json"), 1920));

    let history: serde_json::Value = serde_json::from_slice(
        &fs::read(sandbox.state_file("history.json")).expect("read the history"),
    )
    .expect("the history is JSON");

    assert_eq!(history["entries"][0]["outcome"], "kept");
    assert_eq!(history["entries"][0]["id"], "test-transaction");

    let output = sandbox.run(&["history", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));

    let history = json_output(&output);

    assert_eq!(history["transactions"][0]["outcome"], "kept");
    assert_eq!(
        history["transactions"][0]["detail"],
        "finished by vindauga rescue"
    );
}

#[test]
fn a_keep_dry_run_leaves_the_transaction_and_the_saved_layout_alone() {
    let sandbox = Sandbox::new("keep-dry");

    sandbox.write_transaction("keeping");

    let output = sandbox.run(&["rescue", "--dry-run", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(json_output(&output)["action"], "would-keep");
    assert!(sandbox.state_file("transaction.json").exists());
    assert!(!sandbox.state_file("layout.json").exists());
}

#[test]
fn a_malformed_transaction_is_reported_and_kept_for_inspection() {
    let sandbox = Sandbox::new("broken");
    let path = sandbox.state_file("transaction.json");

    fs::create_dir_all(path.parent().expect("the state directory"))
        .expect("create the transaction directory");
    fs::write(&path, b"{not json").expect("write a broken transaction");

    let output = sandbox.run(&["rescue"]);

    assert!(!output.status.success(), "a broken transaction must fail");
    assert!(
        stderr(&output).contains("could not read"),
        "{}",
        stderr(&output)
    );
    assert!(path.exists());

    let output = sandbox.run(&["rescue", "--discard", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(json_output(&output)["action"], "discarded");
    assert_eq!(json_output(&output)["unreadable"], true);
    assert!(!path.exists());
}

#[test]
fn rescue_discard_needs_no_compositor() {
    let sandbox = Sandbox::new("discard");

    sandbox.write_transaction("applied");

    let output = sandbox.run(&["rescue", "--discard", "--json"]);

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(json_output(&output)["action"], "discarded");
    assert!(!sandbox.state_file("transaction.json").exists());

    let history: serde_json::Value = serde_json::from_slice(
        &fs::read(sandbox.state_file("history.json")).expect("read the history"),
    )
    .expect("the history is JSON");

    assert_eq!(history["entries"][0]["outcome"], "abandoned");
}
