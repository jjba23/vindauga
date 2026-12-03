// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! "Which screen is which?"
//!
//! The arrangement canvas can say `DP-1` as often as it likes and a person
//! still has to look behind the monitor to read the label.  Identify paints one
//! big number on every screen instead, for a few seconds, so a layout can be
//! built by looking at the desks in front of you.
//!
//! On a compositor with `wlr-layer-shell` the overlays are layer surfaces on
//! the overlay layer, one per monitor, taking no keyboard and no space from the
//! tiling layout.  Without it they are ordinary fullscreen windows, which is
//! what every other Wayland compositor can do.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{glib, pango};
use gtk4_layer_shell::LayerShell;

use crate::Output;
use crate::Theme;
use crate::ui::style::Palette;

/// Show the number of every enabled output for `seconds`.
pub fn show(application: &gtk::Application, outputs: &[Output], seconds: u32, _palette: &Palette) {
    let _ = show_windows(application, outputs, seconds, layer_shell_supported());
}

/// Build the overlays and answer the windows that were created.
fn show_windows(
    application: &gtk::Application,
    outputs: &[Output],
    seconds: u32,
    layer_shell: bool,
) -> Vec<gtk::Window> {
    let Some(display) = gtk::gdk::Display::default() else {
        return Vec::new();
    };
    let monitors = display.monitors();
    let mut windows: Vec<gtk::Window> = Vec::new();
    let mut number = 0;
    for (index, output) in outputs.iter().enumerate() {
        if !output.enabled {
            continue;
        }

        number += 1;

        let Some(monitor) = monitor_for(&monitors, &output.connector, index) else {
            continue;
        };
        let window = gtk::Window::new();
        let content = content(number, output);
        let geometry = monitor.geometry();

        window.set_decorated(false);
        window.set_default_size(geometry.width(), geometry.height());
        window.set_application(Some(application));
        window.add_css_class("vindauga");
        window.add_css_class("identify");
        window.set_child(Some(&content));

        if layer_shell {
            window.init_layer_shell();
            window.set_layer(gtk4_layer_shell::Layer::Overlay);
            window.set_anchor(gtk4_layer_shell::Edge::Top, true);
            window.set_anchor(gtk4_layer_shell::Edge::Bottom, true);
            window.set_anchor(gtk4_layer_shell::Edge::Left, true);
            window.set_anchor(gtk4_layer_shell::Edge::Right, true);
            window.set_monitor(Some(&monitor));
            window.set_exclusive_zone(-1);
            window.set_keyboard_mode(gtk4_layer_shell::KeyboardMode::None);
        } else {
            // A normal XWayland/X11 window needs to be resizable to be made
            // fullscreen; layer-shell is the only path that uses an overlay
            // surface, so this is the fallback for everything else.
            window.set_resizable(true);
            window.fullscreen_on_monitor(&monitor);
        }

        window.present();
        windows.push(window);
    }

    if windows.is_empty() {
        return windows;
    }

    let windows = Rc::new(windows);

    if !layer_shell {
        // A layer surface uses KeyboardMode::None so it never takes focus from
        // the desk; the fullscreen fallback windows can receive keys, so keep
        // Escape as their early dismissal.
        for window in windows.iter() {
            let key = gtk::EventControllerKey::new();
            let group = Rc::clone(&windows);

            key.connect_key_pressed(move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    for window in group.iter() {
                        window.close();
                    }

                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            window.add_controller(key);
        }
    }

    let group = Rc::clone(&windows);

    glib::timeout_add_seconds_local(seconds.max(1), move || {
        for window in group.iter() {
            window.close();
        }

        glib::ControlFlow::Break
    });

    windows.as_ref().clone()
}

/// `gtk4_layer_shell::is_supported()` is true on an X11 GDK display too;
/// initializing layer-shell there logs an assertion and skips the fallback.
/// Only a Wayland display can actually host these surfaces.
fn layer_shell_supported() -> bool {
    gtk::gdk::Display::default()
        .map(|display| display.type_().name() == "GdkWaylandDisplay")
        .unwrap_or(false)
        && gtk4_layer_shell::is_supported()
}

fn monitor_for(
    monitors: &gtk::gio::ListModel,
    connector: &str,
    index: usize,
) -> Option<gtk::gdk::Monitor> {
    let mut found = None;

    for position in 0..monitors.n_items() {
        let Some(monitor) = monitors.item(position) else {
            continue;
        };
        let Ok(monitor) = monitor.downcast::<gtk::gdk::Monitor>() else {
            continue;
        };

        if monitor.connector().as_deref() == Some(connector) {
            return Some(monitor);
        }
    }

    monitors
        .item(index as u32)
        .and_then(|monitor| monitor.downcast::<gtk::gdk::Monitor>().ok())
        .inspect(|monitor| found = Some(monitor.clone()));

    found
}

fn content(number: usize, output: &Output) -> gtk::Box {
    // The root has to fill the layer surface: it is what paints the accent
    // background.  The labels sit in a child that is centered inside it; with
    // the old single box, an explicit Center alignment made the background
    // only as tall as the text, leaving black bands above and below on niri.
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

    root.add_css_class("identify-root");
    root.set_hexpand(true);
    root.set_vexpand(true);
    root.set_halign(gtk::Align::Fill);
    root.set_valign(gtk::Align::Fill);

    let top = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let bottom = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 2);

    top.set_vexpand(true);
    bottom.set_vexpand(true);
    content.set_halign(gtk::Align::Fill);
    content.set_valign(gtk::Align::Center);

    let number = {
        let label = gtk::Label::new(Some(&number.to_string()));

        label.add_css_class("identify-number");
        label.set_halign(gtk::Align::Center);
        label.set_justify(gtk::Justification::Center);
        label
    };
    let name = {
        let label = gtk::Label::new(Some(&output.connector));

        label.add_css_class("identify-name");
        label.set_halign(gtk::Align::Center);
        label
    };
    let mode = {
        let text = output
            .effective_mode()
            .map(|mode| mode.describe())
            .unwrap_or_else(|| "No mode".to_owned());
        let label = gtk::Label::new(Some(&text));

        label.add_css_class("identify-mode");
        label.set_halign(gtk::Align::Center);
        label
    };
    let brand = {
        let label = gtk::Label::new(Some("VINDAUGA · IDENTIFY"));

        label.add_css_class("identify-brand");
        label.set_halign(gtk::Align::Center);
        label.set_margin_top(18);
        label.set_ellipsize(pango::EllipsizeMode::End);
        label
    };

    content.append(&number);
    content.append(&name);
    content.append(&mode);
    content.append(&brand);
    root.append(&top);
    root.append(&content);
    root.append(&bottom);

    root
}

