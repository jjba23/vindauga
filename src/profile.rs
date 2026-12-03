// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! What a profile would do before it does it.
//!
//! A profile is a named arrangement that can own the whole desk.  That is
//! useful for a dock and dangerous without one: if a rule the profile needs is
//! missing while `disable_others` is on, applying it would turn off the
//! displays that are still there.  [`preflight`] resolves the profile against
//! the outputs that are connected now, marks the rules that are not connected
//! as required or optional, validates the result, and records every change a
//! person would see.
//!
//! [`apply_plan`] is the only executor.  It takes a fresh snapshot of the
//! arrangement, applies the plan, and puts that snapshot back when the
//! compositor fails partway through or a required display disappears during
//! the apply.  The result says whether the rollback itself succeeded, so a
//! caller never has to guess what is on screen.

use std::collections::BTreeSet;

use crate::Profile;
use crate::backend::{Backend, planned_screens};
use crate::model::{Layout, Mode, Output, State, same_arrangement, same_state};

/// One connected display whose state the profile changes.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputChange {
    pub connector: String,
    pub before: State,
    pub after: State,
}

impl OutputChange {
    /// The individual changes, in the order a person reads them.
    pub fn details(&self) -> Vec<String> {
        let mut details = Vec::new();

        if self.before.enabled != self.after.enabled {
            details.push(if self.after.enabled {
                "turn on".to_owned()
            } else {
                "turn off".to_owned()
            });
        }

        if self.before.mode != self.after.mode {
            let before = mode_label(self.before.mode.as_ref());
            let after = mode_label(self.after.mode.as_ref());

            if before != after {
                details.push(format!("mode {before} → {after}"));
            }
        }

        if self.before.scale != self.after.scale {
            details.push(format!(
                "scale {} → {}",
                decimal(self.before.scale),
                decimal(self.after.scale)
            ));
        }

        if self.before.transform != self.after.transform {
            details.push(format!(
                "transform {} → {}",
                self.before.transform.label(),
                self.after.transform.label()
            ));
        }

        if self.before.position != self.after.position {
            details.push(format!(
                "position {}, {} → {}, {}",
                self.before.position.0,
                self.before.position.1,
                self.after.position.0,
                self.after.position.1
            ));
        }

        if self.before.vrr != self.after.vrr {
            details.push(format!(
                "VRR {} → {}",
                self.before.vrr.label(),
                self.after.vrr.label()
            ));
        }

        details
    }

    /// The changes as one line, for a preflight list.
    pub fn summary(&self) -> String {
        let details = self.details();

        if details.is_empty() {
            "no visible change".to_owned()
        } else {
            details.join("; ")
        }
    }
}

/// The result of resolving a profile before it is applied.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfilePlan {
    /// The arrangement the preflight was computed against.
    pub before: Layout,
    /// The full layout the compositor would receive.
    pub layout: Layout,
    pub changes: Vec<OutputChange>,
    /// Every connector marked `#:required? #t`.
    pub required: Vec<String>,
    /// Required connectors that are not connected now.
    pub missing_required: Vec<String>,
    /// Optional connectors that are not connected now.
    pub missing_optional: Vec<String>,
    /// Why this profile must not be applied.  `None` means it is ready.
    pub blocked: Option<String>,
}

impl ProfilePlan {
    /// The preflight as lines for a terminal or a dialog.
    pub fn report_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .changes
            .iter()
            .map(|change| format!("{}: {}", change.connector, change.summary()))
            .collect();

        if lines.is_empty() {
            lines.push("no display settings change".to_owned());
        }

        if !self.missing_required.is_empty() {
            lines.push(format!(
                "required, not connected: {}",
                self.missing_required.join(", ")
            ));
        }

        if !self.missing_optional.is_empty() {
            lines.push(format!(
                "optional, not connected: {}",
                self.missing_optional.join(", ")
            ));
        }

        lines
    }
}

