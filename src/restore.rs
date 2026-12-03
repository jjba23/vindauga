// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! Putting the kept arrangement back.
//!
//! A dock can enumerate after the graphical session is already up: the login
//! service runs, the compositor reports the internal panel, and only a moment
//! later do the dock's heads appear.  Restoring once, immediately, would then
//! find nothing it saved and leave the desk in the compositor's own layout.
//!
//! [`restore_saved`] therefore waits for every display the saved arrangement
//! turned on, retrying the compositor's output report for a bounded time.  If
//! they all arrive, the saved arrangement is applied.  If only some arrive,
//! those are restored and the others are reported.  If none arrive — or the
//! saved arrangement can no longer be applied — a preferred layout turns on
//! every connected display at the mode it asks for, so a login can never leave
//! a person with no usable screen.  That fallback is not a restore, and
//! [`Outcome::is_complete`] says so instead of pretending otherwise.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::backend::{Backend, planned_screens};
use crate::layout::{self, Screen};
use crate::model::{Layout, MIN_SCALE, Output, State, Transform, Vrr};

/// How long a restore waits for saved displays to enumerate.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// How often the output report is asked again while waiting.
pub const DEFAULT_INTERVAL: Duration = Duration::from_millis(250);

/// The bounds of the wait for saved displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wait {
    pub timeout: Duration,
    pub interval: Duration,
}

impl Wait {
    pub fn new(timeout: Duration, interval: Duration) -> Self {
        Self {
            timeout,
            interval: if interval.is_zero() {
                Duration::from_millis(1)
            } else {
                interval
            },
        }
    }
}

impl Default for Wait {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
            interval: DEFAULT_INTERVAL,
        }
    }
}

/// What a restore actually did.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Every display the saved layout turned on was connected.
    Complete { layout: Layout },
    /// Some of those displays were restored; the rest were not.
    Partial {
        layout: Layout,
        missing: Vec<String>,
    },
    /// No saved display was restored.  A preferred layout was applied instead.
    Fallback {
        layout: Layout,
        /// The displays the saved arrangement asked for.
        saved: Vec<String>,
        /// Whether they were absent, rather than present but unusable.
        absent: bool,
    },
}

impl Outcome {
    pub fn layout(&self) -> &Layout {
        match self {
            Outcome::Complete { layout }
            | Outcome::Partial { layout, .. }
            | Outcome::Fallback { layout, .. } => layout,
        }
    }

    /// Whether the saved arrangement was restored in full.
    pub fn is_complete(&self) -> bool {
        matches!(self, Outcome::Complete { .. })
    }

    /// Whether anything from the saved arrangement was restored at all.
    pub fn restored_anything(&self) -> bool {
        !matches!(self, Outcome::Fallback { .. })
    }

    /// The saved displays that were not restored, when some were missing.
    pub fn missing(&self) -> &[String] {
        match self {
            Outcome::Partial { missing, .. } => missing,
            _ => &[],
        }
    }
}

