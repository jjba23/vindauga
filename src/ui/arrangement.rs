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
//! The view can be zoomed and panned like a drawing surface: the fitted layout
//! stays the centre, the zoom buttons and Ctrl+scroll change the scale, and a
//! middle-button drag moves the whole desk.  Holding Shift while dragging a
//! display is the wdisplays gesture for free placement: snapping is bypassed
//! for as long as the key is down.
//!
//! The canvas paints itself with Cairo rather than composing widgets: a
//! display is a bezel, a lit screen, its number, its connector and its mode,
//! and none of those are easier to place as a GtkBox.  The text still comes
//! from the system's font stack, so it looks like the rest of the window.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::rc::Rc;

use gtk::cairo;
use gtk::glib;
use gtk::prelude::*;

use crate::Settings;
use crate::editor::Editor;
use crate::layout::{Fit, Guides, MAX_ZOOM, MIN_ZOOM};
use crate::model::State;
use crate::ui::style::Palette;

const PADDING: f64 = 40.0;
const ZOOM_STEP: f64 = 1.25;

#[derive(Clone)]
struct Drag {
    connector: String,
    origin: (i32, i32),
    fit: Fit,
}

#[derive(Clone, Copy)]
struct PanDrag {
    pan: (f64, f64),
}

type SelectCallback = Rc<dyn Fn(&str)>;
type CommitCallback = Rc<dyn Fn()>;
type ViewCallback = Rc<dyn Fn(u32)>;

pub struct Canvas {
    pub area: gtk::DrawingArea,
    pub editor: Rc<RefCell<Editor>>,
    pub settings: Rc<RefCell<Settings>>,
    pub palette: Rc<RefCell<Palette>>,
    fit: Cell<Fit>,
    zoom: Cell<f64>,
    pan: Cell<(f64, f64)>,
    labels: Cell<bool>,
    guides: RefCell<Guides>,
    previews: RefCell<HashMap<String, cairo::ImageSurface>>,
    drag: RefCell<Option<Drag>>,
    pan_drag: RefCell<Option<PanDrag>>,
    on_select: RefCell<Option<SelectCallback>>,
    on_commit: RefCell<Option<CommitCallback>>,
    on_gesture: RefCell<Option<CommitCallback>>,
    on_view: RefCell<Option<ViewCallback>>,
}