/// Resolve `profile` against the outputs connected now without changing
/// anything.
pub fn preflight(profile: &Profile, outputs: &[Output]) -> ProfilePlan {
    let before = Layout::from_outputs(outputs);
    let (layout, _missing) = profile.resolve(outputs);
    let connected: BTreeSet<&str> = outputs
        .iter()
        .map(|output| output.connector.as_str())
        .collect();
    let mut required = Vec::new();
    let mut missing_required = Vec::new();
    let mut missing_optional = Vec::new();

    for rule in &profile.displays {
        if rule.required {
            required.push(rule.connector.clone());
        }

        if !connected.contains(rule.connector.as_str()) {
            if rule.required {
                missing_required.push(rule.connector.clone());
            } else {
                missing_optional.push(rule.connector.clone());
            }
        }
    }

    let changes: Vec<OutputChange> = outputs
        .iter()
        .filter_map(|output| {
            let before = before.get(&output.connector)?.clone();
            let after = layout.get(&output.connector)?.clone();
            let change = OutputChange {
                connector: output.connector.clone(),
                before,
                after,
            };

            (!change.details().is_empty()).then_some(change)
        })
        .collect();

    let mut reasons = Vec::new();

    if !missing_required.is_empty() {
        let names = missing_required.join(", ");
        let (noun, verb) = if missing_required.len() == 1 {
            ("display", "is")
        } else {
            ("displays", "are")
        };
        let mut reason = format!("required {noun} {names} {verb} not connected");

        if profile.disable_others {
            reason.push_str(
                "; this profile owns the desk, so applying it could turn off the displays it \
                 cannot restore",
            );
        }

        reasons.push(reason);
        reasons.push("Connect the display, or remove #:required? #t from its rule".to_owned());
    }

    if let Err(error) = planned_screens(&layout, outputs) {
        reasons.push(format!("The arrangement would not be usable: {error}"));
    }

    let blocked = (!reasons.is_empty()).then(|| {
        let mut text = reasons.join(". ");

        text.push('.');

        text
    });

    ProfilePlan {
        before,
        layout,
        changes,
        required,
        missing_required,
        missing_optional,
        blocked,
    }
}

/// The arrangement at the moment the profile was applied, kept for rollback
/// and for the window's Revert.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    pub before: Layout,
}

/// What happened to the previous arrangement after a failed apply.
#[derive(Clone, Debug, PartialEq)]
pub enum Rollback {
    Restored,
    /// The compositor accepted the rollback, but the displays could not be
    /// read back to verify it.
    Unverified(String),
    /// The compositor accepted the rollback, but the read-back state still
    /// differs from the snapshot.
    Mismatch,
    Failed(String),
}

/// A profile that was not applied, or was applied and then failed.
#[derive(Clone, Debug, PartialEq)]
pub enum ApplyFailure {
    /// Nothing reached the compositor.
    Refused(String),
    /// The compositor failed after it may have changed some displays.
    Failed {
        error: String,
        rollback: Rollback,
        /// The arrangement the rollback tried to restore.
        before: Layout,
    },
}

impl ApplyFailure {
    /// One sentence for a banner or a command line.
    pub fn message(&self) -> String {
        match self {
            ApplyFailure::Refused(reason) => reason.clone(),
            ApplyFailure::Failed {
                error,
                rollback: Rollback::Restored,
                ..
            } => format!("{error}; the previous arrangement was restored"),
            ApplyFailure::Failed {
                error,
                rollback: Rollback::Unverified(reason),
                ..
            } => format!("{error}; the rollback was accepted but could not be verified: {reason}"),
            ApplyFailure::Failed {
                error,
                rollback: Rollback::Mismatch,
                ..
            } => format!(
                "{error}; the rollback was accepted but the displays do not match the previous \
                 arrangement"
            ),
            ApplyFailure::Failed {
                error,
                rollback: Rollback::Failed(rollback),
                ..
            } => format!("{error}; the previous arrangement could not be restored: {rollback}"),
        }
    }
}