/// Restore a saved arrangement on the displays that are connected now.
///
/// `wait` is used only for a real restore; a dry run reports what one snapshot
/// would do without making a login wait for hardware it is only describing.
pub fn restore_saved(
    saved: &Layout,
    backend: &mut dyn Backend,
    wait: Option<Wait>,
    dry: bool,
) -> Result<Outcome, String> {
    let wanted = enabled_connectors(saved);
    let wait = if dry { None } else { wait };
    let deadline = wait.map(|wait| Instant::now() + wait.timeout);
    let interval = wait.map_or(Duration::ZERO, |wait| wait.interval);
    let mut outputs = None;
    let mut last_error = None;

    loop {
        match backend.outputs() {
            Ok(reported) => {
                let complete = wanted
                    .iter()
                    .all(|connector| reported.iter().any(|output| &output.connector == connector));

                outputs = Some(reported);

                if complete {
                    break;
                }
            }
            Err(error) => {
                last_error = Some(error.to_string());
            }
        }

        let Some(deadline) = deadline else {
            break;
        };

        let now = Instant::now();

        if now >= deadline {
            break;
        }

        std::thread::sleep(interval.min(deadline.saturating_duration_since(now)));
    }

    let outputs = outputs.ok_or_else(|| {
        format!(
            "could not read the displays: {}",
            last_error.unwrap_or_else(|| "the compositor did not answer".to_owned())
        )
    })?;
    let outcome = plan(saved, &outputs)?;

    if dry {
        return Ok(outcome);
    }

    if let Err(first) = backend.apply(outcome.layout()) {
        // The report and the apply are separate conversations with the
        // compositor, and a head can disappear between them.  One fresh look,
        // then the safe layout: a login must not be left with whatever a
        // half-applied or refused restore produced.
        let reported = backend.outputs().map_err(|error| {
            format!(
                "could not restore the arrangement: {first}; could not read the displays to \
                 recover: {error}"
            )
        })?;
        let absent = all_absent(&wanted, &reported);

        return preferred_outcome(backend, &reported, wanted, absent)
            .map_err(|error| format!("could not restore the arrangement: {first}; {error}"));
    }

    // A compositor commits against the heads it sees at commit time; the wlr
    // backend silently leaves out a connector that vanished after the report.
    // Verify instead of calling a display that is gone restored.  If the
    // compositor cannot answer again, the accepted apply is the best evidence
    // there is; a successful restore should not become a failure because its
    // verification was unavailable.
    if outcome.restored_anything() {
        match backend.outputs() {
            Ok(reported) => {
                let mut missing = outcome.missing().to_vec();

                for connector in &wanted {
                    // A connector that is still present but off was not
                    // restored either; the saved arrangement asked for it on.
                    let restored = reported
                        .iter()
                        .any(|output| &output.connector == connector && output.enabled);

                    if !restored && !missing.contains(connector) {
                        missing.push(connector.clone());
                    }
                }

                if missing.len() == wanted.len() {
                    let absent = all_absent(&wanted, &reported);

                    return preferred_outcome(backend, &reported, wanted, absent)
                        .map_err(|error| format!("could not restore the arrangement: {error}"));
                }

                if !missing.is_empty() {
                    return Ok(Outcome::Partial {
                        layout: outcome.layout().clone(),
                        missing,
                    });
                }
            }
            Err(error) => {
                // A partial restore already reports what it knows is missing;
                // a complete one must not claim a success it could not check.
                if outcome.is_complete() {
                    return Err(format!(
                        "the arrangement was applied, but its result could not be verified: \
                         {error}"
                    ));
                }
            }
        }
    }

    Ok(outcome)
}

fn all_absent(wanted: &[String], outputs: &[Output]) -> bool {
    !wanted
        .iter()
        .any(|connector| outputs.iter().any(|output| &output.connector == connector))
}

/// Apply the layout a session can always use, and report it as the fallback it
/// is.  The caller says whether the saved displays were absent or unusable.
fn preferred_outcome(
    backend: &mut dyn Backend,
    outputs: &[Output],
    saved: Vec<String>,
    absent: bool,
) -> Result<Outcome, String> {
    let layout = preferred_layout(outputs)?;

    backend
        .apply(&layout)
        .map_err(|error| format!("the preferred layout could not be applied: {error}"))?;

    Ok(Outcome::Fallback {
        layout,
        saved,
        absent,
    })
}

