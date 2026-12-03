// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The arithmetic of arranging displays.
//!
//! Everything here is pure and takes logical pixels: the canvas finds a
//! zoom to fit, then hands the pointer delta in logical units to [`place`],
//! which snaps edges together, keeps displays on the grid when no edge is
//! close, and resolves an overlap by the shortest push.  A compositor refuses
//! a layout whose outputs overlap, so the editor must never hand one over; the
//! same functions are what makes dragging feel deliberate rather than free.

/// An axis-aligned rectangle in the compositor's logical coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> i32 {
        self.x + self.width
    }

    pub fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub fn center_x(self) -> i32 {
        self.x + self.width / 2
    }

    pub fn center_y(self) -> i32 {
        self.y + self.height / 2
    }

    pub fn area(self) -> i64 {
        i64::from(self.width) * i64::from(self.height)
    }

    pub fn intersects(self, other: Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    pub fn translated(self, x: i32, y: i32) -> Self {
        Self { x, y, ..self }
    }

    /// The smallest rectangle containing both.
    pub fn union(self, other: Rect) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);

        Self {
            x,
            y,
            width: self.right().max(other.right()) - x,
            height: self.bottom().max(other.bottom()) - y,
        }
    }
}

/// One display on the canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Screen {
    pub connector: String,
    pub rect: Rect,
}

impl Screen {
    pub fn new(connector: impl Into<String>, x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            connector: connector.into(),
            rect: Rect::new(x, y, width, height),
        }
    }
}

/// The lines a snap lined up, in logical coordinates, so the canvas can draw
/// what it just did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Guides {
    pub vertical: Vec<i32>,
    pub horizontal: Vec<i32>,
}

impl Guides {
    pub fn is_empty(&self) -> bool {
        self.vertical.is_empty() && self.horizontal.is_empty()
    }

    fn note_vertical(&mut self, x: i32) {
        if !self.vertical.contains(&x) {
            self.vertical.push(x);
        }
    }

    fn note_horizontal(&mut self, y: i32) {
        if !self.horizontal.contains(&y) {
            self.horizontal.push(y);
        }
    }
}

/// The box containing every screen, or `None` for an empty layout.
pub fn bounds(screens: &[Screen]) -> Option<Rect> {
    let mut screens = screens.iter();

    let first = screens.next()?.rect;

    Some(screens.fold(first, |bounds, screen| bounds.union(screen.rect)))
}

/// Move every screen so the top-left of the layout sits at the origin.
pub fn normalize(screens: &mut [Screen]) {
    let Some(bounds) = bounds(screens) else {
        return;
    };

    if bounds.x == 0 && bounds.y == 0 {
        return;
    }

    for screen in screens {
        screen.rect.x -= bounds.x;
        screen.rect.y -= bounds.y;
    }
}

/// Place a screen at `x, y`, snapping and separating it from the others.
///
/// `threshold` is in logical pixels: the canvas divides its own pixel
/// tolerance by the zoom before calling.  `grid` of zero disables grid
/// snapping.
pub fn place(
    others: &[Screen],
    width: i32,
    height: i32,
    x: i32,
    y: i32,
    threshold: i32,
    grid: i32,
) -> ((i32, i32), Guides) {
    let (mut x, mut y, mut guides) = snap(x, y, width, height, others, threshold, grid);

    // A snap can line two displays up and put them on top of each other; the
    // shortest push out of that overlap is what makes a drop feel settled.
    (x, y) = settle(x, y, width, height, others);

    // The push may have moved the display off the guide it snapped to, so the
    // guides are kept only where the final position still agrees with them.
    guides
        .vertical
        .retain(|guide| *guide == x || *guide == x + width);
    guides
        .horizontal
        .retain(|guide| *guide == y || *guide == y + height);

    ((x, y), guides)
}

