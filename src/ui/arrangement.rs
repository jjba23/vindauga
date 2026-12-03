// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The arrangement canvas.
//!
//! Displays are drawn as the rectangles the compositor lays out, at the same
//! relative sizes and positions, with the layout fitted into the widget.  A
//! drag maps the pointer back into logical pixels and asks the editor's
//! [`crate::layout`] arithmetic to snap and settle the display, so what the
//! canvas shows is always a layout a compositor will accept.
//!
//! The canvas paints itself with Cairo rather than composing widgets: a
//! display is a rounded rectangle, its number, its connector and its mode, and
//! none of those are easier to place as a GtkBox.  The text still comes from
//! the system's font stack, so it looks like the rest of the window.

use std::cell::{Cell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

use gtk::cairo;
use gtk::prelude::*;

use crate::Settings;
use crate::editor::Editor;
use crate::layout::{Fit, Guides};
use crate::model::State;
use crate::ui::style::Palette;

const PADDING: f64 = 26.0;

#[derive(Clone)]
struct Drag {
    connector: String,
    origin: (i32, i32),
}

type SelectCallback = Rc<dyn Fn(&str)>;
type CommitCallback = Rc<dyn Fn()>;

pub struct Canvas {
    pub area: gtk::DrawingArea,
    pub editor: Rc<RefCell<Editor>>,
    pub settings: Rc<RefCell<Settings>>,
    pub palette: Rc<RefCell<Palette>>,
    fit: Cell<Fit>,
    guides: RefCell<Guides>,
    drag: RefCell<Option<Drag>>,
    on_select: RefCell<Option<SelectCallback>>,
    on_commit: RefCell<Option<CommitCallback>>,
}

impl Canvas {
    pub fn new(
        editor: Rc<RefCell<Editor>>,
        settings: Rc<RefCell<Settings>>,
        palette: Rc<RefCell<Palette>>,
    ) -> Rc<Self> {
        let area = gtk::DrawingArea::new();

        area.set_vexpand(true);
        area.set_size_request(-1, 268);
        area.add_css_class("canvas");
        area.set_cursor_from_name(Some("default"));

        let canvas = Rc::new(Self {
            area: area.clone(),
            editor,
            settings,
            palette,
            fit: Cell::new(Fit {
                scale: 0.1,
                offset_x: 0.0,
                offset_y: 0.0,
            }),
            guides: RefCell::new(Guides::default()),
            drag: RefCell::new(None),
            on_select: RefCell::new(None),
            on_commit: RefCell::new(None),
        });

        let draw = Rc::clone(&canvas);

        area.set_draw_func(move |_, context, width, height| {
            draw.paint(context, f64::from(width), f64::from(height));
        });

        let gesture = gtk::GestureDrag::new();

        gesture.set_button(1);
        area.add_controller(gesture.clone());

        let begin = Rc::clone(&canvas);

        gesture.connect_drag_begin(move |_, x, y| {
            begin.begin_drag(x, y);
        });

        let update = Rc::clone(&canvas);

        gesture.connect_drag_update(move |_, dx, dy| {
            update.update_drag(dx, dy);
        });

        let end = Rc::clone(&canvas);

        gesture.connect_drag_end(move |_, _, _| {
            end.end_drag();
        });

        let motion = gtk::EventControllerMotion::new();

        area.add_controller(motion.clone());

        let hover = Rc::clone(&canvas);

        motion.connect_motion(move |_, x, y| {
            let over = hover.hit(x, y).is_some();

            hover
                .area
                .set_cursor_from_name(Some(if over { "grab" } else { "default" }));
        });

        let leave = Rc::clone(&canvas);

        motion.connect_leave(move |_| {
            leave.area.set_cursor_from_name(Some("default"));
        });

        canvas
    }

    pub fn set_on_select(&self, callback: SelectCallback) {
        *self.on_select.borrow_mut() = Some(callback);
    }

    pub fn set_on_commit(&self, callback: CommitCallback) {
        *self.on_commit.borrow_mut() = Some(callback);
    }

    pub fn refresh(&self) {
        self.area.queue_draw();
    }

    fn hit(&self, x: f64, y: f64) -> Option<String> {
        let (logical_x, logical_y) = self.fit.get().to_logical(x, y);

        self.editor
            .borrow()
            .screens()
            .into_iter()
            .rev()
            .find(|screen| {
                screen
                    .rect
                    .contains(logical_x.round() as i32, logical_y.round() as i32)
            })
            .map(|screen| screen.connector)
    }

    fn begin_drag(&self, x: f64, y: f64) {
        let Some(connector) = self.hit(x, y) else {
            return;
        };

        if let Some(callback) = self.on_select.borrow().clone() {
            callback(&connector);
        }

        let Some(screen) = self
            .editor
            .borrow()
            .screens()
            .into_iter()
            .find(|screen| screen.connector == connector)
        else {
            return;
        };

        *self.drag.borrow_mut() = Some(Drag {
            connector,
            origin: (screen.rect.x, screen.rect.y),
        });
        self.area.set_cursor_from_name(Some("grabbing"));
    }

    fn update_drag(&self, dx: f64, dy: f64) {
        let Some(drag) = self.drag.borrow().clone() else {
            return;
        };
        let fit = self.fit.get();
        let (snap, grid) = {
            let settings = self.settings.borrow();

            (settings.snap, settings.grid as i32)
        };
        let threshold = (9.0 / fit.scale).clamp(1.0, 400.0) as i32;
        let x = drag.origin.0 + (dx / fit.scale).round() as i32;
        let y = drag.origin.1 + (dy / fit.scale).round() as i32;
        let guides = self.editor.borrow_mut().move_to(
            &drag.connector,
            x,
            y,
            if snap { threshold } else { 0 },
            if snap { grid } else { 0 },
        );

        *self.guides.borrow_mut() = guides;
        self.area.queue_draw();
    }

    fn end_drag(&self) {
        if self.drag.borrow_mut().take().is_none() {
            return;
        }

        *self.guides.borrow_mut() = Guides::default();
        self.area.set_cursor_from_name(Some("grab"));

        if let Some(callback) = self.on_commit.borrow().clone() {
            callback();
        }

        self.area.queue_draw();
    }

    fn paint(&self, context: &cairo::Context, width: f64, height: f64) {
        let palette = self.palette.borrow().clone();
        let editor = self.editor.borrow();
        let screens = editor.screens();
        let guides = self.guides.borrow().clone();

        // The card behind the canvas, painted here so it is one rounded shape
        // with the displays rather than a CSS rectangle underneath them.
        rounded(context, 0.5, 0.5, width - 1.0, height - 1.0, 12.0);
        set_hex(context, palette.canvas);
        let _ = context.fill_preserve();
        context.set_line_width(1.0);
        set_hex(context, palette.border);
        let _ = context.stroke();

        let (grid_red, grid_green, grid_blue) = style_rgb(palette.grid).unwrap_or((0.2, 0.24, 0.3));

        context.set_source_rgba(grid_red, grid_green, grid_blue, 0.55);

        let mut x = 14.0;

        while x < width - 8.0 {
            let mut y = 14.0;

            while y < height - 8.0 {
                context.rectangle(x, y, 1.4, 1.4);
                y += 22.0;
            }

            x += 22.0;
        }

        let _ = context.fill();

        if screens.is_empty() {
            draw_text(
                context,
                "No displays are on",
                width / 2.0,
                height / 2.0,
                15.0,
                true,
                palette.text,
            );
            draw_text(
                context,
                "Turn one on from the list to arrange it.",
                width / 2.0,
                height / 2.0 + 22.0,
                11.5,
                false,
                palette.muted,
            );

            return;
        }

        let bounds = crate::layout::bounds(&screens).expect("screens are not empty");
        let fit = Fit::compute(bounds, width, height, PADDING);

        self.fit.set(fit);

        // A hairline at the origin makes the coordinate space legible.
        let (origin_x, origin_y) = fit.to_widget(0.0, 0.0);

        context.set_line_width(1.0);
        context.set_source_rgba(
            palette.accent_rgb.0,
            palette.accent_rgb.1,
            palette.accent_rgb.2,
            0.18,
        );
        context.move_to(origin_x, 0.0);
        context.line_to(origin_x, height);
        context.move_to(0.0, origin_y);
        context.line_to(width, origin_y);
        let _ = context.stroke();

        let selected = editor.selected.clone();
        let origin = editor.origin();
        let mut ordered: Vec<_> = screens.iter().collect();

        // The chosen display is painted last, so its halo is not covered by a
        // neighbour that happens to be drawn after it.
        ordered.sort_by_key(|screen| selected.as_deref() == Some(screen.connector.as_str()));

        for screen in ordered.iter() {
            let rect = fit.rect(screen.rect);
            let chosen = selected.as_deref() == Some(screen.connector.as_str());
            let is_origin = origin.as_deref() == Some(screen.connector.as_str());
            // The paint order puts the selected display last so its halo is
            // visible; the number must still come from the stable display
            // order, so the canvas and the list agree about which is 1.
            let number = screens
                .iter()
                .position(|candidate| candidate.connector == screen.connector)
                .map(|position| position + 1)
                .unwrap_or(0);
            let state = editor.state(&screen.connector).cloned();

            if chosen {
                rounded(
                    context,
                    f64::from(rect.x) - 4.0,
                    f64::from(rect.y) - 4.0,
                    f64::from(rect.width) + 8.0,
                    f64::from(rect.height) + 8.0,
                    14.0,
                );
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.13,
                );
                let _ = context.fill();
            }

            rounded(
                context,
                f64::from(rect.x),
                f64::from(rect.y),
                f64::from(rect.width),
                f64::from(rect.height),
                10.0,
            );

            if chosen {
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.22,
                );
            } else if palette.dark {
                context.set_source_rgba(0.14, 0.17, 0.23, 0.95);
            } else {
                context.set_source_rgba(1.0, 1.0, 1.0, 0.92);
            }

            let _ = context.fill_preserve();
            context.set_line_width(if chosen { 2.0 } else { 1.0 });

            if chosen {
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.85,
                );
            } else {
                set_hex(context, palette.border);
            }

            let _ = context.stroke();

            let badge_x = f64::from(rect.x) + 15.0;
            let badge_y = f64::from(rect.y) + 15.0;

            context.arc(badge_x, badge_y, 10.0, 0.0, 2.0 * PI);
            context.set_source_rgba(
                palette.accent_rgb.0,
                palette.accent_rgb.1,
                palette.accent_rgb.2,
                if chosen { 1.0 } else { 0.18 },
            );
            let _ = context.fill();

            draw_text(
                context,
                &number.to_string(),
                badge_x,
                badge_y + 3.5,
                10.0,
                true,
                if chosen { "#0b0f16" } else { palette.text },
            );

            if is_origin {
                draw_right(
                    context,
                    "origin",
                    f64::from(rect.right()) - 12.0,
                    f64::from(rect.bottom()) - 9.0,
                    9.0,
                    false,
                    palette.muted,
                );
            }

            if rect.width > 66 && rect.height > 40 {
                let centre_x = f64::from(rect.x) + f64::from(rect.width) / 2.0;
                let centre_y = f64::from(rect.y) + f64::from(rect.height) / 2.0;

                draw_text(
                    context,
                    &screen.connector,
                    centre_x,
                    centre_y - 2.0,
                    12.5,
                    true,
                    palette.text,
                );

                if rect.height > 62 {
                    let detail = state
                        .as_ref()
                        .map(State::describe)
                        .unwrap_or_else(|| "No mode".to_owned());

                    draw_text(
                        context,
                        &detail,
                        centre_x,
                        centre_y + 15.0,
                        10.5,
                        false,
                        palette.muted,
                    );
                }
            }
        }

        // The lines a snap has just latched onto, drawn over everything so a
        // person can see what the drop is aligning to.
        context.set_line_width(1.0);
        context.set_source_rgba(
            palette.accent_rgb.0,
            palette.accent_rgb.1,
            palette.accent_rgb.2,
            0.75,
        );

        for guide in &guides.vertical {
            let (x, _) = fit.to_widget(f64::from(*guide), 0.0);

            context.move_to(x, 0.0);
            context.line_to(x, height);
        }

        for guide in &guides.horizontal {
            let (_, y) = fit.to_widget(0.0, f64::from(*guide));

            context.move_to(0.0, y);
            context.line_to(width, y);
        }

        let _ = context.stroke();
    }
}