/// Apply a preflight, rolling back to the arrangement that was on screen when
/// the compositor fails.
///
/// The required rules are checked once more immediately before the apply: a
/// dock can disappear while a confirmation dialog is open, and wlr silently
/// ignores a connector it no longer has.  The check happens again after the
/// apply for the same reason.
pub fn apply_plan(backend: &mut dyn Backend, plan: &ProfilePlan) -> Result<Applied, ApplyFailure> {
    if let Some(reason) = &plan.blocked {
        return Err(ApplyFailure::Refused(reason.clone()));
    }

    let outputs = backend.outputs().map_err(|error| {
        ApplyFailure::Refused(format!(
            "could not read the displays before applying: {error}"
        ))
    })?;
    let missing = missing_required(&plan.required, &outputs);

    if !missing.is_empty() {
        let names = missing.join(", ");
        let subject = if missing.len() == 1 {
            format!("required display {names} is")
        } else {
            format!("required displays {names} are")
        };

        return Err(ApplyFailure::Refused(format!(
            "{subject} no longer connected; nothing was applied"
        )));
    }

    let before = Layout::from_outputs(&outputs);

    if !same_arrangement(&plan.before, &before) {
        return Err(ApplyFailure::Refused(
            "the arrangement changed since the preflight; apply again to review the new \
             arrangement"
                .to_owned(),
        ));
    }
    let mut failure = match backend.apply(&plan.layout) {
        Ok(()) => None,
        Err(error) => Some(error.to_string()),
    };

    if failure.is_none() && !plan.required.is_empty() {
        match backend.outputs() {
            Ok(reported) => {
                let missing = missing_required(&plan.required, &reported);

                if !missing.is_empty() {
                    failure = Some(format!(
                        "required {} {} disappeared while applying",
                        if missing.len() == 1 {
                            "display"
                        } else {
                            "displays"
                        },
                        missing.join(", ")
                    ));
                }
            }
            Err(error) => {
                failure = Some(format!(
                    "the required displays could not be verified after applying: {error}"
                ));
            }
        }
    }

    let Some(error) = failure else {
        return Ok(Applied { before });
    };
    // A display may have disappeared during the apply.  Roll back only the
    // heads that are still connected; niri refuses a layout that names an
    // output it cannot find.
    let rollback = match backend.outputs() {
        Err(error) => Rollback::Unverified(error.to_string()),
        Ok(outputs) => {
            let present = before.present(&outputs);

            if present.is_empty() {
                Rollback::Failed(
                    "none of the displays from the previous arrangement is connected".to_owned(),
                )
            } else {
                match backend.apply(&present) {
                    Ok(()) => match backend.outputs() {
                        Ok(reported) if present_restored(&present, &reported) => Rollback::Restored,
                        Ok(_) => Rollback::Mismatch,
                        Err(error) => Rollback::Unverified(error.to_string()),
                    },
                    Err(rollback) => Rollback::Failed(rollback.to_string()),
                }
            }
        }
    };

    Err(ApplyFailure::Failed {
        error,
        rollback,
        before,
    })
}

fn missing_required(required: &[String], outputs: &[Output]) -> Vec<String> {
    required
        .iter()
        .filter(|connector| !outputs.iter().any(|output| &output.connector == *connector))
        .cloned()
        .collect()
}

fn present_restored(layout: &Layout, reported: &[Output]) -> bool {
    layout.iter().count() > 0
        && layout.iter().all(|(connector, state)| {
            reported
                .iter()
                .find(|output| &output.connector == connector)
                .is_some_and(|current| same_state(state, &current.state()))
        })
}

fn mode_label(mode: Option<&Mode>) -> String {
    mode.map(Mode::describe)
        .unwrap_or_else(|| "preferred".to_owned())
}