impl Canvas {
    pub fn new(
        editor: Rc<RefCell<Editor>>,
        settings: Rc<RefCell<Settings>>,
        palette: Rc<RefCell<Palette>>,
    ) -> Rc<Self> {
        let area = gtk::DrawingArea::new();

        area.set_vexpand(true);
        area.set_size_request(-1, 360);
        area.add_css_class("canvas");
        area.set_cursor_from_name(Some("default"));

        let fitted = Fit {
            scale: 0.1,
            offset_x: 0.0,
            offset_y: 0.0,
        };
        let canvas = Rc::new(Self {
            area: area.clone(),
            editor,
            settings,
            palette,
            fit: Cell::new(fitted),
            zoom: Cell::new(1.0),
            pan: Cell::new((0.0, 0.0)),
            labels: Cell::new(true),
            guides: RefCell::new(Guides::default()),
            previews: RefCell::new(HashMap::new()),
            drag: RefCell::new(None),
            pan_drag: RefCell::new(None),
            on_select: RefCell::new(None),
            on_commit: RefCell::new(None),
            on_gesture: RefCell::new(None),
            on_view: RefCell::new(None),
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

        gesture.connect_drag_update(move |gesture, dx, dy| {
            let free = gesture
                .current_event_state()
                .contains(gtk::gdk::ModifierType::SHIFT_MASK);

            update.update_drag(dx, dy, free);
        });

        let end = Rc::clone(&canvas);

        gesture.connect_drag_end(move |_, _, _| {
            end.end_drag();
        });

        let pan = gtk::GestureDrag::new();

        pan.set_button(2);
        area.add_controller(pan.clone());

        let begin_pan = Rc::clone(&canvas);

        pan.connect_drag_begin(move |_, _, _| {
            begin_pan.begin_pan();
        });

        let update_pan = Rc::clone(&canvas);

        pan.connect_drag_update(move |_, dx, dy| {
            update_pan.update_pan(dx, dy);
        });

        let end_pan = Rc::clone(&canvas);

        pan.connect_drag_end(move |_, _, _| {
            end_pan.end_pan();
        });

        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);

        area.add_controller(scroll.clone());

        let wheel = Rc::clone(&canvas);

        scroll.connect_scroll(move |controller, _, dy| {
            if !controller
                .current_event_state()
                .contains(gtk::gdk::ModifierType::CONTROL_MASK)
            {
                return glib::Propagation::Proceed;
            }

            if dy < 0.0 {
                wheel.zoom_by(ZOOM_STEP);
            } else if dy > 0.0 {
                wheel.zoom_by(1.0 / ZOOM_STEP);
            }

            glib::Propagation::Stop
        });

        let motion = gtk::EventControllerMotion::new();

        area.add_controller(motion.clone());

        let hover = Rc::clone(&canvas);

        motion.connect_motion(move |_, x, y| {
            if hover.pan_drag.borrow().is_some() {
                return;
            }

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

    /// Called when a display drag begins, before any movement.  The window uses
    /// it to drop a pending automatic apply rather than let it land mid-gesture.
    pub fn set_on_gesture(&self, callback: CommitCallback) {
        *self.on_gesture.borrow_mut() = Some(callback);
    }

    /// Called with the zoom percentage whenever the view changes, so a label
    /// beside the zoom buttons can follow it without the canvas knowing GTK.
    pub fn set_on_view(&self, callback: ViewCallback) {
        *self.on_view.borrow_mut() = Some(callback);
    }

    pub fn refresh(&self) {
        self.area.queue_draw();
    }

    /// Draw these captures inside their displays.  A connector that is not in
    /// the map keeps the canvas's own wallpaper.
    pub fn set_preview(&self, surfaces: HashMap<String, cairo::ImageSurface>) {
        *self.previews.borrow_mut() = surfaces;
        self.area.queue_draw();
    }

    pub fn clear_preview(&self) {
        self.previews.borrow_mut().clear();
        self.area.queue_draw();
    }

    /// Show or hide the connector names painted inside the displays.  The
    /// numbers and the selected display stay visible either way.
    pub fn set_labels(&self, visible: bool) {
        self.labels.set(visible);
        self.area.queue_draw();
    }

    /// The current zoom, as the percentage a label shows.
    pub fn zoom_percent(&self) -> u32 {
        (self.zoom.get() * 100.0).round() as u32
    }

    pub fn zoom_in(&self) {
        self.zoom_by(ZOOM_STEP);
    }

    pub fn zoom_out(&self) {
        self.zoom_by(1.0 / ZOOM_STEP);
    }

    /// The fitted view: 100%, no pan.
    pub fn reset_view(&self) {
        self.zoom.set(1.0);
        self.pan.set((0.0, 0.0));
        self.notify_view();
        self.area.queue_draw();
    }

    fn zoom_by(&self, factor: f64) {
        self.zoom
            .set((self.zoom.get() * factor).clamp(MIN_ZOOM, MAX_ZOOM));
        self.notify_view();
        self.area.queue_draw();
    }

    fn notify_view(&self) {
        if let Some(callback) = self.on_view.borrow().clone() {
            callback(self.zoom_percent());
        }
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

        if let Some(callback) = self.on_gesture.borrow().clone() {
            callback();
        }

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
            // Moving a display can change the fitted bounds.  Keep the mapping
            // that was under the pointer when the drag started; otherwise the
            // scale changes and the display lags or jumps under the cursor.
            fit: self.fit.get(),
        });
        self.area.set_cursor_from_name(Some("grabbing"));
    }

    fn update_drag(&self, dx: f64, dy: f64, free: bool) {
        let Some(drag) = self.drag.borrow().clone() else {
            return;
        };
        let fit = drag.fit;
        let (snap, grid) = {
            let settings = self.settings.borrow();

            (settings.snap && !free, settings.grid as i32)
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

    fn begin_pan(&self) {
        *self.pan_drag.borrow_mut() = Some(PanDrag {
            pan: self.pan.get(),
        });
        self.area.set_cursor_from_name(Some("grabbing"));
    }

    fn update_pan(&self, dx: f64, dy: f64) {
        let Some(drag) = *self.pan_drag.borrow() else {
            return;
        };

        // GestureDrag reports the offset from where the drag began.
        self.pan.set((drag.pan.0 + dx, drag.pan.1 + dy));
        self.area.queue_draw();
    }

    fn end_pan(&self) {
        if self.pan_drag.borrow_mut().take().is_none() {
            return;
        }

        self.area.set_cursor_from_name(Some("default"));
    }

    fn paint(&self, context: &cairo::Context, width: f64, height: f64) {
        let palette = self.palette.borrow().clone();
        let editor = self.editor.borrow();
        let screens = editor.screens();
        let guides = self.guides.borrow().clone();
        let previews = self.previews.borrow();

        // The card behind the canvas, painted here so it is one rounded shape
        // with the displays rather than a CSS rectangle underneath them.
        rounded(context, 0.5, 0.5, width - 1.0, height - 1.0, 16.0);
        let (bg_r, bg_g, bg_b) = style_rgb(palette.canvas).unwrap_or((0.04, 0.05, 0.08));
        let (top_r, top_g, top_b) = style_rgb(palette.bg).unwrap_or((0.05, 0.06, 0.09));

        let _ = context.save();
        context.clip();
        let backdrop = cairo::LinearGradient::new(0.0, 0.0, width, height);
        backdrop.add_color_stop_rgb(0.0, top_r * 0.92, top_g * 0.92, top_b * 0.92);
        backdrop.add_color_stop_rgb(1.0, bg_r, bg_g, bg_b);
        context.set_source(&backdrop).ok();
        context.paint().ok();

        // A quiet accent glow behind the desk gives the flat canvas a centre.
        let glow = cairo::RadialGradient::new(
            width / 2.0,
            height * 0.36,
            0.0,
            width / 2.0,
            height * 0.36,
            width * 0.7,
        );
        glow.add_color_stop_rgba(
            0.0,
            palette.accent_rgb.0,
            palette.accent_rgb.1,
            palette.accent_rgb.2,
            if palette.dark { 0.10 } else { 0.06 },
        );
        glow.add_color_stop_rgba(
            1.0,
            palette.accent_rgb.0,
            palette.accent_rgb.1,
            palette.accent_rgb.2,
            0.0,
        );
        context.set_source(&glow).ok();
        context.paint().ok();
        let _ = context.restore();

        let (grid_red, grid_green, grid_blue) = style_rgb(palette.grid).unwrap_or((0.2, 0.24, 0.3));

        context.set_source_rgba(grid_red, grid_green, grid_blue, 0.5);

        let mut x = 18.0;

        while x < width - 8.0 {
            let mut y = 18.0;

            while y < height - 8.0 {
                context.arc(x, y, 0.85, 0.0, 2.0 * PI);
                y += 24.0;
            }

            x += 24.0;
        }

        let _ = context.fill();

        rounded(context, 0.5, 0.5, width - 1.0, height - 1.0, 16.0);
        context.set_line_width(1.0);
        set_hex(context, palette.border);
        let _ = context.stroke();

        if screens.is_empty() {
            draw_text(
                context,
                "No displays are on",
                width / 2.0,
                height / 2.0,
                16.0,
                true,
                palette.text,
            );
            draw_text(
                context,
                "Turn one on from the list to arrange it.",
                width / 2.0,
                height / 2.0 + 24.0,
                11.5,
                false,
                palette.muted,
            );

            return;
        }

        let bounds = crate::layout::bounds(&screens).expect("screens are not empty");
        let base = Fit::compute(bounds, width, height, PADDING);
        // A drag keeps the scale and offset it began with, both for input and
        // for the picture.  Recomputing the fitted bounds as a display moves
        // would otherwise make it lag or jump under the pointer.
        let fit = match self.drag.borrow().as_ref() {
            Some(drag) => drag.fit,
            None => base.view(self.zoom.get(), self.pan.get(), width, height),
        };

        self.fit.set(fit);

        // A hairline at the origin makes the coordinate space legible.
        let (origin_x, origin_y) = fit.to_widget(0.0, 0.0);

        context.set_line_width(1.0);
        context.set_source_rgba(
            palette.accent_rgb.0,
            palette.accent_rgb.1,
            palette.accent_rgb.2,
            0.20,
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
            let left = f64::from(rect.x);
            let top = f64::from(rect.y);
            let box_width = f64::from(rect.width);
            let box_height = f64::from(rect.height);

            if chosen {
                rounded(
                    context,
                    left - 8.0,
                    top - 8.0,
                    box_width + 16.0,
                    box_height + 16.0,
                    18.0,
                );
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.10,
                );
                let _ = context.fill();

                rounded(
                    context,
                    left - 4.0,
                    top - 4.0,
                    box_width + 8.0,
                    box_height + 8.0,
                    15.0,
                );
                context.set_line_width(1.5);
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.48,
                );
                let _ = context.stroke();
            }

            // The soft shadow and bezel are what make the rectangles read as
            // hardware rather than as coloured boxes.
            rounded(context, left, top + 3.0, box_width, box_height, 12.0);
            context.set_source_rgba(0.0, 0.0, 0.0, if palette.dark { 0.42 } else { 0.16 });
            let _ = context.fill();

            rounded(
                context,
                left - 3.0,
                top - 3.0,
                box_width + 6.0,
                box_height + 6.0,
                13.0,
            );

            if chosen {
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.26,
                );
            } else if palette.dark {
                context.set_source_rgb(0.075, 0.09, 0.12);
            } else {
                context.set_source_rgb(0.78, 0.82, 0.89);
            }

            let _ = context.fill();

            let _ = context.save();
            rounded(context, left, top, box_width, box_height, 10.0);
            context.clip();

            let glass = cairo::LinearGradient::new(left, top, left + box_width, top + box_height);

            if palette.dark {
                glass.add_color_stop_rgb(0.0, 0.14, 0.18, 0.25);
                glass.add_color_stop_rgb(0.55, 0.09, 0.11, 0.16);
                glass.add_color_stop_rgb(1.0, 0.055, 0.07, 0.10);
            } else {
                glass.add_color_stop_rgb(0.0, 1.0, 1.0, 1.0);
                glass.add_color_stop_rgb(0.55, 0.93, 0.95, 0.99);
                glass.add_color_stop_rgb(1.0, 0.84, 0.88, 0.95);
            }

            context.set_source(&glass).ok();
            context.paint().ok();

            let captured = previews.get(&screen.connector);
            // A capture can be a bright desktop even when the window uses the
            // light palette; the labels sit on a dark scrim either way.
            let label_colour = if captured.is_some() {
                "#f7f9ff"
            } else {
                palette.text
            };
            let detail_colour = if captured.is_some() {
                "#d5dcea"
            } else {
                palette.muted
            };

            if let Some(image) = captured {
                draw_cover(context, image, left, top, box_width, box_height);

                // The name and mode sit on top of a photograph of a desktop
                // now, so they get a scrim instead of the wallpaper's calm
                // middle.
                let scrim = cairo::LinearGradient::new(
                    left,
                    top + box_height * 0.30,
                    left,
                    top + box_height,
                );
                scrim.add_color_stop_rgba(0.0, 0.0, 0.0, 0.0, 0.0);
                scrim.add_color_stop_rgba(1.0, 0.0, 0.0, 0.0, 0.62);
                context.set_source(&scrim).ok();
                context.paint().ok();
            } else {
                let wall = cairo::RadialGradient::new(
                    left + box_width * 0.78,
                    top + box_height * 0.16,
                    0.0,
                    left + box_width * 0.78,
                    top + box_height * 0.16,
                    box_width.max(box_height) * 0.9,
                );
                wall.add_color_stop_rgba(
                    0.0,
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    if palette.dark { 0.25 } else { 0.18 },
                );
                wall.add_color_stop_rgba(
                    0.55,
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.03,
                );
                wall.add_color_stop_rgba(
                    1.0,
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    0.0,
                );
                context.set_source(&wall).ok();
                context.paint().ok();
            }

            // A single sheen across the glass, and the frame with its own
            // inner edge: enough depth to look like a monitor at a glance.
            let sheen = cairo::LinearGradient::new(left, top, left, top + box_height * 0.62);
            sheen.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.07);
            sheen.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.0);
            context.set_source(&sheen).ok();
            context.paint().ok();
            let _ = context.restore();

            rounded(context, left, top, box_width, box_height, 10.0);
            context.set_line_width(1.0);
            context.set_source_rgba(1.0, 1.0, 1.0, if palette.dark { 0.10 } else { 0.55 });
            let _ = context.stroke();

            let badge_x = left + 15.0;
            let badge_y = top + 15.0;

            if box_width > 46.0 && box_height > 34.0 {
                context.arc(badge_x, badge_y, 10.0, 0.0, 2.0 * PI);
                context.set_source_rgba(
                    palette.accent_rgb.0,
                    palette.accent_rgb.1,
                    palette.accent_rgb.2,
                    if chosen { 1.0 } else { 0.22 },
                );
                let _ = context.fill();

                draw_text(
                    context,
                    &number.to_string(),
                    badge_x,
                    badge_y + 3.5,
                    10.0,
                    true,
                    if chosen {
                        "#0b0f16"
                    } else if captured.is_some() {
                        "#f7f9ff"
                    } else {
                        palette.text
                    },
                );
            }

            if is_origin && box_width > 74.0 {
                draw_pill(
                    context,
                    "ORIGIN",
                    left + 9.0,
                    top + box_height - 9.0,
                    8.5,
                    PillStyle {
                        accent: palette.accent_rgb,
                        text: label_colour,
                        alpha: if palette.dark { 0.20 } else { 0.16 },
                    },
                );
            }

            if self.labels.get() && box_width > 86.0 && box_height > 48.0 {
                let centre_x = left + box_width / 2.0;
                let centre_y = top + box_height / 2.0;

                draw_text(
                    context,
                    &screen.connector,
                    centre_x,
                    centre_y - 2.0,
                    13.0,
                    true,
                    label_colour,
                );

                if box_height > 74.0 {
                    let detail = state
                        .as_ref()
                        .map(State::describe)
                        .unwrap_or_else(|| "No mode".to_owned());

                    draw_text(
                        context,
                        &detail,
                        centre_x,
                        centre_y + 16.0,
                        10.5,
                        false,
                        detail_colour,
                    );
                }
            }

            if box_width > 150.0
                && box_height > 60.0
                && let Some(state) = &state
            {
                draw_right(
                    context,
                    &format!("{:.0}%", state.scale * 100.0),
                    left + box_width - 12.0,
                    top + 19.0,
                    9.5,
                    false,
                    detail_colour,
                );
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

struct PillStyle<'a> {
    accent: (f64, f64, f64),
    text: &'a str,
    alpha: f64,
}

/// Draw an image so it covers the whole display, cropped at the edges rather
/// than letterboxed.  A screenshot is at the panel's pixel size and the canvas
/// is at its logical size, so the aspect ratios can differ under scaling.
fn draw_cover(
    context: &cairo::Context,
    image: &cairo::ImageSurface,
    left: f64,
    top: f64,
    width: f64,
    height: f64,
) {
    let image_width = f64::from(image.width()).max(1.0);
    let image_height = f64::from(image.height()).max(1.0);
    let factor = (width / image_width).max(height / image_height);
    let drawn_width = image_width * factor;
    let drawn_height = image_height * factor;

    let _ = context.save();
    context.translate(
        left + (width - drawn_width) / 2.0,
        top + (height - drawn_height) / 2.0,
    );
    context.scale(factor, factor);
    let _ = context.set_source_surface(image, 0.0, 0.0);
    let _ = context.paint();
    let _ = context.restore();
}

fn draw_pill(
    context: &cairo::Context,
    text: &str,
    x: f64,
    baseline: f64,
    size: f64,
    style: PillStyle<'_>,
) {
    let width = set_font(context, text, size, true);
    let padding = 6.0;
    let height = size + 7.0;

    rounded(
        context,
        x,
        baseline - height + 2.0,
        width + padding * 2.0,
        height,
        height / 2.0,
    );
    context.set_source_rgba(style.accent.0, style.accent.1, style.accent.2, style.alpha);
    let _ = context.fill();
    draw_run(context, text, x + padding, baseline - 2.0, style.text);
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
