// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The settings language, evaluated for real.
//!
//! This is a Guile program reading Guile; a mock would test the mock.  The
//! binary has its own `main` rather than libtest's worker threads because Guile
//! is thread-affine, and the assertions run on the thread that initialized it.

use std::path::Path;

use vindauga::model::{Layout, Output, State};
use vindauga::settings::{self, Config};
use vindauga::{Mode, ModeChoice, Theme, Transform, Vrr};

fn write(path: &Path, text: &str) {
    std::fs::write(path, text).expect("write the settings file");
}

fn main() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("settings.scm");

    write(
        &path,
        r#"(use-modules (vindauga config))

(vindauga!
 #:theme 'dark
 #:accent "green"
 #:snap? #f
 #:grid 16
 #:confirm-seconds 30
 #:show-all-modes? #t
 #:identify-seconds 5
 #:default-profile "desk"
 #:profiles
 (list
  (profile "desk"
   #:disable-others? #t
   (output "DP-1"
    #:enabled? #t
    #:mode "2560x1440@165"
    #:scale 1.25
    #:transform '90
    #:position '(0 . 0)
    #:vrr 'on-demand
    #:required? #t)
   (output "eDP-1" #:enabled? #f))

  (profile "travel"
   (output "eDP-1" #:enabled? #t #:mode 'auto #:scale 1.5))))
"#,
    );

    let config = Config::open().expect("Guile starts with the settings module on its path");
    let settings = config.read(&path).expect("the settings file is read");

    assert_eq!(settings.theme, Theme::Dark);
    assert_eq!(settings.accent, "#30d158");
    assert!(!settings.snap);
    assert_eq!(settings.grid, 16);
    assert_eq!(settings.confirm_seconds, 30);
    assert!(settings.show_all_modes);
    assert_eq!(settings.identify_seconds, 5);
    assert_eq!(settings.default_profile.as_deref(), Some("desk"));
    assert_eq!(settings.profiles.len(), 2);

    let desk = settings.profile("desk").expect("the desk profile");
    let first = &desk.displays[0];

    assert!(desk.disable_others);
    assert_eq!(first.connector, "DP-1");
    assert_eq!(first.scale, Some(1.25));
    assert_eq!(first.transform, Some(Transform::Rotate90));
    assert_eq!(first.position, Some((0, 0)));
    assert_eq!(first.vrr, Some(Vrr::OnDemand));
    assert!(first.required);
    assert_eq!(
        first.mode,
        Some(ModeChoice::Fixed(vindauga::Mode::new(2560, 1440, 165_000)))
    );

    let travel = settings.profile("travel").expect("the travel profile");

    assert_eq!(travel.displays[0].mode, Some(ModeChoice::Auto));
    assert!(!travel.displays[0].required);

    // A profile copied out of the window is a profile the settings file can
    // read again; the round trip is the whole promise of "Copy as Scheme".
    let copied = settings::profile_as_scheme(desk);
    let round_trip = directory.path().join("round-trip.scm");

    write(
        &round_trip,
        &format!("(use-modules (vindauga config))\n(vindauga! #:profiles (list {copied}))\n"),
    );

    let again = config
        .read(&round_trip)
        .expect("the copied profile is valid Scheme");
    let copied_desk = again
        .profile("desk")
        .expect("the copied profile keeps its name");

    assert_eq!(copied_desk, desk);

    // A typo is reported with the file that made it, not silently defaulted.
    let broken = directory.path().join("broken.scm");

    write(
        &broken,
        "(use-modules (vindauga config))\n(vindauga! #:theme 'darkk)\n",
    );
    assert!(
        config.read(&broken).is_err(),
        "a bad theme name is an error"
    );

    let broken_mode = directory.path().join("broken-mode.scm");

    write(
        &broken_mode,
        "(use-modules (vindauga config))\n\
         (vindauga! #:profiles (list (profile \"bad\" (output \"DP-1\" #:mode \"-1x-1\"))))\n",
    );
    assert!(
        config.read(&broken_mode).is_err(),
        "a negative resolution is an error, not a preferred mode"
    );

    // A missing settings file is a working, default studio.
    assert_eq!(
        config
            .read_optional(&directory.path().join("absent.scm"))
            .expect("an absent file is not an error"),
        vindauga::Settings::default()
    );

    // A value the installed language does not know is ignored, not fatal.
    let unknown = directory.path().join("unknown.scm");

    write(
        &unknown,
        "(use-modules (vindauga config))\n(vindauga! #:future-key 42 #:grid 24)\n",
    );

    let settings = config.read(&unknown).expect("unknown keys are ignored");

    assert_eq!(settings.grid, 24);

    // `dump` writes a profile the settings file can read back.  This is the
    // other half of the round trip: a layout out of the editor, through
    // Scheme, and into a profile again.
    let output = Output {
        connector: "DP-1".to_owned(),
        description: "Dell U2720Q".to_owned(),
        make: "Dell Inc.".to_owned(),
        model: "DELL U2720Q".to_owned(),
        serial: Some("ABC123".to_owned()),
        physical_mm: Some((600, 340)),
        modes: vec![Mode::new(2560, 1440, 165_000)],
        current: Some(Mode::new(2560, 1440, 165_000)),
        enabled: true,
        position: (0, 0),
        scale: 1.25,
        transform: Transform::Rotate90,
        vrr: Vrr::OnDemand,
        vrr_supported: true,
    };
    let mut layout = Layout::new();

    layout.insert(
        "DP-1",
        State {
            enabled: true,
            mode: Some(Mode::new(2560, 1440, 165_000)),
            scale: 1.25,
            transform: Transform::Rotate90,
            position: (0, 0),
            vrr: Vrr::OnDemand,
        },
    );

    let dumped = settings::layout_as_profile(&layout, std::slice::from_ref(&output), "dumped");
    let dumped_file = directory.path().join("dumped.scm");

    write(
        &dumped_file,
        &format!("(use-modules (vindauga config))\n(vindauga! #:profiles (list {dumped}))\n"),
    );

    let dump_settings = config
        .read(&dumped_file)
        .expect("the dumped profile is valid Scheme");
    let dumped_profile = dump_settings
        .profile("dumped")
        .expect("the dumped profile keeps its name");

    assert_eq!(dumped_profile.displays.len(), 1);
    assert_eq!(dumped_profile.displays[0].connector, "DP-1");
    assert_eq!(dumped_profile.displays[0].scale, Some(1.25));
    assert_eq!(
        dumped_profile.displays[0].transform,
        Some(Transform::Rotate90)
    );
    assert_eq!(dumped_profile.displays[0].vrr, Some(Vrr::OnDemand));
    assert_eq!(
        dumped_profile.displays[0].mode,
        Some(ModeChoice::Fixed(Mode::new(2560, 1440, 165_000)))
    );

    eprintln!("config: every check passed");
}
