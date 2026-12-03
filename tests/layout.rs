// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The arrangement arithmetic, as a session depends on it.

use vindauga::layout::{
    Fit, Rect, Screen, auto_arrange, auto_stack, bounds, move_origin, normalize, place, settle,
};

fn screen(name: &str, x: i32, y: i32, width: i32, height: i32) -> Screen {
    Screen::new(name, x, y, width, height)
}

fn main() {
    // The bounding box is the union, and normalising puts its corner at 0, 0.
    let mut screens = vec![
        screen("DP-1", 0, 0, 1920, 1080),
        screen("HDMI-A-1", 1920, -200, 2560, 1440),
    ];
    let box_ = bounds(&screens).expect("two screens have a box");

    assert_eq!(box_, Rect::new(0, -200, 4480, 1440));

    normalize(&mut screens);
    assert_eq!(screens[0].rect, Rect::new(0, 200, 1920, 1080));
    assert_eq!(screens[1].rect, Rect::new(1920, 0, 2560, 1440));

    // A drop just inside the right edge latches onto it, and the guide is the
    // edge that was latched onto.
    let others = vec![screen("left", 0, 0, 1920, 1080)];
    let ((x, y), guides) = place(&others, 1920, 1080, 1914, 2, 10, 0);

    assert_eq!((x, y), (1920, 0));
    assert_eq!(guides.vertical, vec![1920]);

    // A drop that would cover another display is pushed clear of it.
    let ((x, y), _) = place(&others, 1920, 1080, 100, 0, 0, 0);
    let placed = Rect::new(x, y, 1920, 1080);

    assert!(
        !placed.intersects(others[0].rect),
        "a drop on top of another display must not stay there"
    );

    // Grid snapping is the fallback when no edge is near.
    let (x, y, _) = vindauga::layout::snap(13, 27, 100, 100, &[], 0, 8);

    assert_eq!((x, y), (16, 24));

    // Row and column arrangements neither overlap nor leave a gap.
    let screens = vec![
        screen("a", 0, 0, 1920, 1080),
        screen("b", 1920, 0, 1280, 720),
        screen("c", 3200, 0, 2560, 1440),
    ];
    let row = auto_arrange(&screens);

    assert_eq!(row[0], ("a".to_owned(), (0, 0)));
    assert_eq!(row[1], ("b".to_owned(), (1920, 0)));
    assert_eq!(row[2], ("c".to_owned(), (3200, 0)));

    let column = auto_stack(&screens);

    assert_eq!(column[0], ("a".to_owned(), (0, 0)));
    assert_eq!(column[1], ("b".to_owned(), (0, 1080)));
    assert_eq!(column[2], ("c".to_owned(), (0, 1800)));

    // Making a display the origin carries the rest with it.
    let mut screens = vec![
        screen("a", 0, 0, 1920, 1080),
        screen("b", 1920, 0, 1280, 720),
    ];

    assert!(move_origin(&mut screens, "b"));
    assert_eq!(screens[1].rect.x, 0);
    assert_eq!(screens[0].rect.x, -1920);
    assert!(
        !move_origin(&mut screens, "b"),
        "it is already at the origin"
    );
    assert!(!move_origin(&mut screens, "absent"));

    // The canvas fits a layout and can map a pointer back into it; the round
    // trip is what makes a drag land where it was dropped.
    let fit = Fit::compute(Rect::new(0, 0, 4480, 1440), 600.0, 300.0, 20.0);
    let (widget_x, widget_y) = fit.to_widget(1000.0, 500.0);
    let (logical_x, logical_y) = fit.to_logical(widget_x, widget_y);

    assert!((logical_x - 1000.0).abs() < 0.001);
    assert!((logical_y - 500.0).abs() < 0.001);
    assert_eq!(
        fit.rect(Rect::new(0, 0, 100, 100)).width,
        (100.0 * fit.scale).round() as i32
    );

    assert_eq!(settle(0, 0, 100, 100, &[]), (0, 0));

    eprintln!("layout: every check passed");
}
