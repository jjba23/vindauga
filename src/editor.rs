// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The state of the window: what every display is, and what it should be.
//!
//! The compositor reports [`Output`]s.  The editor keeps a [`State`] for each
//! of them, changes that state while a person drags, picks and turns, and hands
//! the result to a backend only when Apply is pressed.  Nothing here draws and
//! nothing here talks to a compositor, so the whole editing model is testable
//! without a session.

use std::collections::BTreeMap;

use crate::backend::Features;
use crate::layout::{self, Guides, Screen};
use crate::model::{Layout, Mode, Output, State, Transform, Vrr};

/// The scale factors the interface offers as buttons.  A custom value can still
/// be typed; these are the ones a person reaches for.
pub const SCALE_PRESETS: [f64; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

pub struct Editor {
    /// Every output, as the compositor last reported it.
    pub outputs: Vec<Output>,
    /// What each output should be.  A connected output always has an entry.
    desired: BTreeMap<String, State>,
    /// The layout the compositor has accepted, for Revert.
    pub applied: Option<Layout>,
    pub selected: Option<String>,
    pub features: Features,
    pub backend: String,
    pub show_all_modes: bool,
    /// Modes remembered from the last saved arrangement for heads whose
    /// compositor currently advertises none.  A hint, not part of the edit:
    /// it is used only when such a head is switched back on.
    saved_modes: BTreeMap<String, Mode>,
}

impl Editor {
    pub fn new(outputs: Vec<Output>, features: Features, backend: impl Into<String>) -> Self {
        let mut desired = BTreeMap::new();

        for output in &outputs {
            desired.insert(output.connector.clone(), output.state());
        }

        let selected = outputs
            .iter()
            .find(|output| output.enabled)
            .or_else(|| outputs.first())
            .map(|output| output.connector.clone());

        Self {
            outputs,
            desired,
            applied: None,
            selected,
            features,
            backend: backend.into(),
            show_all_modes: false,
            saved_modes: BTreeMap::new(),
        }
    }

    /// Take a fresh report from the compositor.  Unsaved edits are kept when
    /// there are any; a clean editor adopts what the compositor now says, so a
    /// change made by another tool does not leave the window showing a stale
    /// arrangement that the next Apply would put back.
    pub fn reload(&mut self, outputs: Vec<Output>) {
        let keep_edits = self.is_dirty();
        let previous = std::mem::replace(&mut self.outputs, outputs);
        let mut desired = BTreeMap::new();

        for output in &self.outputs {
            let old = self.desired.get(&output.connector).cloned();
            let actual = output.state();
            let state = if keep_edits {
                old.or_else(|| {
                    previous
                        .iter()
                        .find(|previous| previous.connector == output.connector)
                        .map(|previous| previous.state())
                })
                .unwrap_or_else(|| actual.clone())
            } else if self.features.vrr_on_demand
                && actual.vrr == Vrr::On
                && old.as_ref().is_some_and(|state| state.vrr == Vrr::OnDemand)
                && self
                    .applied
                    .as_ref()
                    .and_then(|layout| layout.get(&output.connector))
                    .is_some_and(|applied| applied.vrr == Vrr::OnDemand)
            {
                // niri reports on-demand as enabled; keep the choice the
                // window made rather than turning it into plain "on".
                State {
                    vrr: Vrr::OnDemand,
                    ..actual.clone()
                }
            } else {
                actual.clone()
            };

            desired.insert(output.connector.clone(), state.resolved(output));
        }

        self.desired = desired;

        if self
            .selected
            .as_deref()
            .is_none_or(|selected| !self.desired.contains_key(selected))
        {
            self.selected = self
                .outputs
                .iter()
                .find(|output| output.enabled)
                .or_else(|| self.outputs.first())
                .map(|output| output.connector.clone());
        }

        // A display that has gone away takes its saved choice with it.
        if let Some(applied) = &mut self.applied {
            applied
                .displays
                .retain(|connector, _| self.desired.contains_key(connector));
        }
    }

    /// Recover the mode a display had in the last saved arrangement when the
    /// compositor no longer advertises any for it (Sway does this while a head
    /// is disabled).  This is a hint for enabling the display, not an edit: it
    /// must not make a fresh editor dirty or stop compositor reloads.
    pub fn offer_saved_modes(&mut self, saved: &Layout) {
        for output in &self.outputs {
            if !output.modes.is_empty() {
                continue;
            }

            if let Some(mode) = saved
                .get(&output.connector)
                .and_then(|state| state.mode.clone())
            {
                self.saved_modes.insert(output.connector.clone(), mode);
            }
        }
    }

    pub fn output(&self, connector: &str) -> Option<&Output> {
        self.outputs
            .iter()
            .find(|output| output.connector == connector)
    }

    pub fn selected_output(&self) -> Option<&Output> {
        self.selected
            .as_deref()
            .and_then(|connector| self.output(connector))
    }

    pub fn select(&mut self, connector: &str) {
        if self.desired.contains_key(connector) {
            self.selected = Some(connector.to_owned());
        }
    }

    pub fn state(&self, connector: &str) -> Option<&State> {
        self.desired.get(connector)
    }

    pub fn state_mut(&mut self, connector: &str) -> Option<&mut State> {
        self.desired.get_mut(connector)
    }

    /// The state the selected display would actually get: a mode that exists,
    /// a scale inside the protocol's range.
    pub fn resolved(&self, connector: &str) -> Option<State> {
        let output = self.output(connector)?;
        let state = self.state(connector)?;

        Some(state.resolved(output))
    }

    pub fn is_dirty(&self) -> bool {
        self.outputs.iter().any(|output| {
            let Some(desired) = self.desired.get(&output.connector) else {
                return false;
            };
            let mut desired = desired.resolved(output);
            let current = output.state();

            // niri's output report has a bool for VRR, not the three-way
            // setting the protocol accepts.  An on-demand layout that has just
            // been accepted therefore reads back as "on"; if the applied
            // layout is still the working state, that readback is not another
            // change waiting to be applied.
            if self.features.vrr_on_demand
                && desired.vrr == Vrr::OnDemand
                && current.vrr == Vrr::On
                && self
                    .applied
                    .as_ref()
                    .and_then(|layout| layout.get(&output.connector))
                    .is_some_and(|applied| same_state(applied, &desired))
            {
                desired.vrr = Vrr::On;
            }

            !same_state(&desired, &current)
        })
    }

    /// The layout Apply would send.
    pub fn layout(&self) -> Layout {
        let mut layout = Layout::new();

        for (connector, state) in &self.desired {
            layout.insert(connector.clone(), state.clone());
        }

        layout
    }

    /// Make a layout the backend accepted the working state.  Without this the
    /// window would keep showing the arrangement from before an Apply, and a
    /// second Apply would put that old arrangement back.
    pub fn adopt(&mut self, layout: Layout) {
        let mut desired = BTreeMap::new();

        for output in &self.outputs {
            let state = layout
                .get(&output.connector)
                .cloned()
                .unwrap_or_else(|| output.state())
                .resolved(output);

            desired.insert(output.connector.clone(), state);
        }

        self.desired = desired;

        if self
            .selected
            .as_deref()
            .is_none_or(|selected| !self.desired.contains_key(selected))
        {
            self.selected = self
                .outputs
                .iter()
                .find(|output| output.enabled)
                .or_else(|| self.outputs.first())
                .map(|output| output.connector.clone());
        }
    }

    /// The layout with every mode resolved against its display, which is what
    /// `dump` prints and what a saved layout records.
    pub fn resolved_layout(&self) -> Layout {
        let mut layout = Layout::new();

        for output in &self.outputs {
            if let Some(state) = self.desired.get(&output.connector) {
                layout.insert(output.connector.clone(), state.resolved(output));
            }
        }

        layout
    }

    /// The enabled displays as rectangles, for the canvas and the arithmetic.
    pub fn screens(&self) -> Vec<Screen> {
        let mut screens = Vec::new();

        for output in &self.outputs {
            let Some(state) = self.resolved(&output.connector) else {
                continue;
            };

            if !state.enabled {
                continue;
            }

            let (width, height) = state.logical_size();

            if width <= 0 || height <= 0 {
                continue;
            }

            screens.push(Screen::new(
                &output.connector,
                state.position.0,
                state.position.1,
                width,
                height,
            ));
        }

        screens
    }

    pub fn screen(&self, connector: &str) -> Option<Screen> {
        self.screens()
            .into_iter()
            .find(|screen| screen.connector == connector)
    }

    pub fn origin(&self) -> Option<String> {
        self.layout().origin().map(|connector| connector.to_owned())
    }

    /// Move one display, snapping its edges to the others and separating it
    /// from anything it was dropped on.
    pub fn move_to(
        &mut self,
        connector: &str,
        x: i32,
        y: i32,
        threshold: i32,
        grid: i32,
    ) -> Guides {
        let Some(screen) = self.screen(connector) else {
            return Guides::default();
        };
        let others: Vec<Screen> = self
            .screens()
            .into_iter()
            .filter(|other| other.connector != connector)
            .collect();
        let ((x, y), guides) = layout::place(
            &others,
            screen.rect.width,
            screen.rect.height,
            x,
            y,
            threshold,
            grid,
        );

        if let Some(state) = self.state_mut(connector) {
            state.position = (x, y);
        }

        guides
    }

    pub fn auto_arrange(&mut self) {
        let placements = layout::auto_arrange(&self.screens());

        self.place_all(&placements);
    }

    pub fn auto_stack(&mut self) {
        let placements = layout::auto_stack(&self.screens());

        self.place_all(&placements);
    }

    fn place_all(&mut self, placements: &[(String, (i32, i32))]) {
        for (connector, position) in placements {
            if let Some(state) = self.state_mut(connector) {
                state.position = *position;
            }
        }
    }

    /// Make a display the one at the origin, carrying the rest with it so the
    /// arrangement keeps its shape.
    pub fn set_origin(&mut self, connector: &str) -> bool {
        let mut screens = self.screens();

        if !layout::move_origin(&mut screens, connector) {
            return false;
        }

        for screen in screens {
            if let Some(state) = self.state_mut(&screen.connector) {
                state.position = (screen.rect.x, screen.rect.y);
            }
        }

        true
    }

    pub fn set_enabled(&mut self, connector: &str, enabled: bool) {
        let Some(output) = self.output(connector).cloned() else {
            return;
        };
        let position = self
            .state(connector)
            .map(|state| state.position)
            .unwrap_or((0, 0));
        let recovered = self.saved_modes.get(connector).cloned();
        let mut placed = position;

        if enabled
            && output.modes.is_empty()
            && self
                .state(connector)
                .is_none_or(|state| state.mode.is_none())
            && recovered.is_none()
        {
            return;
        }

        if enabled
            && let Some(state) = self.state_mut(connector)
            && state.mode.is_none()
        {
            state.mode = output.preferred_mode().cloned().or(recovered);
        }

        let (width, height) = self
            .resolved(connector)
            .map(|state| state.logical_size())
            .unwrap_or((0, 0));

        if enabled {
            // A display coming back has the position it had; a display that
            // has never been placed would land on top of another.
            let others: Vec<Screen> = self
                .screens()
                .into_iter()
                .filter(|screen| screen.connector != connector)
                .collect();
            let rect = layout::Rect::new(position.0, position.1, width.max(1), height.max(1));

            if others.iter().any(|other| other.rect.intersects(rect)) {
                let x = others
                    .iter()
                    .map(|other| other.rect.right())
                    .max()
                    .unwrap_or(0);

                placed = layout::place(&others, width.max(1), height.max(1), x, 0, 0, 0).0;
            }
        }

        if let Some(state) = self.state_mut(connector) {
            state.enabled = enabled;
            state.position = placed;
        }
    }

    /// Pick a resolution, keeping the refresh rate the display is already using
    /// when that resolution has it.
    pub fn set_resolution(&mut self, connector: &str, width: u32, height: u32) {
        let Some(output) = self.output(connector).cloned() else {
            return;
        };
        let modes = output.modes_at(width, height);

        if modes.is_empty() {
            return;
        }

        let current = self
            .state(connector)
            .and_then(|state| state.mode.as_ref())
            .map(Mode::refresh_hz);
        let chosen = current
            .and_then(|rate| {
                modes
                    .iter()
                    .find(|mode| (mode.refresh_hz() - rate).abs() < 0.5)
                    .copied()
            })
            .or_else(|| modes.iter().find(|mode| mode.preferred).copied())
            .or_else(|| modes.first().copied())
            .cloned();

        if let Some(mode) = chosen
            && let Some(state) = self.state_mut(connector)
        {
            state.mode = Some(mode);
        }
    }

    /// Pick one exact mode, refresh rate included.
    pub fn set_mode(&mut self, connector: &str, mode: Mode) {
        if let Some(state) = self.state_mut(connector) {
            state.mode = Some(mode);
        }
    }

    pub fn set_scale(&mut self, connector: &str, scale: f64) {
        if let Some(state) = self.state_mut(connector) {
            state.scale = scale.clamp(crate::model::MIN_SCALE, crate::model::MAX_SCALE);
        }
    }

    pub fn set_transform(&mut self, connector: &str, transform: Transform) {
        // Turning a display on its side changes the box it occupies.  The
        // top-left corner stays where it is, which is where a person who has
        // just moved the display expects it to stay; the canvas shows the new
        // extent at once.
        if let Some(state) = self.state_mut(connector) {
            state.transform = transform;
        }
    }

    pub fn set_vrr(&mut self, connector: &str, vrr: Vrr) {
        let supported = self
            .output(connector)
            .is_some_and(|output| output.vrr_supported);

        if let Some(state) = self.state_mut(connector) {
            state.vrr = if supported { vrr } else { Vrr::Off };
        }
    }

    pub fn set_position(&mut self, connector: &str, position: (i32, i32)) {
        if let Some(state) = self.state_mut(connector) {
            state.position = position;
        }
    }

    /// The modes worth showing for a display: everything when `show_all_modes`
    /// is on, otherwise what a person would actually choose.  A 640×480 mode is
    /// still in the report, and still one keystroke away.
    pub fn modes_for(&self, connector: &str) -> Vec<Mode> {
        let Some(output) = self.output(connector) else {
            return Vec::new();
        };
        let current = self.state(connector).and_then(|state| state.mode.clone());
        let mut modes = output.modes.clone();

        if !self.show_all_modes {
            // Hiding the low modes must not hide the one that is showing, or
            // the sheet would offer a resolution the display is not using.
            modes.retain(|mode| {
                (mode.width >= 1024 && mode.height >= 600)
                    || current.as_ref().is_some_and(|current| {
                        current.width == mode.width && current.height == mode.height
                    })
            });
        }

        modes.sort_by(|left, right| {
            right
                .pixels()
                .cmp(&left.pixels())
                .then(right.refresh_mhz.cmp(&left.refresh_mhz))
        });

        modes
    }

    /// The resolutions the interface offers, and how many modes each has.
    pub fn resolutions(&self, connector: &str) -> Vec<(u32, u32)> {
        let mut resolutions: Vec<(u32, u32)> = self
            .modes_for(connector)
            .iter()
            .map(|mode| (mode.width, mode.height))
            .collect();

        resolutions.dedup();

        resolutions
    }

    /// The refresh rates at one resolution, fastest first.
    pub fn rates(&self, connector: &str, width: u32, height: u32) -> Vec<Mode> {
        let mut modes: Vec<Mode> = self
            .modes_for(connector)
            .into_iter()
            .filter(|mode| mode.width == width && mode.height == height)
            .collect();

        modes.sort_by_key(|mode| std::cmp::Reverse(mode.refresh_mhz));
        modes.dedup();

        modes
    }

    /// What the display will look like in logical pixels: the number the Scale
    /// row shows under its buttons.
    pub fn looks_like(&self, connector: &str) -> Option<(i32, i32)> {
        let state = self.resolved(connector)?;

        if state.enabled {
            Some(state.logical_size())
        } else {
            None
        }
    }

    pub fn save_applied(&mut self, layout: Layout) {
        self.applied = Some(layout);
    }
}

/// Whether two states would put a display in the same place: the same mode by
/// value, not by the `preferred` flag the compositor attaches to it.
pub fn same_state(left: &State, right: &State) -> bool {
    left.enabled == right.enabled
        && left.scale == right.scale
        && left.transform == right.transform
        && left.position == right.position
        && left.vrr == right.vrr
        && match (&left.mode, &right.mode) {
            (Some(left), Some(right)) => {
                left.width == right.width
                    && left.height == right.height
                    && left.refresh_mhz == right.refresh_mhz
            }
            (None, None) => true,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(connector: &str, width: u32, height: u32) -> Output {
        let mode = Mode::preferred(width, height, 60_000);
        let mut modes = vec![mode.clone()];

        if width >= 2560 {
            modes.push(Mode::new(width, height, 144_000));
        }

        Output {
            connector: connector.to_owned(),
            description: connector.to_owned(),
            make: String::new(),
            model: String::new(),
            serial: None,
            physical_mm: None,
            modes,
            current: Some(mode),
            enabled: true,
            position: (0, 0),
            scale: 1.0,
            transform: Transform::Normal,
            vrr: Vrr::Off,
            vrr_supported: true,
        }
    }

    fn editor() -> Editor {
        let mut left = output("DP-1", 1920, 1080);

        left.position = (0, 0);

        let mut right = output("HDMI-A-1", 2560, 1440);

        right.position = (1920, 0);

        Editor::new(
            vec![left, right],
            Features {
                vrr: true,
                vrr_on_demand: false,
                primary: false,
            },
            "test",
        )
    }

    #[test]
    fn a_fresh_editor_has_nothing_to_apply() {
        assert!(!editor().is_dirty());
    }

    #[test]
    fn adopting_a_layout_makes_it_the_working_state() {
        let mut editor = editor();
        let mut layout = Layout::new();
        let mut changed = editor.state("DP-1").unwrap().clone();

        changed.scale = 1.5;
        layout.insert("DP-1", changed);
        editor.adopt(layout);

        assert_eq!(editor.state("DP-1").unwrap().scale, 1.5);
    }

    #[test]
    fn an_applied_on_demand_layout_is_not_dirty_when_it_reads_back_as_on() {
        let mut editor = editor();

        editor.features.vrr_on_demand = true;
        editor.outputs[0].vrr = Vrr::On;
        editor.set_vrr("DP-1", Vrr::OnDemand);

        assert!(editor.is_dirty(), "choosing on-demand is a real change");

        let layout = editor.layout();

        editor.save_applied(layout);

        assert!(
            !editor.is_dirty(),
            "the accepted on-demand layout should not stay pending after a bool readback"
        );
    }

    #[test]
    fn a_changed_scale_is_dirty_and_can_be_taken_back() {
        let mut editor = editor();

        editor.set_scale("DP-1", 1.5);

        assert!(editor.is_dirty());
        assert_eq!(editor.looks_like("DP-1"), Some((1280, 720)));

        editor.set_scale("DP-1", 1.0);

        assert!(!editor.is_dirty());
    }

    #[test]
    fn dragging_keeps_displays_apart() {
        let mut editor = editor();

        editor.move_to("HDMI-A-1", 100, 0, 20, 8);

        let screen = editor.screen("HDMI-A-1").expect("the display is there");

        assert!(!screen.rect.intersects(editor.screen("DP-1").unwrap().rect));
    }

    #[test]
    fn a_saved_mode_lets_a_head_with_no_modes_come_back() {
        let mut right = output("HDMI-A-1", 2560, 1440);

        right.modes.clear();
        right.current = None;
        right.enabled = false;

        let mut editor = Editor::new(vec![right], Features::default(), "wlr-output-management");
        let mut saved = Layout::new();

        saved.insert(
            "HDMI-A-1",
            State {
                enabled: false,
                mode: Some(Mode::new(2560, 1440, 60_000)),
                scale: 1.0,
                transform: Transform::Normal,
                position: (0, 0),
                vrr: Vrr::Off,
            },
        );
        editor.offer_saved_modes(&saved);

        assert!(
            !editor.is_dirty(),
            "a saved mode on an off display is a hint, not an edit"
        );

        // A clean reload replaces the desired states; the hint must survive it.
        editor.reload(editor.outputs.clone());
        assert!(!editor.is_dirty());
        editor.set_enabled("HDMI-A-1", true);

        assert!(editor.state("HDMI-A-1").unwrap().enabled);
        assert_eq!(
            editor.state("HDMI-A-1").unwrap().mode,
            Some(Mode::new(2560, 1440, 60_000))
        );
        let screens = editor.screens();

        assert_eq!(screens.len(), 1);
        assert_eq!(screens[0].rect.width, 2560);
        assert_eq!(screens[0].rect.height, 1440);
    }

    #[test]
    fn enabling_a_display_places_it_beside_the_others() {
        let mut editor = editor();

        editor.set_enabled("HDMI-A-1", false);
        assert_eq!(editor.screens().len(), 1);

        editor.set_enabled("HDMI-A-1", true);

        let screens = editor.screens();

        assert_eq!(screens.len(), 2);
        assert!(!screens[0].rect.intersects(screens[1].rect));
    }

    #[test]
    fn a_resolution_keeps_the_refresh_rate_it_can() {
        let mut editor = editor();

        editor.set_resolution("HDMI-A-1", 2560, 1440);

        let state = editor.state("HDMI-A-1").unwrap();

        // 2560 × 1440 @ 60 Hz is already in use, so changing the resolution to
        // the one already showing keeps the rate rather than jumping to the
        // fastest mode the display can do.
        assert_eq!(
            state.mode.as_ref().map(|mode| mode.refresh_mhz),
            Some(60_000)
        );
    }

    #[test]
    fn auto_arrange_puts_them_in_a_row() {
        let mut editor = editor();

        editor.auto_arrange();

        let screens = editor.screens();

        assert_eq!(screens.len(), 2);
        assert_eq!(screens[1].rect.x, screens[0].rect.right());
    }

    #[test]
    fn the_origin_display_carries_the_rest() {
        let mut editor = editor();

        assert_eq!(editor.origin(), Some("DP-1".to_owned()));
        assert!(editor.set_origin("HDMI-A-1"));
        assert_eq!(editor.origin(), Some("HDMI-A-1".to_owned()));
        assert_eq!(editor.screen("DP-1").unwrap().rect.x, -1920);
    }

    #[test]
    fn a_clean_reload_takes_the_compositor_report() {
        let mut editor = editor();
        let mut outputs = editor.outputs.clone();

        outputs[0].scale = 1.5;
        editor.reload(outputs);

        assert_eq!(editor.state("DP-1").unwrap().scale, 1.5);
        assert!(!editor.is_dirty());
    }

    #[test]
    fn a_dirty_reload_keeps_unsaved_edits() {
        let mut editor = editor();
        let mut outputs = editor.outputs.clone();

        editor.set_scale("DP-1", 1.25);
        outputs[0].scale = 1.5;
        editor.reload(outputs);

        assert_eq!(editor.state("DP-1").unwrap().scale, 1.25);
    }

    #[test]
    fn a_clean_reload_keeps_an_applied_on_demand_choice() {
        let mut editor = editor();

        editor.features.vrr_on_demand = true;
        editor.outputs[0].vrr = Vrr::On;
        editor.set_vrr("DP-1", Vrr::OnDemand);

        let layout = editor.layout();

        editor.save_applied(layout);
        editor.reload(editor.outputs.clone());

        assert_eq!(editor.state("DP-1").unwrap().vrr, Vrr::OnDemand);
    }

    #[test]
    fn the_mode_in_use_is_never_hidden() {
        let mut editor = editor();

        editor.outputs[0].modes.push(Mode::new(640, 480, 60_000));
        editor.set_mode("DP-1", Mode::new(640, 480, 60_000));

        assert!(
            editor
                .modes_for("DP-1")
                .iter()
                .any(|mode| mode.width == 640 && mode.height == 480),
            "the resolution in use must be in the list even when low modes are hidden"
        );
    }

    #[test]
    fn hidden_low_resolutions_come_back_with_show_all() {
        let mut editor = editor();

        editor.outputs[0].modes.push(Mode::new(640, 480, 60_000));

        let hidden = editor.modes_for("DP-1");

        assert!(hidden.iter().all(|mode| mode.width >= 1024));

        editor.show_all_modes = true;

        assert!(
            editor
                .modes_for("DP-1")
                .iter()
                .any(|mode| mode.width == 640)
        );
    }
}
