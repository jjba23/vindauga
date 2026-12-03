// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The small pieces every page is made of: a card, a settings row, a chip, a
//! label with a class.  Keeping them here is what makes the arrangement, the
//! display sheet and the options page look like one program.

use gtk::prelude::*;

/// A label that starts at its left edge and does not fight its container.
pub fn label(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));

    label.set_xalign(0.0);
    label.set_halign(gtk::Align::Start);

    if !class.is_empty() {
        label.add_css_class(class);
    }

    label
}

/// A label that wraps, for an explanation under a control.
pub fn wrapped(text: &str, class: &str) -> gtk::Label {
    let label = label(text, class);

    label.set_wrap(true);
    label.set_wrap_mode(gtk::pango::WrapMode::WordChar);

    label
}

/// A small pill, optionally in the accent.
pub fn chip(text: &str, accent: bool) -> gtk::Label {
    let chip = label(text, "chip");

    if accent {
        chip.add_css_class("accent");
    }

    chip.set_valign(gtk::Align::Center);

    chip
}

/// A card: the surface, and the box its contents go in.
pub fn card() -> (gtk::Box, gtk::Box) {
    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 2);

    root.add_css_class("card");
    body.set_hexpand(true);

    root.append(&body);

    (root, body)
}

/// A card with a heading and an optional explanation.
pub fn titled_card(title: &str, subtitle: Option<&str>) -> (gtk::Box, gtk::Box) {
    let (root, body) = card();
    let heading = gtk::Box::new(gtk::Orientation::Vertical, 1);

    heading.append(&label(title, "card-title"));

    if let Some(subtitle) = subtitle {
        heading.append(&wrapped(subtitle, "card-subtitle"));
    }

    heading.set_margin_bottom(8);
    body.append(&heading);

    (root, body)
}

/// A settings row: what it is on the left, the control on the right.
pub fn row(title: &str, subtitle: Option<&str>, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 14);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 1);

    row.add_css_class("row");
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    text.append(&label(title, "row-title"));

    if let Some(subtitle) = subtitle {
        text.append(&wrapped(subtitle, "row-subtitle"));
    }

    row.append(&text);
    control.set_valign(gtk::Align::Center);
    row.append(control);

    row
}

/// A horizontal group of toggle buttons that behave as one choice.
pub fn segmented() -> gtk::Box {
    let group = gtk::Box::new(gtk::Orientation::Horizontal, 4);

    group.set_valign(gtk::Align::Center);

    group
}

/// Empty a box without leaving the old children parented to it.
pub fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

/// A horizontal separator with breathing room.
pub fn separator() -> gtk::Separator {
    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);

    separator.set_margin_top(6);
    separator.set_margin_bottom(6);

    separator
}

/// A row of information: a quiet label and a monospace value.
pub fn info(title: &str, value: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let name = label(title, "row-subtitle");
    let value = label(value, "value");

    row.add_css_class("row");
    name.set_hexpand(true);
    value.set_halign(gtk::Align::End);
    value.set_selectable(true);
    row.append(&name);
    row.append(&value);

    row
}

/// An empty state: a title and a sentence.
pub fn empty(title: &str, subtitle: &str) -> gtk::Box {
    let box_ = gtk::Box::new(gtk::Orientation::Vertical, 4);

    box_.set_valign(gtk::Align::Center);
    box_.set_halign(gtk::Align::Center);
    box_.set_margin_top(24);
    box_.set_margin_bottom(24);
    box_.append(&label(title, "empty-title"));
    box_.append(&wrapped(subtitle, "empty-subtitle"));

    box_
}
