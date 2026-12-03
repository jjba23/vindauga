// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The window, and the pieces it is built from.

pub mod arrangement;
pub mod cards;
pub mod style;

mod window;

pub use window::{StartupNotice, run, run_unavailable};

#[cfg(feature = "ui-tests")]
pub use window::test_support;
