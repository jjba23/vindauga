// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Headless GTK integration tests.
//!
//! Run them through `scripts/ui-headless-test.sh`, which starts an isolated
//! headless Sway with two virtual outputs.  The test binary deliberately has a
//! single main: GTK is process-global and must be initialized once, and every
//! scenario must finish before the next window is built.
//!
//! The window tests drive the real Apply, Keep and Revert buttons.  The close
//! test closes the real `ApplicationWindow` and then simulates the next login
//! by making the persisted transaction look like its owner has exited.  The
//! Identify tests inspect the real layer surfaces: no keyboard mode, and no
//! keyboard dismissal on the layer-shell path; Escape closes the fullscreen
//! fallback.

use std::cell::RefCell;
use std::env;
use std::fs;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;
use gtk4_layer_shell::{KeyboardMode, LayerShell};
use vindauga::backend::{Backend, BackendError, Features, Kind};
use vindauga::model::{Layout, Mode, Output, Transform, Vrr};
use vindauga::state::{SavedLayout, UiState, state_directory, transaction_path};
use vindauga::transaction::{self, Outcome, Phase, TransactionStore};
use vindauga::{Settings, Theme};

static NEXT_APPLICATION: AtomicU64 = AtomicU64::new(1);

fn main() {
    if env::var_os("VINDAUGA_UI_TEST").is_none() {
        println!("ui: skipped (run scripts/ui-headless-test.sh for the headless GTK suite)");

        return;
    }

    let root = env::var_os("VINDAUGA_UI_TEST_ROOT")
        .expect("the headless UI runner must name its private state root");

    assert!(
        state_directory().starts_with(&root),
        "the UI test must never reset a real user state directory"
    );

    if env::var_os("WAYLAND_DISPLAY").is_none() {
        fail("VINDAUGA_UI_TEST is set, but there is no WAYLAND_DISPLAY");
    }

    gtk::init().expect("initialize GTK");

    let display = gtk::gdk::Display::default().expect("GTK has a display");

    assert_eq!(
        display.type_().name(),
        "GdkWaylandDisplay",
        "the GTK test suite needs a Wayland display"
    );
    assert!(
        gtk4_layer_shell::is_supported(),
        "the headless compositor does not advertise wlr-layer-shell"
    );

    reset_state();
    apply_keep_flow();
    apply_revert_flow();
    close_leaves_recovery_record();
    identify_layer_shell_has_no_keyboard_focus();
    identify_fallback_closes_on_escape();

    println!("ui: apply/keep/revert/close and identify checks passed");
}

fn settings() -> Settings {
    Settings {
        theme: Theme::Dark,
        // Long enough that the test's button clicks, not the countdown, decide
        // the transaction.
        confirm_seconds: 60,
        ..Settings::default()
    }
}

fn ui() -> UiState {
    UiState {
        // The Keep path offers login restore the first time.  The test is
        // about the transaction and layout, not the user's user manager.
        login_restore_offered: Some(true),
        preview: Some(false),
        auto_apply: Some(false),
        ..UiState::default()
    }
}

fn reset_state() {
    let directory = state_directory();

    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("create test state directory");
}

fn fail(message: &str) -> ! {
    eprintln!("ui: {message}");
    std::process::exit(1);
}

fn application() -> gtk::Application {
    let number = NEXT_APPLICATION.fetch_add(1, Ordering::Relaxed);
    let application = gtk::Application::builder()
        .application_id(format!(
            "org.jointhefreeworld.vindauga.integration.app{number}"
        ))
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();

    application
        .register(None::<&gtk::gio::Cancellable>)
        .expect("register the GTK test application");

    application
}

fn output(connector: &str, position: (i32, i32)) -> Output {
    let mode = Mode::preferred(1280, 720, 60_000);

    Output {
        connector: connector.to_owned(),
        description: connector.to_owned(),
        make: String::new(),
        model: String::new(),
        serial: None,
        physical_mm: None,
        modes: vec![mode.clone()],
        current: Some(mode),
        enabled: true,
        position,
        scale: 1.0,
        transform: Transform::Normal,
        vrr: Vrr::Off,
        vrr_supported: false,
    }
}

fn outputs() -> Vec<Output> {
    vec![
        output("HEADLESS-1", (0, 0)),
        output("HEADLESS-2", (1280, 0)),
    ]
}

fn initial_layout() -> Layout {
    Layout::from_outputs(&outputs())
}

#[derive(Default)]
struct FakeState {
    outputs: Vec<Output>,
    applied: Vec<Layout>,
}

struct FakeBackend {
    state: Rc<RefCell<FakeState>>,
}

