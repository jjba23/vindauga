// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The real window, exposed to the headless GTK integration test.
//!
//! Every method here drives the same widgets and controller methods a person
//! would use.  The module is compiled only with the `ui-tests` feature.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::glib;
use gtk::prelude::*;

use crate::Settings;
use crate::backend::Backend;
use crate::state::UiState;

use super::App;

static NEXT_APPLICATION: AtomicU64 = AtomicU64::new(1);

/// One live studio window wired to a test backend.
pub struct Session {
    app: Rc<App>,
    _application: gtk::Application,
}

impl Session {
    pub fn new(settings: Settings, backend: Box<dyn Backend>, ui: UiState) -> Self {
        let number = NEXT_APPLICATION.fetch_add(1, Ordering::Relaxed);
        let application = gtk::Application::builder()
            .application_id(format!("org.jointhefreeworld.vindauga.test.app{number}"))
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();

        application
            .register(None::<&gtk::gio::Cancellable>)
            .expect("register the GTK test application");

        let app = App::new(
            &application,
            settings,
            backend,
            ui,
            PathBuf::from("test-settings.scm"),
            None,
        );

        Self {
            app,
            _application: application,
        }
    }

    /// Make the editor dirty through the same scale setter a control uses.
    pub fn edit_scale(&self, connector: &str, scale: f64) {
        self.app.editor.borrow_mut().set_scale(connector, scale);
        self.app.touched();
    }

    /// Click the actual Apply button in the header.
    pub fn click_apply(&self) {
        self.app.apply_button.emit_clicked();
    }

    /// Click the actual Keep button in the confirmation banner.
    pub fn click_keep(&self) {
        self.app.banner.keep.emit_clicked();
    }

    /// Click the actual Revert button in the confirmation banner.
    pub fn click_revert(&self) {
        self.app.banner.revert.emit_clicked();
    }

    pub fn apply_is_sensitive(&self) -> bool {
        self.app.apply_button.is_sensitive()
    }

    pub fn banner_text(&self) -> String {
        self.app.banner.label.text().to_string()
    }

    pub fn banner_has_keep(&self) -> bool {
        self.app.banner.keep.is_visible()
    }

    pub fn banner_has_revert(&self) -> bool {
        self.app.banner.revert.is_visible()
    }

    pub fn window(&self) -> &gtk::ApplicationWindow {
        &self.app.window
    }

    /// Ask the window to close, as the titlebar button and Ctrl+Q do.
    pub fn close(&self) {
        self.app.window.close();
    }

    /// Run pending GTK events without blocking on the countdown timer.
    pub fn process_events(&self) {
        while glib::MainContext::default().iteration(false) {}
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.app.cancel_auto_apply();
        self.app.banner.stop_timer();
        self.app.stop_preview_timer();
        self.app.stop_preview_poll();
        self.app.window.close();
        while glib::MainContext::default().iteration(false) {}
    }
}
