// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The palette and the stylesheet.
//!
//! The window is drawn by GTK, so its look is one CSS provider built from a
//! [`Palette`]: a dark and a light set of surfaces, and the accent a settings
//! file chooses.  The arrangement canvas reads the same palette from Rust,
//! because it paints itself with Cairo and the two must not drift apart.

use crate::{Theme, normalize_colour};

/// One resolved appearance.
#[derive(Clone, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg: &'static str,
    pub surface: &'static str,
    pub surface2: &'static str,
    pub border: &'static str,
    pub text: &'static str,
    pub muted: &'static str,
    pub canvas: &'static str,
    pub grid: &'static str,
    pub hover: &'static str,
    pub chip: &'static str,
    pub accent: String,
    pub accent_rgb: (f64, f64, f64),
}

/// Resolve a theme against the desktop's own preference.
pub fn palette(theme: Theme, accent: &str) -> Palette {
    let dark = match theme {
        Theme::Dark => true,
        Theme::Light => false,
        Theme::Auto => desktop_is_dark(),
    };
    let accent = normalize_colour(accent).unwrap_or_else(|| crate::DEFAULT_ACCENT.to_owned());
    let accent_rgb = hex_rgb(&accent).unwrap_or((0.48, 0.64, 0.97));

    if dark {
        Palette {
            dark,
            bg: "#0b0e15",
            surface: "#121722",
            surface2: "#19212e",
            border: "#26303f",
            text: "#eef2fa",
            muted: "#98a5bb",
            canvas: "#090c12",
            grid: "#202a39",
            hover: "rgba(255, 255, 255, 0.045)",
            chip: "rgba(255, 255, 255, 0.06)",
            accent,
            accent_rgb,
        }
    } else {
        Palette {
            dark,
            bg: "#eef1f8",
            surface: "#ffffff",
            surface2: "#f2f5fb",
            border: "#dbe2ee",
            text: "#18202f",
            muted: "#5f6c82",
            canvas: "#e7ecf5",
            grid: "#d2dae9",
            hover: "rgba(15, 23, 42, 0.04)",
            chip: "rgba(15, 23, 42, 0.05)",
            accent,
            accent_rgb,
        }
    }
}

fn desktop_is_dark() -> bool {
    // `vindauga identify` resolves its palette before GTK has been started, and
    // asking for GTK's settings there is a hard failure.  The environment still
    // answers, and the dark palette is the considered fallback.
    if gtk::is_initialized()
        && let Some(settings) = gtk::Settings::default()
        && settings.is_gtk_application_prefer_dark_theme()
    {
        return true;
    }

    if std::env::var("GTK_THEME")
        .map(|theme| theme.to_ascii_lowercase().contains("dark"))
        .unwrap_or(false)
    {
        return true;
    }

    // The window has a considered dark palette and a considered light one; on
    // a session that says nothing, the dark one is the first impression this
    // program wants to make.
    true
}

/// `#rrggbb` as the three fractions Cairo wants.
pub fn hex_rgb(hex: &str) -> Option<(f64, f64, f64)> {
    let body = hex.strip_prefix('#')?;
    let expanded = match body.len() {
        3 => body
            .chars()
            .flat_map(|character| [character, character])
            .collect::<String>(),
        6 => body.to_owned(),
        _ => return None,
    };
    let red = u8::from_str_radix(&expanded[0..2], 16).ok()?;
    let green = u8::from_str_radix(&expanded[2..4], 16).ok()?;
    let blue = u8::from_str_radix(&expanded[4..6], 16).ok()?;

    Some((
        f64::from(red) / 255.0,
        f64::from(green) / 255.0,
        f64::from(blue) / 255.0,
    ))
}

/// A colour with an alpha, for Cairo and for the stylesheet's `alpha()`.
pub fn rgba(rgb: (f64, f64, f64), alpha: f64) -> String {
    format!(
        "rgba({}, {}, {}, {alpha})",
        (rgb.0 * 255.0).round() as u8,
        (rgb.1 * 255.0).round() as u8,
        (rgb.2 * 255.0).round() as u8
    )
}

const STYLESHEET: &str = r#"
@define-color vindauga_bg %bg%;
@define-color vindauga_surface %surface%;
@define-color vindauga_surface2 %surface2%;
@define-color vindauga_border %border%;
@define-color vindauga_text %text%;
@define-color vindauga_muted %muted%;
@define-color vindauga_accent %accent%;
@define-color vindauga_soft %accent_soft%;
@define-color vindauga_accent_border %accent_border%;