/// Snap a rectangle's edges to the other screens, or to the grid.
pub fn snap(
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    others: &[Screen],
    threshold: i32,
    grid: i32,
) -> (i32, i32, Guides) {
    let mut guides = Guides::default();
    // (distance, candidate, guide)
    let mut best_x: Option<(i32, i32, i32)> = None;
    let mut best_y: Option<(i32, i32, i32)> = None;

    fn consider(
        current: i32,
        threshold: i32,
        candidate: i32,
        guide: i32,
        best: &mut Option<(i32, i32, i32)>,
    ) {
        let distance = candidate.abs_diff(current) as i32;

        if distance <= threshold && best.is_none_or(|(known, _, _)| distance < known) {
            *best = Some((distance, candidate, guide));
        }
    }

    // The origin is an edge like any other: it is where every compositor's
    // coordinate space starts, and aligning to it is never wrong.
    consider(x, threshold, 0, 0, &mut best_x);
    consider(y, threshold, 0, 0, &mut best_y);

    for screen in others {
        let other = screen.rect;

        consider(x, threshold, other.x, other.x, &mut best_x);
        consider(x, threshold, other.right(), other.right(), &mut best_x);
        consider(
            x,
            threshold,
            other.right() - width,
            other.right(),
            &mut best_x,
        );
        consider(x, threshold, other.x - width, other.x, &mut best_x);
        consider(
            x,
            threshold,
            other.center_x() - width / 2,
            other.center_x(),
            &mut best_x,
        );

        consider(y, threshold, other.y, other.y, &mut best_y);
        consider(y, threshold, other.bottom(), other.bottom(), &mut best_y);
        consider(
            y,
            threshold,
            other.bottom() - height,
            other.bottom(),
            &mut best_y,
        );
        consider(y, threshold, other.y - height, other.y, &mut best_y);
        consider(
            y,
            threshold,
            other.center_y() - height / 2,
            other.center_y(),
            &mut best_y,
        );
    }

    if let Some((_, _, guide)) = best_x {
        guides.note_vertical(guide);
    }

    if let Some((_, _, guide)) = best_y {
        guides.note_horizontal(guide);
    }

    let mut snapped_x = best_x.map(|(_, candidate, _)| candidate).unwrap_or(x);
    let mut snapped_y = best_y.map(|(_, candidate, _)| candidate).unwrap_or(y);

    if best_x.is_none() && grid > 0 {
        snapped_x = round_to(snapped_x, grid);
    }

    if best_y.is_none() && grid > 0 {
        snapped_y = round_to(snapped_y, grid);
    }

    // Only guides the final position still lies on survive: an edge of the
    // display, never some line it merely passed on the way.
    guides
        .vertical
        .retain(|guide| *guide == snapped_x || *guide == snapped_x + width);
    guides
        .horizontal
        .retain(|guide| *guide == snapped_y || *guide == snapped_y + height);

    (snapped_x, snapped_y, guides)
}

/// The shortest sequence of pushes that leaves the rectangle touching no other.
pub fn settle(x: i32, y: i32, width: i32, height: i32, others: &[Screen]) -> (i32, i32) {
    let mut x = x;
    let mut y = y;

    for _ in 0..32 {
        let me = Rect::new(x, y, width, height);
        let Some(other) = others
            .iter()
            .map(|screen| screen.rect)
            .find(|other| me.intersects(*other))
        else {
            return (x, y);
        };

        let pushes = [
            (other.right() - x, 0),
            (other.x - (x + width), 0),
            (0, other.bottom() - y),
            (0, other.y - (y + height)),
        ];
        let push = pushes
            .into_iter()
            .min_by_key(|(dx, dy)| dx.abs() + dy.abs())
            .expect("four pushes");

        // A zero push (touching but not overlapping) cannot happen here, but a
        // degenerate screen with no area could loop; the iteration bound and
        // this guard keep a bad model from hanging the window.
        if push == (0, 0) {
            return (x, y);
        }

        x += push.0;
        y += push.1;
    }

    (x, y)
}

/// Arrange the displays in one row, left to right in their current order.
pub fn auto_arrange(screens: &[Screen]) -> Vec<(String, (i32, i32))> {
    let mut ordered: Vec<&Screen> = screens.iter().collect();

    ordered.sort_by(|left, right| {
        left.rect
            .x
            .cmp(&right.rect.x)
            .then(left.rect.y.cmp(&right.rect.y))
            .then(left.connector.cmp(&right.connector))
    });

    let mut x = 0;
    let mut placements = Vec::with_capacity(ordered.len());

    for screen in ordered {
        placements.push((screen.connector.clone(), (x, 0)));
        x += screen.rect.width;
    }

    placements
}

/// Arrange the displays in one column, top to bottom.
pub fn auto_stack(screens: &[Screen]) -> Vec<(String, (i32, i32))> {
    let mut ordered: Vec<&Screen> = screens.iter().collect();

    ordered.sort_by(|left, right| {
        left.rect
            .y
            .cmp(&right.rect.y)
            .then(left.rect.x.cmp(&right.rect.x))
            .then(left.connector.cmp(&right.connector))
    });

    let mut y = 0;
    let mut placements = Vec::with_capacity(ordered.len());

    for screen in ordered {
        placements.push((screen.connector.clone(), (0, y)));
        y += screen.rect.height;
    }

    placements
}