/// Work out what restoring `saved` on `outputs` means, without applying it.
///
/// This is where the important decisions live, so they can be checked without
/// a compositor: complete, partial, or a safe fallback.
pub fn plan(saved: &Layout, outputs: &[Output]) -> Result<Outcome, String> {
    if outputs.is_empty() {
        return Err("the compositor reports no displays".to_owned());
    }

    let wanted = enabled_connectors(saved);

    if wanted.is_empty() {
        // A hand-edited or damaged file can turn every display off.  There is
        // no saved display to wait for, so a safe preferred layout is the only
        // useful answer.
        return Ok(Outcome::Fallback {
            layout: preferred_layout(outputs)?,
            saved: wanted,
            absent: false,
        });
    }

    let connected: BTreeSet<&str> = outputs
        .iter()
        .map(|output| output.connector.as_str())
        .collect();
    let missing: Vec<String> = wanted
        .iter()
        .filter(|connector| !connected.contains(connector.as_str()))
        .cloned()
        .collect();

    if missing.len() == wanted.len() {
        return Ok(Outcome::Fallback {
            layout: preferred_layout(outputs)?,
            saved: wanted,
            absent: true,
        });
    }

    let mut layout = Layout::new();

    for output in outputs {
        let state = saved
            .get(&output.connector)
            .cloned()
            .unwrap_or_else(|| output.state());

        layout.insert(output.connector.clone(), state);
    }

    // A display the saved layout did not know about (a new internal panel, a
    // different dock port) keeps its current state, but is moved clear of the
    // restored arrangement if it would sit on top of it.
    place_unlisted(&mut layout, saved, outputs);

    if planned_screens(&layout, outputs).is_err() {
        // A saved mode the panel no longer offers, or a saved position that
        // now collides: refusing is not useful at login, so fall back.
        return Ok(Outcome::Fallback {
            layout: preferred_layout(outputs)?,
            saved: wanted,
            absent: false,
        });
    }

    if missing.is_empty() {
        Ok(Outcome::Complete { layout })
    } else {
        Ok(Outcome::Partial { layout, missing })
    }
}

fn enabled_connectors(saved: &Layout) -> Vec<String> {
    saved
        .iter()
        .filter(|(_, state)| state.enabled)
        .map(|(connector, _)| connector.clone())
        .collect()
}

/// Move displays the saved layout does not mention away from the saved ones.
fn place_unlisted(layout: &mut Layout, saved: &Layout, outputs: &[Output]) {
    let mut placed: Vec<Screen> = Vec::new();

    for output in outputs {
        if saved.get(&output.connector).is_none() {
            continue;
        }

        let Some(state) = layout.get(&output.connector) else {
            continue;
        };

        if !state.enabled {
            continue;
        }

        let (width, height) = state.logical_size();

        if width > 0 && height > 0 {
            placed.push(Screen::new(
                &output.connector,
                state.position.0,
                state.position.1,
                width,
                height,
            ));
        }
    }

    for output in outputs {
        if saved.get(&output.connector).is_some() {
            continue;
        }

        let Some(state) = layout.get(&output.connector).cloned() else {
            continue;
        };

        if !state.enabled {
            continue;
        }

        let (width, height) = state.logical_size();

        if width <= 0 || height <= 0 {
            continue;
        }

        let ((x, y), _guides) = layout::place(
            &placed,
            width,
            height,
            state.position.0,
            state.position.1,
            0,
            0,
        );

        if let Some(state) = layout.displays.get_mut(&output.connector) {
            state.position = (x, y);
        }

        placed.push(Screen::new(&output.connector, x, y, width, height));
    }
}