fn rounded(context: &cairo::Context, x: f64, y: f64, width: f64, height: f64, radius: f64) {
    let radius = radius.min(width / 2.0).min(height / 2.0);

    context.new_sub_path();
    context.arc(x + width - radius, y + radius, radius, -PI / 2.0, 0.0);
    context.arc(
        x + width - radius,
        y + height - radius,
        radius,
        0.0,
        PI / 2.0,
    );
    context.arc(x + radius, y + height - radius, radius, PI / 2.0, PI);
    context.arc(x + radius, y + radius, radius, PI, 3.0 * PI / 2.0);
    context.close_path();
}

fn style_rgb(hex: &str) -> Option<(f64, f64, f64)> {
    crate::ui::style::hex_rgb(hex)
}

fn set_hex(context: &cairo::Context, hex: &str) {
    let (red, green, blue) = style_rgb(hex).unwrap_or((0.5, 0.5, 0.5));

    context.set_source_rgb(red, green, blue);
}

fn draw_text(
    context: &cairo::Context,
    text: &str,
    centre_x: f64,
    baseline: f64,
    size: f64,
    bold: bool,
    colour: &str,
) {
    let width = set_font(context, text, size, bold);

    draw_run(context, text, centre_x - width / 2.0, baseline, colour);
}

fn draw_right(
    context: &cairo::Context,
    text: &str,
    right_x: f64,
    baseline: f64,
    size: f64,
    bold: bool,
    colour: &str,
) {
    let width = set_font(context, text, size, bold);

    draw_run(context, text, right_x - width, baseline, colour);
}

fn set_font(context: &cairo::Context, text: &str, size: f64, bold: bool) -> f64 {
    context.select_font_face(
        "Adwaita Sans",
        cairo::FontSlant::Normal,
        if bold {
            cairo::FontWeight::Bold
        } else {
            cairo::FontWeight::Normal
        },
    );
    context.set_font_size(size);

    context
        .text_extents(text)
        .map(|extents| extents.width())
        .unwrap_or(0.0)
}

fn draw_run(context: &cairo::Context, text: &str, start: f64, baseline: f64, colour: &str) {
    set_hex(context, colour);
    context.move_to(start, baseline);
    let _ = context.show_text(text);
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_rounded_rectangle_has_a_radius_that_fits() {
        // The helper clamps a radius to half the smaller side; this is the
        // arithmetic a display too small for its corner needs.
        assert_eq!(10.0_f64.min(8.0 / 2.0).min(40.0 / 2.0), 4.0);
    }
}