/// Move the chosen display to the origin and carry the others with it, so the
/// arrangement as a whole keeps its shape.
pub fn move_origin(screens: &mut [Screen], connector: &str) -> bool {
    let Some(origin) = screens
        .iter()
        .find(|screen| screen.connector == connector)
        .map(|screen| screen.rect)
    else {
        return false;
    };

    let (dx, dy) = (-origin.x, -origin.y);

    if dx == 0 && dy == 0 {
        return false;
    }

    for screen in screens {
        screen.rect.x += dx;
        screen.rect.y += dy;
    }

    true
}

/// A zoom and offset that fit a logical layout into a widget.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

/// The closest the arrangement canvas zooms out, relative to a fitted layout.
pub const MIN_ZOOM: f64 = 0.2;
/// The furthest the arrangement canvas zooms in, relative to a fitted layout.
pub const MAX_ZOOM: f64 = 8.0;

impl Fit {
    pub fn compute(bounds: Rect, width: f64, height: f64, padding: f64) -> Self {
        let available_width = (width - padding * 2.0).max(1.0);
        let available_height = (height - padding * 2.0).max(1.0);
        let scale = (available_width / f64::from(bounds.width.max(1)))
            .min(available_height / f64::from(bounds.height.max(1)))
            .clamp(0.005, 4.0);
        let drawn_width = f64::from(bounds.width) * scale;
        let drawn_height = f64::from(bounds.height) * scale;

        Self {
            scale,
            offset_x: (width - drawn_width) / 2.0 - f64::from(bounds.x) * scale,
            offset_y: (height - drawn_height) / 2.0 - f64::from(bounds.y) * scale,
        }
    }

    /// Logical coordinates to widget coordinates.
    pub fn to_widget(self, x: f64, y: f64) -> (f64, f64) {
        (
            x * self.scale + self.offset_x,
            y * self.scale + self.offset_y,
        )
    }

    /// Widget coordinates to logical coordinates.
    pub fn to_logical(self, x: f64, y: f64) -> (f64, f64) {
        (
            (x - self.offset_x) / self.scale,
            (y - self.offset_y) / self.scale,
        )
    }

    /// This fitted mapping, zoomed about the middle of the widget and panned.
    ///
    /// The fitted layout stays the centre of the view at every zoom, so a
    /// person who zooms in does not lose the arrangement off one edge; the pan
    /// is theirs to move afterwards.
    pub fn view(self, zoom: f64, pan: (f64, f64), width: f64, height: f64) -> Self {
        let zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let centre_x = width / 2.0;
        let centre_y = height / 2.0;

        Self {
            scale: self.scale * zoom,
            offset_x: centre_x + (self.offset_x - centre_x) * zoom + pan.0,
            offset_y: centre_y + (self.offset_y - centre_y) * zoom + pan.1,
        }
    }

    /// A widget-sized rect for a logical one.
    pub fn rect(self, rect: Rect) -> Rect {
        let (x, y) = self.to_widget(f64::from(rect.x), f64::from(rect.y));

        Rect::new(
            x.round() as i32,
            y.round() as i32,
            (f64::from(rect.width) * self.scale).round().max(1.0) as i32,
            (f64::from(rect.height) * self.scale).round().max(1.0) as i32,
        )
    }
}