/// A small GTK application that only shows the overlays, for `vindauga
/// identify` run from a keybinding.
pub fn run(outputs: Vec<Output>, seconds: u32, theme: Theme, accent: String) -> glib::ExitCode {
    let application = gtk::Application::builder()
        .application_id("org.jointhefreeworld.vindauga.identify")
        .build();
    let state = Rc::new(RefCell::new(Some((outputs, seconds, theme, accent))));

    application.connect_activate(move |application| {
        let Some((outputs, seconds, theme, accent)) = state.borrow_mut().take() else {
            return;
        };
        // GTK is awake by now, so an Auto theme can ask it about the desktop.
        let palette = crate::ui::style::palette(theme, &accent);
        // The window's stylesheet is installed when the studio starts; a
        // standalone `vindauga identify` needs its own copy before the
        // overlays are built, or the number would be plain GTK text.
        let provider = gtk::CssProvider::new();

        crate::ui::style::install(&provider, &palette);
        show(application, &outputs, seconds, &palette);

        // The overlays close themselves; the application has to outlive them
        // long enough to draw, then stop even if a compositor ignored a close.
        let application = application.clone();

        glib::timeout_add_seconds_local(seconds + 1, move || {
            application.quit();
            glib::ControlFlow::Break
        });
    });

    let program = std::env::args()
        .next()
        .unwrap_or_else(|| "vindauga".to_owned());

    application.run_with_args(&[program.as_str()])
}

/// GTK integration-test access to the overlay builder.  The feature is off in
/// normal builds; it exists so the real layer-shell configuration and the
/// fallback key controller can be inspected, not reimplemented in a mock.
#[cfg(feature = "ui-tests")]
pub mod test_support {
    use super::*;

    pub fn show(
        application: &gtk::Application,
        outputs: &[Output],
        seconds: u32,
        fallback: bool,
    ) -> Vec<gtk::Window> {
        show_windows(
            application,
            outputs,
            seconds,
            !fallback && layer_shell_supported(),
        )
    }
}