@define-color accent_color @vindauga_accent;
@define-color accent_bg_color @vindauga_accent;
@define-color accent_fg_color #0b0f16;
@define-color window_bg_color @vindauga_bg;
@define-color window_fg_color @vindauga_text;
@define-color view_bg_color @vindauga_surface;
@define-color view_fg_color @vindauga_text;
@define-color headerbar_bg_color @vindauga_surface;
@define-color headerbar_fg_color @vindauga_text;
@define-color card_bg_color @vindauga_surface;
@define-color card_fg_color @vindauga_text;
@define-color theme_selected_bg_color @vindauga_accent;
@define-color theme_selected_fg_color #0b0f16;

window.vindauga {
  background-color: @vindauga_bg;
  background-image: linear-gradient(155deg, shade(@vindauga_bg, 1.06), shade(@vindauga_bg, 0.94));
  color: @vindauga_text;
  font-family: "Adwaita Sans", "Cantarell", "Inter", sans-serif;
  font-size: 13px;
}

headerbar {
  background-color: @vindauga_surface;
  background-image: linear-gradient(180deg, shade(@vindauga_surface, 1.045), @vindauga_surface);
  border-bottom: 1px solid @vindauga_border;
  box-shadow: 0 1px 0 alpha(#ffffff, 0.035), 0 6px 20px alpha(#000000, 0.16);
  min-height: 54px;
  padding: 0 10px;
}

headerbar button {
  background-color: transparent;
  border-color: transparent;
  box-shadow: none;
  min-height: 30px;
  min-width: 30px;
}

headerbar button:hover {
  background-color: %hover%;
}

.app-name {
  font-size: 14.5px;
  font-weight: 800;
}

.app-subtitle {
  font-size: 10px;
  color: @vindauga_muted;
}

.app-icon {
  color: @vindauga_accent;
}

.app-mark {
  background-image: linear-gradient(145deg, %accent_soft%, transparent);
  border: 1px solid %accent_border%;
  border-radius: 10px;
  padding: 6px;
}

switcher {
  background-color: %chip%;
  border: 1px solid @vindauga_border;
  border-radius: 999px;
  padding: 3px;
}

switcher > button {
  border-radius: 999px;
  padding: 5px 14px;
  font-size: 11.5px;
  font-weight: 700;
  color: @vindauga_muted;
  background: transparent;
  border: 1px solid transparent;
  box-shadow: none;
  transition: background-color 120ms ease, color 120ms ease;
}

switcher > button:hover {
  color: @vindauga_text;
}

switcher > button:checked {
  background-color: @vindauga_surface2;
  background-image: linear-gradient(180deg, shade(@vindauga_surface2, 1.08), @vindauga_surface2);
  color: @vindauga_text;
  border-color: @vindauga_border;
  box-shadow: 0 2px 7px alpha(#000000, 0.20);
}

.studio-page {
  background-color: transparent;
}

.card {
  background-color: @vindauga_surface;
  background-image: linear-gradient(165deg, shade(@vindauga_surface, 1.035), @vindauga_surface);
  border: 1px solid @vindauga_border;
  border-radius: 16px;
  padding: 16px;
  box-shadow: 0 1px 0 alpha(#ffffff, 0.035), 0 10px 28px alpha(#000000, 0.13);
}

.card.tight {
  padding: 12px;
}

.card-title {
  font-size: 13.5px;
  font-weight: 800;
}

.canvas-kicker {
  font-size: 9px;
  font-weight: 800;
  color: @vindauga_muted;
}

.zoom-cluster {
  background-color: %chip%;
  border: 1px solid @vindauga_border;
  border-radius: 999px;
  padding: 3px;
}

.zoom-cluster button {
  min-height: 26px;
  min-width: 26px;
  border-radius: 999px;
  padding: 0 6px;
}

.zoom-value {
  font-family: "Adwaita Mono", "Cantarell Mono", monospace;
  font-size: 10px;
  font-weight: 700;
  color: @vindauga_muted;
  min-width: 38px;
}

.canvas-hint {
  font-size: 9.5px;
  color: @vindauga_muted;
}

.display-hero {
  background-image: linear-gradient(135deg, %accent_soft%, @vindauga_surface 62%);
  border-color: %accent_border%;
}

.display-preview {
  background-color: @vindauga_surface2;
  background-image: linear-gradient(145deg, %accent_soft%, @vindauga_surface2);
  border: 2px solid @vindauga_border;
  border-radius: 6px;
  box-shadow: inset 0 0 8px alpha(#000000, 0.28);
}

.display-number {
  font-size: 10px;
  font-weight: 800;
  color: @vindauga_text;
}

.display-row.selected .display-preview {
  background-image: linear-gradient(145deg, @vindauga_accent, %accent_soft%);
  border-color: @vindauga_accent;
  box-shadow: 0 0 12px %accent_border%;
}

.display-row.selected .display-number {
  color: #0b0f16;
}

.card-subtitle {
  font-size: 11px;
  color: @vindauga_muted;
}

.section-title {
  font-size: 10px;
  font-weight: 700;
  color: @vindauga_muted;
}

.row {
  padding: 6px 0;
}

.row-title {
  font-size: 12.5px;
  font-weight: 600;
}

.row-subtitle {
  font-size: 10.5px;
  color: @vindauga_muted;
}

.value {
  font-family: "Adwaita Mono", "Cantarell Mono", monospace;
  font-size: 11.5px;
}

.muted {
  color: @vindauga_muted;
}

.chip {
  background-color: %chip%;
  border: 1px solid @vindauga_border;
  border-radius: 999px;
  padding: 2px 9px;
  font-size: 10px;
  font-weight: 700;
  color: @vindauga_muted;
}

.chip.accent {
  background-color: @vindauga_accent;
  color: #0b0f16;
  border-color: transparent;
}

.chip.off {
  background-color: alpha(#ff5f57, 0.14);
  color: #ff8a80;
  border-color: alpha(#ff5f57, 0.35);
}

window.identify {
  background-color: @vindauga_accent;
}

button.swatch {
  min-width: 20px;
  min-height: 20px;
  border-radius: 999px;
  padding: 0;
  border: 2px solid transparent;
  box-shadow: none;
}

button.swatch.selected {
  border-color: @vindauga_text;
}

.swatch-white { background-color: #ffffff; }
.swatch-gold { background-color: #ffd166; }
.swatch-green { background-color: #30d158; }
.swatch-teal { background-color: #40c8c0; }
.swatch-sky { background-color: #5ac8fa; }
.swatch-blue { background-color: #0a84ff; }
.swatch-purple { background-color: #bf5af2; }
.swatch-pink { background-color: #ff375f; }

button.pill {
  border-radius: 999px;
  padding: 3px 11px;
  font-size: 11px;
  font-weight: 600;
  background-color: %chip%;
  border: 1px solid @vindauga_border;
  box-shadow: none;
  min-height: 22px;
}

button.pill:hover {
  background-color: %hover%;
}

button.pill:checked {
  background-color: %accent_soft%;
  border-color: %accent_border%;
  color: @vindauga_accent;
}

button.suggested-action {
  background-color: @vindauga_accent;
  background-image: linear-gradient(180deg, shade(@vindauga_accent, 1.12), @vindauga_accent);
  color: #0b0f16;
  font-weight: 800;
  border-color: transparent;
  border-radius: 999px;
  padding: 5px 16px;
  box-shadow: 0 3px 14px alpha(@vindauga_accent, 0.34);
}

button.suggested-action:disabled {
  opacity: 0.35;
}

button.ghost {
  background-color: transparent;
  border-color: transparent;
  box-shadow: none;
}

button.ghost:hover {
  background-color: %hover%;
}

.display-row {
  padding: 8px 10px;
  border-radius: 12px;
  border: 1px solid transparent;
  transition: background-color 120ms ease, border-color 120ms ease;
}

.display-row:hover {
  background-color: %hover%;
  border-color: %border%;
}

.display-row.selected {
  background-color: %accent_soft%;
  background-image: linear-gradient(90deg, %accent_soft%, transparent 88%);
  border-color: %accent_border%;
}

.display-name {
  font-size: 12.5px;
  font-weight: 800;
}

.display-detail {
  font-size: 10.5px;
  color: @vindauga_muted;
}

.canvas {
  border-radius: 16px;
}

.display-list-scroll {
  border-radius: 10px;
}

.hero {
  padding: 2px 2px 2px 2px;
}

.display-title {
  font-size: 21px;
  font-weight: 800;
}

.big-value {
  font-size: 14px;
  font-weight: 700;
}

.banner {
  border-radius: 12px;
  padding: 9px 12px;
}

.banner.info {
  background-color: %accent_soft%;
  border: 1px solid %accent_border%;
}

.banner.error {
  background-color: alpha(#ff5f57, 0.13);
  border: 1px solid alpha(#ff5f57, 0.42);
}

.banner.success {
  background-color: alpha(#30d158, 0.13);
  border: 1px solid alpha(#30d158, 0.38);
}

scale trough {
  min-height: 4px;
  border-radius: 999px;
  background-color: %chip%;
}

scale highlight {
  background-color: @vindauga_accent;
  border-radius: 999px;
}

scale slider {
  background-color: @vindauga_accent;
  border: 1px solid @vindauga_border;
}

switch:checked {
  background-color: @vindauga_accent;
}

dropdown > button {
  border-radius: 8px;
  padding: 4px 10px;
  min-height: 24px;
  background-color: %chip%;
  border: 1px solid @vindauga_border;
  box-shadow: none;
}

dropdown > button:hover {
  background-color: %hover%;
}

spinbutton {
  border-radius: 8px;
}

popover > contents {
  background-color: @vindauga_surface;
  border: 1px solid @vindauga_border;
  border-radius: 10px;
  padding: 4px;
}

separator {
  background-color: @vindauga_border;
}

.empty-title {
  font-size: 15px;
  font-weight: 700;
}

.empty-subtitle {
  font-size: 12px;
  color: @vindauga_muted;
}

.profile-card {
  background-color: @vindauga_surface;
  border: 1px solid @vindauga_border;
  border-radius: 14px;
  padding: 16px;
}

.identify-root {
  background-color: @vindauga_accent;
}

.identify-number {
  font-size: 210px;
  font-weight: 800;
  color: #0b0f16;
}

.identify-name {
  font-size: 26px;
  font-weight: 800;
  color: #0b0f16;
}

.identify-mode {
  font-size: 14px;
  color: rgba(11, 15, 22, 0.72);
}

.identify-brand {
  font-size: 10px;
  font-weight: 700;
  color: rgba(11, 15, 22, 0.55);
}
"#;

/// Build the stylesheet for a palette.
pub fn css(palette: &Palette) -> String {
    let accent_soft = rgba(palette.accent_rgb, if palette.dark { 0.16 } else { 0.12 });
    let accent_border = rgba(palette.accent_rgb, if palette.dark { 0.5 } else { 0.42 });

    STYLESHEET
        .replace("%accent_soft%", &accent_soft)
        .replace("%accent_border%", &accent_border)
        .replace("%accent%", &palette.accent)
        .replace("%surface2%", palette.surface2)
        .replace("%surface%", palette.surface)
        .replace("%border%", palette.border)
        .replace("%muted%", palette.muted)
        .replace("%hover%", palette.hover)
        .replace("%chip%", palette.chip)
        .replace("%text%", palette.text)
        .replace("%bg%", palette.bg)
}

/// Reload a provider that is already installed, for a new palette or accent.
pub fn reload(provider: &gtk::CssProvider, palette: &Palette) {
    provider.load_from_string(&css(palette));
}

/// Install (or reload) the stylesheet on the default display.
pub fn install(provider: &gtk::CssProvider, palette: &Palette) {
    provider.load_from_string(&css(palette));

    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            provider,
            gtk::STYLE_PROVIDER_PRIORITY_USER,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hex_colour_becomes_fractions() {
        assert_eq!(hex_rgb("#ff0000"), Some((1.0, 0.0, 0.0)));
        assert_eq!(hex_rgb("#000"), Some((0.0, 0.0, 0.0)));
        assert_eq!(hex_rgb("nonsense"), None);
    }

    #[test]
    fn a_palette_uses_the_accent_it_is_given() {
        let palette = palette(Theme::Dark, "#30d158");

        assert_eq!(palette.accent, "#30d158");
        assert!(palette.dark);

        let stylesheet = css(&palette);

        assert!(stylesheet.contains("#30d158"));
        assert!(!stylesheet.contains("%bg%"));
        assert!(!stylesheet.contains("%accent%"));
    }

    #[test]
    fn an_unknown_accent_falls_back_to_the_default() {
        let palette = palette(Theme::Light, "not-a-colour");

        assert_eq!(palette.accent, crate::DEFAULT_ACCENT);
        assert!(!palette.dark);
    }

    #[test]
    fn an_auto_palette_can_be_resolved_before_gtk_starts() {
        // `vindauga identify` used to panic here before the GTK application
        // existed; resolving the palette must not depend on GTK's settings.
        let palette = palette(Theme::Auto, "#30d158");

        assert_eq!(palette.accent, "#30d158");
    }
}