fn round_to(value: i32, step: i32) -> i32 {
    if step <= 0 {
        return value;
    }

    ((value as f64 / f64::from(step)).round() * f64::from(step)) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(connector: &str, x: i32, y: i32, width: i32, height: i32) -> Screen {
        Screen::new(connector, x, y, width, height)
    }

    #[test]
    fn zooming_keeps_the_layout_centred() {
        let fitted = Fit::compute(Rect::new(0, 0, 1000, 500), 800.0, 600.0, 0.0);
        let zoomed = fitted.view(2.0, (0.0, 0.0), 800.0, 600.0);

        assert!((zoomed.scale - fitted.scale * 2.0).abs() < 1e-9);
        assert_eq!(zoomed.to_widget(500.0, 250.0), (400.0, 300.0));
    }

    #[test]
    fn panning_moves_the_arrangement_and_zooming_clamps() {
        let fitted = Fit::compute(Rect::new(0, 0, 1000, 500), 800.0, 600.0, 0.0);
        let panned = fitted.view(1.0, (30.0, -20.0), 800.0, 600.0);

        assert_eq!(panned.to_widget(500.0, 250.0), (430.0, 280.0));

        let too_far = fitted.view(1000.0, (0.0, 0.0), 800.0, 600.0);

        assert!((too_far.scale - fitted.scale * MAX_ZOOM).abs() < 1e-9);
    }

    #[test]
    fn the_box_contains_every_screen() {
        let screens = vec![
            screen("DP-1", 0, 0, 1920, 1080),
            screen("HDMI-A-1", 1920, 200, 2560, 1440),
        ];

        assert_eq!(bounds(&screens), Some(Rect::new(0, 0, 4480, 1640)));
    }

    #[test]
    fn normalizing_puts_the_layout_at_the_origin() {
        let mut screens = vec![
            screen("DP-1", -1920, 120, 1920, 1080),
            screen("HDMI-A-1", 0, 0, 2560, 1440),
        ];

        normalize(&mut screens);

        assert_eq!(screens[0].rect.x, 0);
        assert_eq!(screens[1].rect.x, 1920);
        assert_eq!(screens[0].rect.y, 120);
        assert_eq!(screens[1].rect.y, 0);

        // The box now starts at the origin.
        assert_eq!(bounds(&screens).unwrap().x, 0);
        assert_eq!(bounds(&screens).unwrap().y, 0);
    }

    #[test]
    fn a_near_edge_snaps_to_it() {
        let others = vec![screen("DP-1", 0, 0, 1920, 1080)];
        let ((x, y), guides) = place(&others, 2560, 1440, 1925, 8, 20, 8);

        assert_eq!((x, y), (1920, 0));
        assert!(guides.vertical.contains(&1920));
        assert!(guides.horizontal.contains(&0));
    }

    #[test]
    fn a_far_edge_uses_the_grid_instead() {
        let others = vec![screen("DP-1", 0, 0, 1920, 1080)];
        let ((x, y), guides) = place(&others, 800, 600, 3021, 1203, 10, 8);

        assert_eq!((x, y), (3024, 1200));
        assert!(guides.is_empty());
    }

    #[test]
    fn a_drop_on_another_display_is_pushed_out() {
        let others = vec![screen("DP-1", 0, 0, 1920, 1080)];
        let ((x, y), _) = place(&others, 1280, 720, 300, 200, 6, 0);

        // The shortest push right is 1620; the shortest push down is 880, so
        // the overlap is resolved by moving below the other display.
        assert!(!Rect::new(x, y, 1280, 720).intersects(others[0].rect));
        assert_eq!((x, y), (300, 1080));
    }

    #[test]
    fn settling_repeats_until_nothing_overlaps() {
        let others = vec![
            screen("A", 0, 0, 1000, 1000),
            screen("B", 1000, 0, 1000, 1000),
        ];
        let (x, y) = settle(900, 100, 800, 600, &others);
        let me = Rect::new(x, y, 800, 600);

        for screen in &others {
            assert!(!me.intersects(screen.rect), "{me:?} hits {:?}", screen.rect);
        }
    }

    #[test]
    fn auto_arrange_follows_the_current_left_to_right_order() {
        let screens = vec![
            screen("HDMI-A-1", 4000, 0, 2560, 1440),
            screen("DP-1", 0, 200, 1920, 1080),
        ];
        let placements = auto_arrange(&screens);

        assert_eq!(placements[0], ("DP-1".to_owned(), (0, 0)));
        assert_eq!(placements[1], ("HDMI-A-1".to_owned(), (1920, 0)));
    }

    #[test]
    fn auto_stack_lays_them_out_in_a_column() {
        let screens = vec![
            screen("HDMI-A-1", 0, 1000, 2560, 1440),
            screen("DP-1", 0, 0, 1920, 1080),
        ];
        let placements = auto_stack(&screens);

        assert_eq!(placements[0], ("DP-1".to_owned(), (0, 0)));
        assert_eq!(placements[1], ("HDMI-A-1".to_owned(), (0, 1080)));
    }

    #[test]
    fn the_origin_display_can_be_moved_and_the_rest_follow() {
        let mut screens = vec![
            screen("DP-1", 0, 0, 1920, 1080),
            screen("HDMI-A-1", 1920, 0, 2560, 1440),
        ];

        assert!(move_origin(&mut screens, "HDMI-A-1"));
        assert_eq!(screens[1].rect.x, 0);
        assert_eq!(screens[0].rect.x, -1920);
        assert!(!move_origin(&mut screens, "HDMI-A-1"));
    }

    #[test]
    fn the_fit_maps_both_ways() {
        let fit = Fit::compute(Rect::new(-1920, 0, 4480, 1440), 800.0, 400.0, 20.0);

        let (x, y) = fit.to_widget(0.0, 0.0);
        let (l_x, l_y) = fit.to_logical(x, y);

        assert!((l_x - 0.0).abs() < 0.001);
        assert!((l_y - 0.0).abs() < 0.001);
        assert!(fit.scale > 0.0);
        assert_eq!(
            fit.rect(Rect::new(-1920, 0, 1920, 1080)).width,
            (1920.0 * fit.scale).round() as i32
        );
    }
}