impl FakeBackend {
    fn new() -> (Self, Rc<RefCell<FakeState>>) {
        let state = Rc::new(RefCell::new(FakeState {
            outputs: outputs(),
            applied: Vec::new(),
        }));

        (
            Self {
                state: Rc::clone(&state),
            },
            state,
        )
    }
}

impl Backend for FakeBackend {
    fn kind(&self) -> Kind {
        Kind::Wlr
    }

    fn detail(&self) -> String {
        "headless GTK test backend".to_owned()
    }

    fn features(&self) -> Features {
        Features::default()
    }

    fn outputs(&mut self) -> Result<Vec<Output>, BackendError> {
        Ok(self.state.borrow().outputs.clone())
    }

    fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
        let mut state = self.state.borrow_mut();

        state.applied.push(layout.clone());

        for (connector, desired) in layout.iter() {
            let Some(output) = state
                .outputs
                .iter_mut()
                .find(|output| output.connector == *connector)
            else {
                continue;
            };

            output.enabled = desired.enabled;
            output.position = desired.position;
            output.scale = desired.scale;
            output.transform = desired.transform;
            output.vrr = desired.vrr;
            output.current = if desired.enabled {
                desired
                    .mode
                    .clone()
                    .or_else(|| output.preferred_mode().cloned())
            } else {
                None
            };
        }

        Ok(())
    }
}

fn apply_keep_flow() {
    reset_state();

    let (backend, state) = FakeBackend::new();
    let session = vindauga::ui::test_support::Session::new(settings(), Box::new(backend), ui());

    assert!(
        !session.apply_is_sensitive(),
        "Apply must be disabled before an edit"
    );

    session.edit_scale("HEADLESS-1", 1.25);

    assert!(
        session.apply_is_sensitive(),
        "Apply must be enabled after an edit"
    );

    session.click_apply();
    session.process_events();

    assert_eq!(
        state.borrow().applied.len(),
        1,
        "clicking Apply should reach the backend once"
    );
    assert_eq!(
        TransactionStore::open()
            .expect("open transaction store")
            .phase(),
        Some(Phase::Applied)
    );
    assert!(
        SavedLayout::load().is_none(),
        "Apply alone must not write layout.json"
    );
    assert!(
        session.banner_has_keep() && session.banner_has_revert(),
        "the confirmation banner must offer Keep and Revert"
    );
    assert!(
        session.banner_text().contains("Reverting"),
        "the confirmation banner should announce the countdown"
    );

    session.click_keep();
    session.process_events();

    assert!(
        !transaction_path().exists(),
        "Keep must settle the persisted transaction"
    );

    let saved = SavedLayout::load().expect("Keep writes layout.json");

    assert_eq!(
        saved.layout.get("HEADLESS-1").expect("saved display").scale,
        1.25
    );
    assert_eq!(
        transaction::history().expect("read history")[0].outcome,
        Outcome::Kept
    );
    assert!(
        !session.banner_has_keep() && !session.banner_has_revert(),
        "Keep should replace the countdown with a success banner"
    );
}

fn apply_revert_flow() {
    reset_state();
    SavedLayout::new(Kind::Wlr.name(), initial_layout())
        .save()
        .expect("save the starting layout");

    let (backend, state) = FakeBackend::new();
    let session = vindauga::ui::test_support::Session::new(settings(), Box::new(backend), ui());

    session.edit_scale("HEADLESS-1", 1.25);
    session.click_apply();
    session.process_events();

    assert!(
        session.banner_has_keep() && session.banner_has_revert(),
        "the Revert button must be visible before it is clicked"
    );

    session.click_revert();
    session.process_events();

    assert!(
        !transaction_path().exists(),
        "Revert must settle the persisted transaction"
    );

    let saved = SavedLayout::load().expect("Revert writes layout.json");

    assert_eq!(
        saved.layout.get("HEADLESS-1").expect("saved display").scale,
        1.0
    );
    assert_eq!(
        state.borrow().outputs[0].scale,
        1.0,
        "the backend must receive the previous scale"
    );
    assert_eq!(
        transaction::history().expect("read history")[0].outcome,
        Outcome::Reverted
    );
    assert!(
        !session.banner_has_keep() && !session.banner_has_revert(),
        "Revert should replace the countdown with a success banner"
    );
}