/// A layout that cannot leave the session without a screen: every connected
/// display that reports a usable mode is turned on at that mode, at scale 1,
/// upright, and in one row.
fn preferred_layout(outputs: &[Output]) -> Result<Layout, String> {
    let mut layout = Layout::new();
    let mut screens = Vec::new();

    for output in outputs {
        let state = match output.resolve_mode(None) {
            Some(mode) => State {
                enabled: true,
                mode: Some(mode),
                scale: 1.0,
                transform: Transform::Normal,
                position: (0, 0),
                vrr: Vrr::Off,
            },
            None => State {
                enabled: false,
                mode: output.current.clone(),
                scale: output.scale.clamp(MIN_SCALE, crate::model::MAX_SCALE),
                transform: output.transform,
                position: (0, 0),
                vrr: Vrr::Off,
            },
        };

        if state.enabled {
            let (width, height) = state.logical_size();

            if width > 0 && height > 0 {
                screens.push(Screen::new(&output.connector, 0, 0, width, height));
            }
        }

        layout.insert(output.connector.clone(), state);
    }

    if screens.is_empty() {
        return Err("none of the connected displays reports a usable mode".to_owned());
    }

    for (connector, (x, y)) in layout::auto_arrange(&screens) {
        if let Some(state) = layout.displays.get_mut(&connector) {
            state.position = (x, y);
        }
    }

    planned_screens(&layout, outputs)?;

    Ok(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendError, Features, Kind};
    use crate::model::Mode;

    fn output(connector: &str, width: u32, height: u32, x: i32) -> Output {
        let mode = Mode::preferred(width, height, 60_000);

        Output {
            connector: connector.to_owned(),
            description: String::new(),
            make: String::new(),
            model: String::new(),
            serial: None,
            physical_mm: None,
            modes: vec![mode.clone()],
            current: Some(mode),
            enabled: true,
            position: (x, 0),
            scale: 1.0,
            transform: Transform::Normal,
            vrr: Vrr::Off,
            vrr_supported: false,
        }
    }

    fn state(x: i32, width: u32, height: u32) -> State {
        State {
            enabled: true,
            mode: Some(Mode::preferred(width, height, 60_000)),
            scale: 1.0,
            transform: Transform::Normal,
            position: (x, 0),
            vrr: Vrr::Off,
        }
    }

    fn docked_layout() -> Layout {
        let mut layout = Layout::new();

        layout.insert("eDP-1", state(0, 1920, 1200));
        layout.insert("DP-1", state(1920, 2560, 1440));

        layout
    }

    /// A desk that is only the dock: the internal panel was turned off when it
    /// was saved, so no saved display is connected when the dock is away.
    fn dock_only_layout() -> Layout {
        let mut layout = Layout::new();

        layout.insert("DP-1", state(0, 2560, 1440));
        layout.insert("HDMI-A-1", state(2560, 1920, 1080));

        layout
    }

    fn plan_outcome(connectors: &[Output]) -> Outcome {
        plan(&docked_layout(), connectors).expect("a plan")
    }

    #[test]
    fn a_saved_dock_is_complete_when_every_head_is_connected() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];

        assert!(plan_outcome(&outputs).is_complete());
    }

    #[test]
    fn an_unconnected_dock_is_a_fallback_not_a_success() {
        let outcome = plan(&dock_only_layout(), &[output("eDP-1", 1920, 1200, 0)]).expect("a plan");

        assert!(!outcome.restored_anything());

        match &outcome {
            Outcome::Fallback { absent, saved, .. } => {
                assert!(*absent);
                assert_eq!(saved, &["DP-1".to_owned(), "HDMI-A-1".to_owned()]);
            }
            other => panic!("expected a fallback, got {other:?}"),
        }
    }

    #[test]
    fn a_partial_dock_reports_the_missing_head() {
        let outcome = plan_outcome(&[
            output("eDP-1", 1920, 1200, 0),
            output("HDMI-A-1", 1280, 720, 0),
        ]);

        assert!(matches!(outcome, Outcome::Partial { .. }));
        assert_eq!(outcome.missing(), ["DP-1"]);
    }

    #[test]
    fn an_unlisted_display_is_moved_clear_of_the_saved_arrangement() {
        let outcome = plan_outcome(&[
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
            output("HDMI-A-1", 1280, 720, 0),
        ]);
        let layout = outcome.layout();
        let hdmi = layout.get("HDMI-A-1").expect("the extra display");
        let screen = Screen::new("HDMI-A-1", hdmi.position.0, hdmi.position.1, 1280, 720);

        for connector in ["eDP-1", "DP-1"] {
            let state = layout.get(connector).expect("a saved display");
            let (width, height) = state.logical_size();
            let saved = Screen::new(connector, state.position.0, state.position.1, width, height);

            assert!(
                !screen.rect.intersects(saved.rect),
                "the extra display sits on {connector}"
            );
        }
    }

    struct FakeBackend {
        snapshots: Vec<Vec<Output>>,
        calls: usize,
        applies: usize,
        fail_first_apply: bool,
        fail_verification: bool,
        applied: Option<Layout>,
    }

    impl FakeBackend {
        fn new(snapshots: Vec<Vec<Output>>) -> Self {
            Self {
                snapshots,
                calls: 0,
                applies: 0,
                fail_first_apply: false,
                fail_verification: false,
                applied: None,
            }
        }

        fn applied(&self) -> &Layout {
            self.applied.as_ref().expect("the layout was applied")
        }
    }

    impl Backend for FakeBackend {
        fn kind(&self) -> Kind {
            Kind::Wlr
        }

        fn detail(&self) -> String {
            "fake".to_owned()
        }

        fn features(&self) -> Features {
            Features::default()
        }

        fn outputs(&mut self) -> Result<Vec<Output>, BackendError> {
            if self.fail_verification && self.applies > 0 {
                return Err(BackendError::Failed(
                    "the verification read was refused".to_owned(),
                ));
            }

            let index = self.calls.min(self.snapshots.len() - 1);

            self.calls += 1;

            Ok(self.snapshots[index].clone())
        }

        fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
            self.applies += 1;

            if self.fail_first_apply && self.applies == 1 {
                return Err(BackendError::Failed(
                    "the saved arrangement was refused".to_owned(),
                ));
            }

            self.applied = Some(layout.clone());

            Ok(())
        }
    }

    #[test]
    fn a_dock_that_enumerates_late_is_restored() {
        let internal = vec![output("eDP-1", 1920, 1200, 0)];
        let docked = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![
            internal.clone(),
            internal.clone(),
            internal.clone(),
            docked.clone(),
            docked,
        ]);
        let outcome = restore_saved(
            &docked_layout(),
            &mut backend,
            Some(Wait::new(Duration::from_secs(2), Duration::from_millis(5))),
            false,
        )
        .expect("the late dock is restored");

        assert!(
            outcome.is_complete(),
            "the dock was not restored: {outcome:?}"
        );
        assert!(
            backend.calls >= 4,
            "restore stopped before the dock appeared ({} reports)",
            backend.calls
        );

        let applied = backend.applied();
        let dock = applied.get("DP-1").expect("the dock output");

        assert!(dock.enabled);
        assert_eq!(dock.position, (1920, 0));
    }

    #[test]
    fn a_dock_that_never_appears_gets_a_preferred_layout_and_a_failure() {
        let internal = vec![output("eDP-1", 1920, 1200, 0)];
        let mut backend = FakeBackend::new(vec![internal.clone(), internal.clone(), internal]);
        let outcome = restore_saved(
            &dock_only_layout(),
            &mut backend,
            Some(Wait::new(
                Duration::from_millis(40),
                Duration::from_millis(5),
            )),
            false,
        )
        .expect("a fallback is still applied");

        assert!(!outcome.restored_anything());
        assert!(!outcome.is_complete());

        let applied = backend.applied();
        let internal = applied.get("eDP-1").expect("the internal panel");

        assert!(internal.enabled);
        assert_eq!(internal.position, (0, 0));
        assert!(applied.get("DP-1").is_none());
    }

    #[test]
    fn an_all_off_saved_layout_still_leaves_a_safe_screen() {
        let mut saved = docked_layout();

        for state in saved.displays.values_mut() {
            state.enabled = false;
        }

        let outcome = plan(&saved, &[output("eDP-1", 1920, 1200, 0)])
            .expect("a safe layout replaces an unusable saved one");

        assert!(!outcome.restored_anything());

        match &outcome {
            Outcome::Fallback { absent, saved, .. } => {
                assert!(!*absent);
                assert!(saved.is_empty());
            }
            other => panic!("expected a fallback, got {other:?}"),
        }

        assert!(outcome.layout().get("eDP-1").expect("the panel").enabled);
    }

    #[test]
    fn a_saved_head_that_vanishes_after_the_apply_is_reported_missing() {
        let docked = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let internal = vec![output("eDP-1", 1920, 1200, 0)];
        let mut backend = FakeBackend::new(vec![docked, internal]);
        let outcome = restore_saved(&docked_layout(), &mut backend, None, false)
            .expect("a partial restore is still a result");

        assert!(matches!(outcome, Outcome::Partial { .. }));
        assert_eq!(outcome.missing(), ["DP-1"]);
        assert!(
            backend.applied().get("DP-1").is_some(),
            "the vanished head was not part of the applied layout"
        );
    }

    #[test]
    fn a_saved_head_that_stays_off_after_the_apply_is_reported_missing() {
        let docked = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut dock = output("DP-1", 2560, 1440, 1920);

        dock.enabled = false;

        let after = vec![output("eDP-1", 1920, 1200, 0), dock];
        let mut backend = FakeBackend::new(vec![docked, after]);
        let outcome = restore_saved(&docked_layout(), &mut backend, None, false)
            .expect("a partial restore is still a result");

        assert!(matches!(outcome, Outcome::Partial { .. }));
        assert_eq!(outcome.missing(), ["DP-1"]);
    }

    #[test]
    fn a_dock_that_stays_off_after_the_apply_is_not_called_absent() {
        let docked = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut internal = output("eDP-1", 1920, 1200, 0);
        let mut dock = output("DP-1", 2560, 1440, 1920);

        internal.enabled = false;
        dock.enabled = false;

        let mut backend = FakeBackend::new(vec![docked, vec![internal, dock]]);
        let outcome = restore_saved(&docked_layout(), &mut backend, None, false)
            .expect("a safe layout is applied to what is left");

        match &outcome {
            Outcome::Fallback { absent, .. } => assert!(
                !*absent,
                "present displays that stayed off were called absent"
            ),
            other => panic!("expected a fallback, got {other:?}"),
        }
        assert_eq!(backend.applies, 2, "the safe layout was not applied");
    }

    #[test]
    fn a_restore_that_cannot_be_verified_is_not_reported_as_complete() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs]);

        backend.fail_verification = true;

        let error = restore_saved(&docked_layout(), &mut backend, None, false)
            .expect_err("an unverifiable restore is not a success");

        assert!(error.contains("could not be verified"), "{error}");
    }

    #[test]
    fn a_saved_dock_that_vanishes_after_the_apply_gets_a_safe_fallback() {
        let docked = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let other = vec![output("HDMI-A-1", 1280, 720, 0)];
        let mut backend = FakeBackend::new(vec![docked, other]);
        let outcome = restore_saved(&docked_layout(), &mut backend, None, false)
            .expect("a safe layout is applied to what is left");

        assert!(!outcome.restored_anything());
        assert_eq!(backend.applies, 2, "the safe layout was not applied");
        assert!(
            backend.applied().get("HDMI-A-1").is_some(),
            "the remaining display was not arranged"
        );
    }

    #[test]
    fn a_refused_saved_layout_falls_back_and_is_not_reported_as_restored() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs.clone(), outputs]);

        backend.fail_first_apply = true;

        let outcome = restore_saved(&docked_layout(), &mut backend, None, false)
            .expect("the preferred layout is applied after a refusal");

        assert!(!outcome.restored_anything());
        assert_eq!(
            backend.applies, 2,
            "the saved layout was not retried safely"
        );
        assert!(
            backend.applied().get("DP-1").is_some(),
            "the fallback did not arrange every connected display"
        );
    }

    #[test]
    fn a_disabled_saved_display_does_not_delay_the_restore() {
        let mut saved = docked_layout();

        saved.insert(
            "HDMI-A-1",
            State {
                enabled: false,
                ..state(4480, 1280, 720)
            },
        );

        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs]);
        let started = Instant::now();
        let outcome = restore_saved(
            &saved,
            &mut backend,
            Some(Wait::new(Duration::from_secs(2), Duration::from_millis(5))),
            false,
        )
        .expect("the connected displays are enough");

        assert!(outcome.is_complete());
        // One report plans the restore, the second verifies it afterwards.
        // Waiting would be hundreds of them.
        assert_eq!(backend.calls, 2, "restore waited for a display saved off");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "restore waited for a disabled display"
        );
        assert!(
            outcome.layout().get("HDMI-A-1").is_none(),
            "an absent display was written into the layout"
        );
    }
}