fn decimal(value: f64) -> String {
    let mut text = format!("{value:.2}");

    while text.ends_with('0') {
        text.pop();
    }

    if text.ends_with('.') {
        text.pop();
    }

    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendError, Features, Kind};
    use crate::model::{Mode, Transform, Vrr};
    use crate::{DisplayRule, ModeChoice, Profile};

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

    fn rule(connector: &str, enabled: bool, required: bool) -> DisplayRule {
        DisplayRule {
            connector: connector.to_owned(),
            enabled: Some(enabled),
            mode: Some(ModeChoice::Auto),
            scale: None,
            transform: None,
            position: None,
            vrr: None,
            required,
        }
    }

    fn dock(disable_others: bool) -> Profile {
        Profile {
            name: "desk".to_owned(),
            disable_others,
            displays: vec![rule("DP-1", true, true), rule("eDP-1", false, false)],
        }
    }

    fn dock_with_optional(disable_others: bool) -> Profile {
        Profile {
            name: "desk".to_owned(),
            disable_others,
            displays: vec![rule("DP-1", true, false), rule("eDP-1", true, false)],
        }
    }

    #[test]
    fn a_missing_required_dock_blocks_an_owning_profile() {
        let plan = preflight(&dock(true), &[output("eDP-1", 1920, 1200, 0)]);

        assert!(plan.blocked.is_some());
        assert_eq!(plan.missing_required, ["DP-1"]);
        assert_eq!(plan.missing_optional, Vec::<String>::new());
        assert!(plan.blocked.as_deref().unwrap().contains("owns the desk"));
        assert!(plan.blocked.as_deref().unwrap().contains("required"));
    }

    #[test]
    fn a_missing_optional_output_does_not_block() {
        let plan = preflight(&dock_with_optional(true), &[output("eDP-1", 1920, 1200, 0)]);

        assert!(plan.blocked.is_none());
        assert_eq!(plan.missing_optional, ["DP-1"]);
        assert!(plan.missing_required.is_empty());
    }

    #[test]
    fn a_missing_required_output_blocks_even_without_disable_others() {
        let plan = preflight(&dock(false), &[output("eDP-1", 1920, 1200, 0)]);
        let reason = plan.blocked.as_deref().expect("the plan is blocked");

        assert_eq!(plan.missing_required, ["DP-1"]);
        assert!(reason.contains("required display DP-1 is not connected"));
        assert!(!reason.contains("owns the desk"));
    }

    #[test]
    fn a_required_miss_is_reported_with_an_optional_miss() {
        let mut profile = dock(true);

        profile.displays.push(rule("HDMI-A-1", true, false));

        let plan = preflight(&profile, &[output("eDP-1", 1920, 1200, 0)]);

        assert_eq!(plan.missing_required, ["DP-1"]);
        assert_eq!(plan.missing_optional, ["HDMI-A-1"]);
        assert!(plan.blocked.is_some());
    }

    #[test]
    fn a_preflight_lists_the_changes_it_would_make() {
        let mut profile = dock(true);

        profile.displays[0].scale = Some(2.0);
        profile.displays[0].position = Some((0, 0));

        let plan = preflight(
            &profile,
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );
        let summaries: Vec<&str> = plan
            .changes
            .iter()
            .map(|change| change.connector.as_str())
            .collect();

        assert!(summaries.contains(&"eDP-1"));
        assert!(summaries.contains(&"DP-1"));
        assert!(plan.changes.iter().any(|change| {
            change.connector == "eDP-1" && change.summary().contains("turn off")
        }));
        assert!(plan.changes.iter().any(|change| {
            change.connector == "DP-1"
                && change.summary().contains("scale 1 → 2")
                && change.summary().contains("position 1920, 0 → 0, 0")
        }));
        assert!(
            plan.report_lines()
                .iter()
                .any(|line| line.starts_with("DP-1:"))
        );
    }

    #[test]
    fn a_missing_required_output_is_refused_before_the_backend() {
        let mut backend = FakeBackend::new(vec![vec![output("eDP-1", 1920, 1200, 0)]]);
        let plan = preflight(&dock(true), &[output("eDP-1", 1920, 1200, 0)]);
        let failure = apply_plan(&mut backend, &plan).expect_err("the plan is blocked");

        assert!(matches!(failure, ApplyFailure::Refused(_)));
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn a_required_output_that_disappears_before_the_apply_is_refused() {
        let plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );
        let mut backend = FakeBackend::new(vec![vec![output("eDP-1", 1920, 1200, 0)]]);
        let failure = apply_plan(&mut backend, &plan).expect_err("the dock is gone");

        match failure {
            ApplyFailure::Refused(reason) => {
                assert!(reason.contains("required display DP-1 is no longer connected"))
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn a_plan_is_refused_when_a_display_changes_before_the_apply() {
        let plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );
        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 1280, 720, 1920),
        ]]);
        let failure = apply_plan(&mut backend, &plan).expect_err("a display changed");

        assert!(matches!(failure, ApplyFailure::Refused(_)));
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn a_plan_is_refused_when_the_connected_displays_change() {
        let plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );
        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
            output("HDMI-A-1", 1920, 1080, 4480),
        ]]);
        let failure = apply_plan(&mut backend, &plan).expect_err("a display was added");

        assert!(matches!(failure, ApplyFailure::Refused(_)));
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn a_failed_apply_restores_the_previous_arrangement() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs]);
        let mut plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );

        plan.blocked = None;
        backend.fail_applies = 1;

        let failure = apply_plan(&mut backend, &plan).expect_err("the apply is refused");

        match failure {
            ApplyFailure::Failed {
                rollback: Rollback::Restored,
                before,
                ..
            } => {
                assert!(before.get("eDP-1").unwrap().enabled);
                assert!(before.get("DP-1").unwrap().enabled);
            }
            other => panic!("expected a restored rollback, got {other:?}"),
        }
        assert_eq!(backend.applies.len(), 2);
        assert_eq!(backend.applies[1], backend.before);
    }

    #[test]
    fn a_failed_rollback_is_reported() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs]);
        let mut plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );

        plan.blocked = None;
        backend.fail_applies = 2;

        let failure = apply_plan(&mut backend, &plan).expect_err("both applies fail");

        match failure {
            ApplyFailure::Failed {
                rollback: Rollback::Failed(rollback),
                ..
            } => assert!(rollback.contains("the compositor refused")),
            other => panic!("expected a failed rollback, got {other:?}"),
        }
        assert_eq!(backend.applies.len(), 2);
    }

    #[test]
    fn a_rollback_that_does_not_restore_the_snapshot_is_reported() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let changed = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 1280, 720, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), changed]);
        let mut plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );

        plan.blocked = None;
        backend.fail_applies = 1;

        let failure = apply_plan(&mut backend, &plan).expect_err("the apply is refused");

        assert!(matches!(
            failure,
            ApplyFailure::Failed {
                rollback: Rollback::Mismatch,
                ..
            }
        ));
    }

    #[test]
    fn a_post_apply_read_failure_rolls_back() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs]);
        let plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );

        backend.fail_outputs_call = 2;

        let failure = apply_plan(&mut backend, &plan).expect_err("verification is unavailable");

        match failure {
            ApplyFailure::Failed {
                error,
                rollback: Rollback::Restored,
                ..
            } => assert!(error.contains("could not be verified after applying")),
            other => panic!("expected a restored rollback, got {other:?}"),
        }
        assert_eq!(backend.applies.len(), 2);
    }

    #[test]
    fn a_rollback_read_failure_is_unverified() {
        let outputs = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let mut backend = FakeBackend::new(vec![outputs.clone(), outputs]);
        let mut plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );

        plan.blocked = None;
        backend.fail_applies = 1;
        backend.fail_outputs_call = 2;

        let failure = apply_plan(&mut backend, &plan).expect_err("the rollback is unverified");

        assert!(matches!(
            failure,
            ApplyFailure::Failed {
                rollback: Rollback::Unverified(_),
                ..
            }
        ));
    }

    #[test]
    fn a_required_output_that_disappears_during_the_apply_is_rolled_back() {
        let with_dock = vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ];
        let without_dock = vec![output("eDP-1", 1920, 1200, 0)];
        let mut backend = FakeBackend::new(vec![with_dock.clone(), without_dock]);
        let plan = preflight(
            &dock(true),
            &[
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        );
        let failure = apply_plan(&mut backend, &plan).expect_err("the dock vanished");

        assert!(matches!(
            failure,
            ApplyFailure::Failed {
                rollback: Rollback::Restored,
                ..
            }
        ));
        assert_eq!(backend.applies.len(), 2);
    }

    struct FakeBackend {
        snapshots: Vec<Vec<Output>>,
        calls: usize,
        applies: Vec<Layout>,
        fail_applies: usize,
        fail_outputs_call: usize,
        before: Layout,
    }

    impl FakeBackend {
        fn new(snapshots: Vec<Vec<Output>>) -> Self {
            let before = snapshots
                .first()
                .map(|outputs| Layout::from_outputs(outputs))
                .unwrap_or_default();

            Self {
                snapshots,
                calls: 0,
                applies: Vec::new(),
                fail_applies: 0,
                fail_outputs_call: 0,
                before,
            }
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
            self.calls += 1;

            if self.calls == self.fail_outputs_call {
                return Err(BackendError::Failed("the read-back failed".to_owned()));
            }

            let index = (self.calls - 1).min(self.snapshots.len().saturating_sub(1));

            Ok(self.snapshots[index].clone())
        }

        fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
            self.applies.push(layout.clone());

            if self.applies.len() <= self.fail_applies {
                return Err(BackendError::Failed("the compositor refused".to_owned()));
            }

            Ok(())
        }
    }
}