fn close_leaves_recovery_record() {
    reset_state();
    SavedLayout::new(Kind::Wlr.name(), initial_layout())
        .save()
        .expect("save the starting layout");

    let (backend, _state) = FakeBackend::new();
    let session = vindauga::ui::test_support::Session::new(settings(), Box::new(backend), ui());

    session.edit_scale("HEADLESS-1", 1.25);
    session.click_apply();
    session.process_events();

    assert_eq!(
        TransactionStore::open()
            .expect("open transaction store")
            .phase(),
        Some(Phase::Applied)
    );

    session.close();
    session.process_events();

    assert!(
        !session.window().is_visible(),
        "closing the window should hide it"
    );
    assert_eq!(
        TransactionStore::open()
            .expect("open transaction store")
            .phase(),
        Some(Phase::Applied),
        "close must leave the recovery record for the next start"
    );
    assert_eq!(
        SavedLayout::load()
            .expect("the starting layout is still there")
            .layout
            .get("HEADLESS-1")
            .expect("saved display")
            .scale,
        1.0,
        "close must not save the unkept arrangement"
    );
    assert!(
        fs::read_to_string(vindauga::state::ui_path())
            .expect("close writes ui.json")
            .contains("window_width"),
        "the close handler should remember the window size"
    );

    drop(session);

    // The next login is a different process.  Simulate that without spawning
    // one by making the persisted owner look already dead.
    let bytes = fs::read(transaction_path()).expect("read transaction");
    let mut record: serde_json::Value =
        serde_json::from_slice(&bytes).expect("transaction is JSON");

    record["owner_pid"] = serde_json::json!(0);
    record["owner_start"] = serde_json::Value::Null;
    fs::write(
        transaction_path(),
        serde_json::to_vec_pretty(&record).expect("serialize transaction"),
    )
    .expect("write orphaned transaction");

    let (mut backend, recovered) = FakeBackend::new();
    let notice = transaction::recover_automatic(&mut backend)
        .expect("recover the closed window's transaction");

    assert!(notice.is_some(), "recovery should report what it did");
    assert!(
        !transaction_path().exists(),
        "recovery should settle the transaction"
    );
    assert_eq!(
        recovered.borrow().outputs[0].scale,
        1.0,
        "the next start must restore the recorded before arrangement"
    );
    assert_eq!(
        transaction::history().expect("read history")[0].outcome,
        Outcome::Recovered
    );
}

fn identify_layer_shell_has_no_keyboard_focus() {
    let application = application();
    let windows = vindauga::identify::test_support::show(&application, &outputs(), 30, false);

    assert_eq!(windows.len(), 2, "one overlay per enabled output");

    for window in &windows {
        assert!(
            window.is_layer_window(),
            "Identify must use a layer surface when the compositor supports it"
        );
        assert_eq!(
            window.keyboard_mode(),
            KeyboardMode::None,
            "a layer-shell Identify overlay must not take keyboard focus"
        );
        assert!(
            !window.is_active(),
            "an Identify overlay must not become the active window"
        );
        assert!(
            window.is_visible(),
            "the layer-shell overlay should be presented"
        );

        for controller in key_controllers(window) {
            let _: bool = controller.emit_by_name(
                "key-pressed",
                &[
                    &gtk::gdk::Key::Escape.into_glib(),
                    &0u32,
                    &gtk::gdk::ModifierType::empty(),
                ],
            );
        }
    }

    drain();

    for window in &windows {
        assert!(
            window.is_visible(),
            "Escape must not dismiss a layer-shell overlay; it has no keyboard focus"
        );
        window.close();
    }

    drain();

    for window in &windows {
        assert!(
            !window.is_visible(),
            "closing the layer-shell overlay should hide it"
        );
    }
}

fn identify_fallback_closes_on_escape() {
    let application = application();
    let windows = vindauga::identify::test_support::show(&application, &outputs(), 30, true);

    assert_eq!(windows.len(), 2, "one fallback window per enabled output");

    for window in &windows {
        assert!(
            !window.is_layer_window(),
            "the forced fallback must use ordinary fullscreen windows"
        );
    }

    let mut handled = false;

    for window in &windows {
        for controller in key_controllers(window) {
            handled |= controller.emit_by_name::<bool>(
                "key-pressed",
                &[
                    &gtk::gdk::Key::Escape.into_glib(),
                    &0u32,
                    &gtk::gdk::ModifierType::empty(),
                ],
            );
        }
    }

    assert!(handled, "Escape should be consumed by the overlay");
    drain();

    for window in &windows {
        assert!(
            !window.is_visible(),
            "Escape should close every fallback overlay"
        );
    }
}

fn key_controllers(window: &gtk::Window) -> Vec<gtk::EventControllerKey> {
    window
        .observe_controllers()
        .snapshot()
        .into_iter()
        .filter_map(|controller| controller.downcast::<gtk::EventControllerKey>().ok())
        .collect()
}

fn drain() {
    while gtk::glib::MainContext::default().iteration(false) {}
}
