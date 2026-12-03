// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The window.
//!
//! One header, three pages, and one model ([`Editor`]) they all read.  The
//! Displays page is the studio: the arrangement canvas on the left, the list of
//! outputs under it, and the sheet for the chosen output on the right.  The
//! Profiles page is what the settings file declared, and the Options page is
//! what the window itself remembers.
//!
//! Every control writes to the editor and then asks for the smallest update
//! that shows the result: a scale slider repaints the canvas without rebuilding
//! the sheet under the pointer, while a dropdown — whose popover has just
//! closed — may rebuild the sheet outright.  Apply is the only thing that talks
//! to the compositor, and it is the only thing a person has to press.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use super::arrangement::Canvas;
use super::cards::{self, chip, clear, info, label, row, segmented, titled_card, wrapped};
use super::style::{self, Palette};
use crate::Output;
use crate::Settings;
use crate::Theme;
use crate::VERSION;
use crate::autostart;
use crate::backend::{Backend, Kind};
use crate::editor::{Editor, SCALE_PRESETS};
use crate::model::{Layout, Mode, Transform, Vrr};
use crate::preview;
use crate::profile::{self, ApplyFailure, ProfilePlan, Rollback};
use crate::settings::{self, profile_as_scheme};
use crate::state::{SavedLayout, UiState};
use crate::transaction::TransactionStore;

/// A capture result tagged with the request it belongs to, so a late worker
/// cannot draw over a newer view.
type PreviewResult = (u64, Result<preview::CaptureBytes, String>);
type PreviewReceiver = Receiver<PreviewResult>;

/// A message for the first banner the window shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupNotice {
    pub text: String,
    pub error: bool,
}

const SWATCHES: [(&str, &str); 8] = [
    ("#ffffff", "swatch-white"),
    ("#ffd166", "swatch-gold"),
    ("#30d158", "swatch-green"),
    ("#40c8c0", "swatch-teal"),
    ("#5ac8fa", "swatch-sky"),
    ("#0a84ff", "swatch-blue"),
    ("#bf5af2", "swatch-purple"),
    ("#ff375f", "swatch-pink"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum BannerKind {
    Info,
    Error,
    Success,
}

struct Banner {
    revealer: gtk::Revealer,
    panel: gtk::Box,
    label: gtk::Label,
    keep: gtk::Button,
    revert: gtk::Button,
    dismiss: gtk::Button,
    source: RefCell<Option<glib::SourceId>>,
}

impl Banner {
    fn new() -> Self {
        let panel = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let label = gtk::Label::new(None);
        let dismiss = gtk::Button::with_label("Dismiss");
        let keep = gtk::Button::with_label("Keep");
        let revert = gtk::Button::with_label("Revert");

        panel.add_css_class("banner");
        label.set_xalign(0.0);
        label.set_hexpand(true);
        label.set_wrap(true);
        label.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        dismiss.add_css_class("ghost");
        keep.add_css_class("suggested-action");
        revert.add_css_class("pill");

        panel.append(&label);
        panel.append(&dismiss);
        panel.append(&revert);
        panel.append(&keep);

        let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);

        holder.set_margin_top(12);
        holder.set_margin_start(20);
        holder.set_margin_end(20);
        holder.append(&panel);

        let revealer = gtk::Revealer::new();

        revealer.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        revealer.set_child(Some(&holder));
        revealer.set_reveal_child(false);

        Self {
            revealer,
            panel,
            label,
            keep,
            revert,
            dismiss,
            source: RefCell::new(None),
        }
    }

    fn visible(&self) -> bool {
        self.revealer.reveals_child()
    }

    fn stop_timer(&self) {
        if let Some(source) = self.source.borrow_mut().take() {
            source.remove();
        }
    }

    fn counting_down(&self) -> bool {
        self.source.borrow().is_some()
    }
}

pub struct App {
    application: gtk::Application,
    window: gtk::ApplicationWindow,
    editor: Rc<RefCell<Editor>>,
    settings: Rc<RefCell<Settings>>,
    ui: Rc<RefCell<UiState>>,
    backend: Rc<RefCell<Box<dyn Backend>>>,
    palette: Rc<RefCell<Palette>>,
    provider: gtk::CssProvider,
    canvas: Rc<Canvas>,
    list: gtk::Box,
    details: gtk::Box,
    profiles: gtk::Box,
    options: gtk::Box,
    apply_button: gtk::Button,
    subtitle: gtk::Label,
    preview: Cell<bool>,
    preview_source: RefCell<Option<glib::SourceId>>,
    preview_switch: RefCell<Option<gtk::Switch>>,
    preview_refresh: RefCell<Option<gtk::Button>>,
    preview_generation: Cell<u64>,
    preview_busy: Cell<bool>,
    preview_channel: RefCell<Option<PreviewReceiver>>,
    preview_poll: RefCell<Option<glib::SourceId>>,
    auto_apply: Cell<bool>,
    auto_source: RefCell<Option<glib::SourceId>>,
    banner: Banner,
    transaction: RefCell<TransactionStore>,
    config_path: PathBuf,
    startup_notice: RefCell<Option<StartupNotice>>,
    swatches: RefCell<Vec<(String, gtk::Button)>>,
    accent_entry: RefCell<Option<gtk::Entry>>,
}

/// Run the studio.
pub fn run(
    settings: Settings,
    backend: Box<dyn Backend>,
    ui: UiState,
    config_path: PathBuf,
    notice: Option<StartupNotice>,
) -> glib::ExitCode {
    let application = gtk::Application::builder()
        .application_id(crate::APPLICATION_ID)
        .build();
    let holder: Rc<RefCell<Option<Rc<App>>>> = Rc::new(RefCell::new(None));
    let backend = Rc::new(RefCell::new(Some(backend)));
    let settings = Rc::new(RefCell::new(settings));
    let ui = Rc::new(RefCell::new(ui));
    let notice = Rc::new(RefCell::new(notice));
    let config_path = Rc::new(config_path);

    let state = Rc::clone(&holder);
    let settings_for_activate = Rc::clone(&settings);
    let ui_for_activate = Rc::clone(&ui);
    let backend_for_activate = Rc::clone(&backend);
    let notice_for_activate = Rc::clone(&notice);
    let path_for_activate = Rc::clone(&config_path);

    application.connect_activate(move |application| {
        if let Some(app) = state.borrow().as_ref() {
            app.window.present();

            return;
        }

        let Some(backend) = backend_for_activate.borrow_mut().take() else {
            return;
        };
        let app = App::new(
            application,
            settings_for_activate.borrow().clone(),
            backend,
            ui_for_activate.borrow().clone(),
            (*path_for_activate).clone(),
            notice_for_activate.borrow_mut().take(),
        );

        *state.borrow_mut() = Some(app);
    });

    let program = std::env::args()
        .next()
        .unwrap_or_else(|| "vindauga".to_owned());

    application.run_with_args(&[program.as_str()])
}

/// A window that explains why there is nothing to configure.
pub fn run_unavailable(message: String) -> glib::ExitCode {
    let application = gtk::Application::builder()
        .application_id(crate::APPLICATION_ID)
        .build();
    let message = Rc::new(RefCell::new(Some(message)));

    application.connect_activate(move |application| {
        let Some(message) = message.borrow_mut().take() else {
            return;
        };
        let palette = style::palette(Theme::Dark, crate::DEFAULT_ACCENT);
        let provider = gtk::CssProvider::new();

        style::install(&provider, &palette);

        let window = gtk::ApplicationWindow::builder()
            .application(application)
            .title("vindauga")
            .default_width(760)
            .default_height(460)
            .build();

        window.add_css_class("vindauga");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 14);

        root.set_margin_top(22);
        root.set_margin_bottom(22);
        root.set_margin_start(22);
        root.set_margin_end(22);

        let (card, body) = titled_card(
            "vindauga cannot configure this session",
            Some("No compositor speaking a protocol this program knows was found."),
        );

        body.append(&wrapped(&message, "row-subtitle"));

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        buttons.set_margin_top(12);

        let copy = gtk::Button::with_label("Copy details");
        let details = message.clone();
        let window_for_copy = window.clone();

        copy.connect_clicked(move |_| {
            window_for_copy.clipboard().set_text(&details);
        });

        let quit = gtk::Button::with_label("Quit");

        quit.add_css_class("suggested-action");

        let window_for_quit = window.clone();

        quit.connect_clicked(move |_| {
            window_for_quit.close();
        });

        buttons.append(&copy);
        buttons.append(&quit);
        body.append(&buttons);
        root.append(&card);
        window.set_child(Some(&root));
        window.present();
    });

    let program = std::env::args()
        .next()
        .unwrap_or_else(|| "vindauga".to_owned());

    application.run_with_args(&[program.as_str()])
}

impl App {
    fn new(
        application: &gtk::Application,
        settings: Settings,
        backend: Box<dyn Backend>,
        ui_state: UiState,
        config_path: PathBuf,
        notice: Option<StartupNotice>,
    ) -> Rc<Self> {
        let settings = ui_state.apply(settings);
        let palette = style::palette(settings.theme, &settings.accent);
        let provider = gtk::CssProvider::new();

        style::install(&provider, &palette);

        let backend_kind = backend.kind();
        // niri's version report is two lines; the header is one.
        let backend_detail = backend
            .detail()
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned();
        let features = backend.features();
        let mut backend = backend;
        let outputs = backend.outputs();
        let (outputs, notice) = match outputs {
            Ok(outputs) => (outputs, notice),
            Err(error) => (
                Vec::new(),
                Some(match notice {
                    Some(notice) => StartupNotice {
                        text: format!("{}\n{error}", notice.text),
                        error: true,
                    },
                    None => StartupNotice {
                        text: error.to_string(),
                        error: true,
                    },
                }),
            ),
        };
        let mut editor = Editor::new(
            outputs,
            features,
            match backend_kind {
                Kind::Niri | Kind::Wlr => backend_detail,
            },
        );

        if let Some(saved) = SavedLayout::load()
            && (saved.backend.is_empty() || saved.backend == backend_kind.name())
        {
            editor.offer_saved_modes(&saved.layout);
        }

        editor.show_all_modes = settings.show_all_modes;

        if let Some(selected) = ui_state.selected.as_deref() {
            editor.select(selected);
        }

        let remembered_size = (ui_state.window_width, ui_state.window_height);
        let preview_enabled = ui_state.preview.unwrap_or(false);
        let auto_apply = ui_state.auto_apply.unwrap_or(false);
        let editor = Rc::new(RefCell::new(editor));
        let settings = Rc::new(RefCell::new(settings));
        let palette = Rc::new(RefCell::new(palette));
        let canvas = Canvas::new(
            Rc::clone(&editor),
            Rc::clone(&settings),
            Rc::clone(&palette),
        );

        let window = gtk::ApplicationWindow::builder()
            .application(application)
            .title("vindauga")
            .default_width(1280)
            .default_height(860)
            .build();

        window.add_css_class("vindauga");
        window.set_icon_name(Some(crate::APPLICATION_ID));
        window.set_size_request(1040, 680);

        if let (Some(width), Some(height)) = remembered_size {
            window.set_default_size(width, height);
        }

        let header = gtk::HeaderBar::new();
        let app_icon = gtk::Image::from_icon_name("video-display-symbolic");
        let app_mark = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let app_title = label("vindauga", "app-name");
        let app_subtitle = label("", "app-subtitle");

        app_subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        app_subtitle.set_max_width_chars(40);
        let title_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let app_box = gtk::Box::new(gtk::Orientation::Horizontal, 9);

        app_icon.set_pixel_size(18);
        app_icon.add_css_class("app-icon");
        app_mark.add_css_class("app-mark");
        app_mark.set_valign(gtk::Align::Center);
        app_mark.append(&app_icon);
        app_box.set_valign(gtk::Align::Center);
        app_box.append(&app_mark);
        title_box.append(&app_title);
        title_box.append(&app_subtitle);
        app_box.append(&title_box);
        header.pack_start(&app_box);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let details = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let profiles = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let options = gtk::Box::new(gtk::Orientation::Vertical, 14);
        let (page, arrange_row, arrange_stack) = Self::displays_page(&canvas, &list, &details);
        let profiles_page = scrollable(&profiles);
        let options_page = scrollable(&options);

        details.set_hexpand(true);
        details.set_valign(gtk::Align::Start);
        profiles.set_hexpand(true);
        options.set_hexpand(true);
        let stack = gtk::Stack::new();

        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);
        stack.add_titled(&page, Some("displays"), "Displays");
        stack.add_titled(&profiles_page, Some("profiles"), "Profiles");
        stack.add_titled(&options_page, Some("options"), "Options");

        let switcher = gtk::StackSwitcher::new();

        switcher.set_stack(Some(&stack));
        switcher.set_valign(gtk::Align::Center);
        header.set_title_widget(Some(&switcher));

        let apply_button = gtk::Button::with_label("Apply");

        apply_button.add_css_class("suggested-action");
        apply_button.set_sensitive(false);
        apply_button.set_tooltip_text(Some("Apply this arrangement to the displays"));

        let identify_button =
            icon_button("find-location-symbolic", "Show a number on every display");
        let menu_button = gtk::MenuButton::new();
        let menu = gtk::Popover::new();

        menu.set_has_arrow(false);
        menu_button.set_icon_name("open-menu-symbolic");
        menu_button.add_css_class("flat");
        menu_button.set_tooltip_text(Some("More"));
        menu_button.set_popover(Some(&menu));

        let banner = Banner::new();
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        root.append(&banner.revealer);
        root.append(&stack);
        window.set_titlebar(Some(&header));
        window.set_child(Some(&root));

        // End of the header, left to right: identify, apply, menu.
        header.pack_end(&menu_button);
        header.pack_end(&apply_button);
        header.pack_end(&identify_button);

        let app = Rc::new(Self {
            application: application.clone(),
            window,
            editor,
            settings,
            ui: Rc::new(RefCell::new(ui_state)),
            backend: Rc::new(RefCell::new(backend)),
            palette,
            provider,
            canvas,
            list,
            details,
            profiles,
            options,
            apply_button,
            subtitle: app_subtitle,
            preview: Cell::new(preview_enabled),
            preview_source: RefCell::new(None),
            preview_switch: RefCell::new(None),
            preview_refresh: RefCell::new(None),
            preview_generation: Cell::new(0),
            preview_busy: Cell::new(false),
            preview_channel: RefCell::new(None),
            preview_poll: RefCell::new(None),
            auto_apply: Cell::new(auto_apply),
            auto_source: RefCell::new(None),
            banner,
            transaction: RefCell::new(TransactionStore::empty()),
            config_path,
            startup_notice: RefCell::new(notice),
            swatches: RefCell::new(Vec::new()),
            accent_entry: RefCell::new(None),
        });

        app.build_menu(&menu, &stack);
        app.wire(&identify_button);
        app.rebuild_list();
        app.rebuild_details();
        app.rebuild_profiles();
        app.build_options();
        app.sync_apply();

        let weak = Rc::downgrade(&app);

        arrange_row.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().auto_arrange();
                app.touched();
                app.set_banner(
                    BannerKind::Info,
                    "Displays arranged in a row.",
                    false,
                    false,
                );
            }
        });

        let weak = Rc::downgrade(&app);

        arrange_stack.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().auto_stack();
                app.touched();
                app.set_banner(
                    BannerKind::Info,
                    "Displays stacked in a column.",
                    false,
                    false,
                );
            }
        });

        if let Some(notice) = app.startup_notice.borrow_mut().take() {
            app.set_banner(
                if notice.error {
                    BannerKind::Error
                } else {
                    BannerKind::Info
                },
                &notice.text,
                false,
                false,
            );
        }

        app.window.present();

        // A remembered preview is taken once the window is mapped, so the
        // capture sees the settled desk rather than a window still being
        // assembled.
        let weak = Rc::downgrade(&app);

        glib::idle_add_local_once(move || {
            if let Some(app) = weak.upgrade()
                && app.preview.get()
            {
                app.arm_preview_timer();
                app.refresh_preview();
            }
        });

        app
    }

    fn displays_page(
        canvas: &Rc<Canvas>,
        list: &gtk::Box,
        details: &gtk::Box,
    ) -> (gtk::Box, gtk::Button, gtk::Button) {
        let page = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        let left = gtk::Box::new(gtk::Orientation::Vertical, 14);

        page.add_css_class("studio-page");
        page.set_margin_top(20);
        page.set_margin_bottom(20);
        page.set_margin_start(22);
        page.set_margin_end(22);
        left.set_width_request(472);
        left.set_vexpand(true);

        let (arrangement_card, arrangement_body) = titled_card("Arrangement", None);
        let canvas_head = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let canvas_title = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let count = gtk::Label::new(Some("CANVAS"));

        count.add_css_class("canvas-kicker");
        canvas_title.append(&count);
        canvas_head.append(&canvas_title);
        canvas_head.set_margin_bottom(10);

        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);

        spacer.set_hexpand(true);
        canvas_head.append(&spacer);

        let zoom_out = icon_button("zoom-out-symbolic", "Zoom out (Ctrl+minus)");
        let zoom_in = icon_button("zoom-in-symbolic", "Zoom in (Ctrl+plus)");
        let zoom_value = label("100%", "zoom-value");
        let fit = gtk::Button::with_label("Fit");
        let zoom = gtk::Box::new(gtk::Orientation::Horizontal, 4);

        zoom.add_css_class("zoom-cluster");
        fit.add_css_class("pill");
        fit.set_tooltip_text(Some("Fit the whole arrangement (Ctrl+0)"));
        zoom_value.set_width_chars(5);
        zoom_value.set_xalign(0.5);
        zoom.append(&zoom_out);
        zoom.append(&zoom_value);
        zoom.append(&zoom_in);
        zoom.append(&fit);

        let names = gtk::ToggleButton::with_label("Names");

        names.add_css_class("pill");
        names.set_active(true);
        names.set_tooltip_text(Some("Show each display's connector on the canvas"));

        let weak = Rc::downgrade(canvas);

        names.connect_toggled(move |button| {
            if let Some(canvas) = weak.upgrade() {
                canvas.set_labels(button.is_active());
            }
        });
        zoom.append(&names);
        canvas_head.append(&zoom);
        arrangement_body.append(&canvas_head);
        arrangement_body.append(&canvas.area);

        let weak = Rc::downgrade(canvas);

        zoom_out.connect_clicked(move |_| {
            if let Some(canvas) = weak.upgrade() {
                canvas.zoom_out();
            }
        });

        let weak = Rc::downgrade(canvas);

        zoom_in.connect_clicked(move |_| {
            if let Some(canvas) = weak.upgrade() {
                canvas.zoom_in();
            }
        });

        let weak = Rc::downgrade(canvas);

        fit.connect_clicked(move |_| {
            if let Some(canvas) = weak.upgrade() {
                canvas.reset_view();
            }
        });

        let readout = zoom_value.clone();

        canvas.set_on_view(Rc::new(move |percent| {
            readout.set_text(&format!("{percent}%"));
        }));

        let arrange_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);

        arrange_buttons.set_margin_top(10);

        let row_button = gtk::Button::with_label("Row");
        let stack_button = gtk::Button::with_label("Column");
        let hint = label("Arrange", "row-subtitle");

        row_button.add_css_class("pill");
        stack_button.add_css_class("pill");
        row_button.set_tooltip_text(Some("Arrange the displays in one row"));
        stack_button.set_tooltip_text(Some("Arrange the displays in one column"));

        let gestures = label(
            "Drag · Shift for free placement · middle-drag to pan · Ctrl+scroll to zoom",
            "canvas-hint",
        );

        gestures.set_hexpand(true);
        gestures.set_halign(gtk::Align::End);
        gestures.set_wrap(true);
        gestures.set_max_width_chars(46);
        gestures.set_justify(gtk::Justification::Right);
        arrange_buttons.append(&row_button);
        arrange_buttons.append(&stack_button);
        arrange_buttons.append(&hint);
        arrange_buttons.append(&gestures);
        arrangement_body.append(&arrange_buttons);
        left.append(&arrangement_card);

        let (list_card, list_body) = titled_card("Displays", None);
        let list_scroll = gtk::ScrolledWindow::new();

        list_scroll.add_css_class("display-list-scroll");
        list_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        list_scroll.set_vexpand(true);
        list_scroll.set_min_content_height(132);
        list_scroll.set_child(Some(list));
        list_body.append(&list_scroll);
        list_card.set_vexpand(true);
        left.append(&list_card);

        let scroll = gtk::ScrolledWindow::new();

        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_hexpand(true);
        scroll.set_vexpand(true);
        scroll.set_child(Some(details));
        page.append(&left);
        page.append(&scroll);

        (page, row_button, stack_button)
    }

    fn wire(self: &Rc<Self>, identify_button: &gtk::Button) {
        let weak = Rc::downgrade(self);

        self.apply_button.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.apply();
            }
        });

        let weak = Rc::downgrade(self);

        identify_button.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.identify();
            }
        });

        let weak = Rc::downgrade(self);

        self.banner.keep.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.keep_applied("Layout kept.");
            }
        });

        let weak = Rc::downgrade(self);

        self.banner.revert.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.revert();
            }
        });

        let weak = Rc::downgrade(self);

        self.banner.dismiss.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.banner.stop_timer();
                app.banner.revealer.set_reveal_child(false);
            }
        });

        let weak = Rc::downgrade(self);

        self.canvas.set_on_select(Rc::new(move |connector: &str| {
            if let Some(app) = weak.upgrade() {
                app.select(connector);
            }
        }));

        let weak = Rc::downgrade(self);

        self.canvas.set_on_commit(Rc::new(move || {
            if let Some(app) = weak.upgrade() {
                app.touched();
            }
        }));

        let weak = Rc::downgrade(self);

        self.canvas.set_on_gesture(Rc::new(move || {
            if let Some(app) = weak.upgrade() {
                app.cancel_auto_apply();
            }
        }));

        let weak = Rc::downgrade(self);

        self.window.connect_close_request(move |window| {
            if let Some(app) = weak.upgrade() {
                let mut ui = app.ui.borrow_mut();

                ui.window_width = Some(window.width());
                ui.window_height = Some(window.height());
                ui.save();
            }

            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);

        let keys = gtk::EventControllerKey::new();

        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(app) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let control = state.contains(gtk::gdk::ModifierType::CONTROL_MASK);

            if control && key == gtk::gdk::Key::q {
                app.window.close();

                return glib::Propagation::Stop;
            }

            if control && key == gtk::gdk::Key::r {
                app.refresh_now();

                return glib::Propagation::Stop;
            }

            if control && (key == gtk::gdk::Key::plus || key == gtk::gdk::Key::equal) {
                app.canvas.zoom_in();

                return glib::Propagation::Stop;
            }

            if control && key == gtk::gdk::Key::minus {
                app.canvas.zoom_out();

                return glib::Propagation::Stop;
            }

            if control && (key == gtk::gdk::Key::_0 || key == gtk::gdk::Key::KP_0) {
                app.canvas.reset_view();

                return glib::Propagation::Stop;
            }

            glib::Propagation::Proceed
        });
        self.window.add_controller(keys);

        // A hotplug is a change like any other; four seconds is soon enough for
        // a monitor to appear, and slow enough to cost nothing.  Edits are never
        // taken away: a dirty layout is a person mid-decision.
        let weak = Rc::downgrade(self);

        glib::timeout_add_seconds_local(4, move || {
            let Some(app) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };

            if app.banner.visible() {
                return glib::ControlFlow::Continue;
            }

            let dirty = app.editor.borrow().is_dirty();

            if dirty {
                return glib::ControlFlow::Continue;
            }

            if let Ok(outputs) = app.backend.borrow_mut().outputs() {
                let changed = {
                    let mut editor = app.editor.borrow_mut();
                    let previous = editor.outputs.clone();

                    editor.reload(outputs);
                    previous != editor.outputs
                };

                if changed {
                    app.sync_all();
                }
            }

            glib::ControlFlow::Continue
        });
    }

    fn build_menu(self: &Rc<Self>, menu: &gtk::Popover, stack: &gtk::Stack) {
        let content = gtk::Box::new(gtk::Orientation::Vertical, 2);

        content.set_size_request(206, -1);

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Refresh displays");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.refresh_now();
            }
        });
        content.append(&item);

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Arrange in a row");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().auto_arrange();
                app.touched();
                app.set_banner(
                    BannerKind::Info,
                    "Displays arranged in a row.",
                    false,
                    false,
                );
            }
        });
        content.append(&item);

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Stack in a column");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().auto_stack();
                app.touched();
                app.set_banner(
                    BannerKind::Info,
                    "Displays stacked in a column.",
                    false,
                    false,
                );
            }
        });
        content.append(&item);

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Identify displays");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.identify();
            }
        });
        content.append(&item);
        content.append(&cards::separator());

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Open settings file");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.open_config();
            }
        });
        content.append(&item);

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Profiles");
        let popover = menu.clone();
        let stack = stack.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();
            stack.set_visible_child_name("profiles");

            let _ = weak.upgrade();
        });
        content.append(&item);

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("About vindauga");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.about();
            }
        });
        content.append(&item);
        content.append(&cards::separator());

        let weak = Rc::downgrade(self);
        let item = gtk::Button::with_label("Quit");
        let popover = menu.clone();

        item.add_css_class("flat");
        item.set_halign(gtk::Align::Fill);
        item.connect_clicked(move |_| {
            popover.popdown();

            if let Some(app) = weak.upgrade() {
                app.window.close();
            }
        });
        content.append(&item);
        menu.set_child(Some(&content));
    }

    fn set_banner(&self, kind: BannerKind, text: &str, keep: bool, revert: bool) {
        // While Keep/Revert is counting down, that banner is the only undo
        // path.  Background status (a failed preview, a partial capture) must
        // not replace it and leave a layout applied with no way to keep it.
        if self.banner.source.borrow().is_some() && !keep && !revert {
            return;
        }

        for class in ["info", "error", "success"] {
            self.banner.panel.remove_css_class(class);
        }

        self.banner.panel.add_css_class(match kind {
            BannerKind::Info => "info",
            BannerKind::Error => "error",
            BannerKind::Success => "success",
        });
        self.banner.label.set_text(text);
        self.banner.keep.set_visible(keep);
        self.banner.revert.set_visible(revert);
        self.banner.dismiss.set_visible(!keep && !revert);
        self.banner.revealer.set_reveal_child(true);
    }

    fn sync_apply(&self) {
        let dirty = self.editor.borrow().is_dirty();
        let editor = self.editor.borrow();
        let count = editor
            .outputs
            .iter()
            .filter(|output| output.enabled)
            .count();

        self.apply_button.set_sensitive(dirty);
        self.subtitle.set_text(&format!(
            "{} · {} display{}",
            editor.backend,
            count,
            if count == 1 { "" } else { "s" }
        ));
    }

    fn sync_all(self: &Rc<Self>) {
        self.canvas.refresh();
        self.rebuild_list();
        self.rebuild_details();
        self.rebuild_profiles();
        self.sync_apply();
    }

    fn touched(self: &Rc<Self>) {
        self.canvas.refresh();
        self.rebuild_list();
        self.sync_apply();
        self.rebuild_details_soon();
        self.schedule_auto_apply();
    }

    fn touched_live(self: &Rc<Self>) {
        self.canvas.refresh();
        self.rebuild_list();
        self.sync_apply();
        self.schedule_auto_apply();
    }

    fn rebuild_details_soon(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);

        glib::idle_add_local_once(move || {
            if let Some(app) = weak.upgrade() {
                app.rebuild_details();
            }
        });
    }

    fn select(self: &Rc<Self>, connector: &str) {
        self.editor.borrow_mut().select(connector);
        self.ui.borrow_mut().selected = Some(connector.to_owned());
        self.rebuild_list();
        self.rebuild_details();
        self.canvas.refresh();
    }

    fn identify(self: &Rc<Self>) {
        let outputs: Vec<Output> = self
            .editor
            .borrow()
            .outputs
            .iter()
            .filter(|output| output.enabled)
            .cloned()
            .collect();

        if outputs.is_empty() {
            self.set_banner(
                BannerKind::Error,
                "There is no display on to identify.",
                false,
                false,
            );

            return;
        }

        let seconds = self.settings.borrow().identify_seconds;
        let palette = self.palette.borrow().clone();

        crate::identify::show(&self.application, &outputs, seconds, &palette);
    }

    fn refresh_now(self: &Rc<Self>) {
        let result = self.backend.borrow_mut().outputs();

        match result {
            Ok(outputs) => {
                self.editor.borrow_mut().reload(outputs);
                self.sync_all();

                if self.preview.get() {
                    self.refresh_preview();
                }

                if self.editor.borrow().outputs.is_empty() {
                    self.set_banner(
                        BannerKind::Info,
                        "The compositor reports no outputs.",
                        false,
                        false,
                    );
                }
            }
            Err(error) => self.set_banner(
                BannerKind::Error,
                &format!("Could not read the displays: {error}"),
                false,
                false,
            ),
        }
    }

    fn reload_outputs(&self) {
        match self.backend.borrow_mut().outputs() {
            Ok(outputs) => self.editor.borrow_mut().reload(outputs),
            Err(error) => self.set_banner(
                BannerKind::Error,
                &format!(
                    "The arrangement changed, but the displays could not be read back: {error}"
                ),
                false,
                false,
            ),
        }
    }

    fn apply(self: &Rc<Self>) {
        self.cancel_auto_apply();

        let layout = self.editor.borrow().resolved_layout();
        // Read the compositor immediately before writing the recovery record.
        // The editor may have been sitting on an older report while a display
        // was plugged in or removed.
        let before = match self.backend.borrow_mut().outputs() {
            Ok(outputs) => Layout::from_outputs(&outputs),
            Err(error) => {
                self.set_banner(
                    BannerKind::Error,
                    &format!(
                        "Could not read the displays before applying: {error}.  Nothing was \
                         changed."
                    ),
                    false,
                    self.transaction.borrow().before().is_some(),
                );

                return;
            }
        };
        let backend = self.backend.borrow().kind().name().to_owned();
        let had_previous = self.transaction.borrow().before().is_some();

        // The recovery record is written before the compositor is touched.
        // If the state directory cannot be written, applying would leave no
        // way back from a crash, so the apply is refused instead.
        if let Err(error) = self
            .transaction
            .borrow_mut()
            .begin(&backend, before, layout.clone())
        {
            self.banner.stop_timer();
            self.set_banner(
                BannerKind::Error,
                &format!("Could not start a recoverable apply: {error}.  Nothing was changed."),
                false,
                had_previous,
            );

            return;
        }

        // A second Apply starts a new transaction; the previous countdown is
        // stale and must not later revert the new attempt's saved layout.
        self.banner.stop_timer();

        let result = self.backend.borrow_mut().apply(&layout);

        match result {
            Ok(()) => {
                if let Err(error) = self.transaction.borrow_mut().mark_applied() {
                    eprintln!("vindauga: could not update the apply transaction: {error}");
                }

                self.after_apply(layout, "Layout applied.");
            }
            Err(error) => {
                // The transaction already holds the arrangement that was there
                // before the attempt, so Revert still has a way back even when
                // the compositor failed after changing some displays.
                self.set_banner(
                    BannerKind::Error,
                    &format!(
                        "Could not apply the arrangement: {error}.  Revert puts the \
                         previous arrangement back."
                    ),
                    false,
                    true,
                );
                self.banner.dismiss.set_visible(true);
            }
        }
    }

    fn after_apply(self: &Rc<Self>, layout: Layout, message: &str) {
        self.reload_outputs();
        self.adopt_applied(layout);
        self.sync_all();

        // Start the safety countdown before asking for a capture: the new
        // arrangement may be unreadable, and grim must never delay Revert.
        self.confirm(message);

        if self.preview.get() {
            self.refresh_preview();
        }
    }

    /// Apply an edit after the pointer has been still for a moment, when the
    /// person asked for that.  The timer is reset by every new edit, so a
    /// slider drag is not a stream of applies.  Apply itself is unchanged: the
    /// Keep/Revert countdown still runs, which is what makes this safe enough
    /// to offer at all.
    fn schedule_auto_apply(self: &Rc<Self>) {
        if !self.auto_apply.get() {
            return;
        }

        if let Some(source) = self.auto_source.borrow_mut().take() {
            source.remove();
        }

        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(Duration::from_millis(900), move || {
            let Some(app) = weak.upgrade() else {
                return;
            };

            *app.auto_source.borrow_mut() = None;

            if !app.auto_apply.get() {
                return;
            }

            // A banner is asking a question or reporting a failure.  Do not
            // poll forever behind it: the next edit schedules a fresh timer.
            if app.banner.visible() {
                return;
            }

            if app.editor.borrow().is_dirty() {
                app.apply();
            }
        });

        *self.auto_source.borrow_mut() = Some(source);
    }

    fn set_auto_apply(self: &Rc<Self>, wanted: bool) {
        self.auto_apply.set(wanted);
        self.ui.borrow_mut().auto_apply = Some(wanted);
        self.persist();

        if wanted {
            self.schedule_auto_apply();
        } else {
            self.cancel_auto_apply();
        }
    }

    /// Drop a pending automatic apply.  Keep, Revert and a manual Apply all
    /// settle the edit, so a timer left over from before must not fire again.
    fn cancel_auto_apply(&self) {
        if let Some(source) = self.auto_source.borrow_mut().take() {
            source.remove();
        }
    }

    /// Turn the canvas's captures on or off.  Switching on is the consent to
    /// run grim; switching off drops the images at once.
    fn set_preview(self: &Rc<Self>, wanted: bool) {
        self.preview.set(wanted);
        self.preview_generation
            .set(self.preview_generation.get().wrapping_add(1));
        self.ui.borrow_mut().preview = Some(wanted);
        self.persist();
        self.stop_preview_poll();
        self.preview_busy.set(false);

        if wanted {
            self.set_preview_controls(true, preview::available());
            self.refresh_preview();
            self.arm_preview_timer();
        } else {
            self.stop_preview_timer();
            self.canvas.clear_preview();
            self.set_preview_controls(false, preview::available());
        }
    }

    /// Keep the switch and Refresh button in step with the controller, even
    /// when a capture fails after the Options page was already built.
    fn set_preview_controls(&self, active: bool, sensitive: bool) {
        let switch = self.preview_switch.borrow().clone();
        let refresh = self.preview_refresh.borrow().clone();

        if let Some(switch) = switch {
            if switch.is_active() != active {
                switch.set_active(active);
            }
            switch.set_sensitive(sensitive);
        }

        if let Some(refresh) = refresh {
            refresh.set_sensitive(active && sensitive);
        }
    }

    fn stop_preview_poll(&self) {
        if let Some(source) = self.preview_poll.borrow_mut().take() {
            source.remove();
        }

        *self.preview_channel.borrow_mut() = None;
    }

    fn preview_failed(self: &Rc<Self>, error: &str) {
        self.preview.set(false);
        self.preview_generation
            .set(self.preview_generation.get().wrapping_add(1));
        self.preview_busy.set(false);
        self.stop_preview_timer();
        self.stop_preview_poll();
        self.canvas.clear_preview();
        self.ui.borrow_mut().preview = Some(false);
        self.persist();
        self.set_preview_controls(false, preview::available());
        eprintln!("vindauga: screen preview unavailable: {error}");
        self.set_banner(
            BannerKind::Error,
            &format!(
                "The screens could not be captured: {error}.  Install grim for \
                 screen contents, or leave the canvas's wallpaper in place."
            ),
            false,
            false,
        );
    }

    fn finish_preview(
        self: &Rc<Self>,
        generation: u64,
        result: Result<preview::CaptureBytes, String>,
    ) {
        self.preview_busy.set(false);
        self.window.set_cursor_from_name(None);

        if generation != self.preview_generation.get() || !self.preview.get() {
            return;
        }

        match result {
            Ok(bytes) => {
                let mut captures = preview::Captures::default();

                for (connector, png) in bytes.images {
                    match preview::decode(&png) {
                        Ok(surface) => {
                            captures.surfaces.insert(connector, surface);
                        }
                        Err(error) => captures.failures.push(format!("{connector}: {error}")),
                    }
                }

                captures.failures.extend(bytes.failures);

                if captures.surfaces.is_empty() && !captures.failures.is_empty() {
                    self.preview_failed(&captures.failures.join("; "));

                    return;
                }

                self.canvas.set_preview(captures.surfaces);

                if !captures.failures.is_empty() {
                    self.set_banner(
                        BannerKind::Info,
                        &format!(
                            "Some displays could not be captured: {}.",
                            captures.failures.join("; ")
                        ),
                        false,
                        false,
                    );
                }
            }
            Err(error) => self.preview_failed(&error),
        }
    }

    /// Keep the canvas's captures roughly current while the window is the one
    /// being used.  This is a still every five seconds, not a screencopy video:
    /// it costs a grim process, so it stops when the preview is off and skips
    /// frames while a layout is being edited or a banner is asking a question.
    fn arm_preview_timer(self: &Rc<Self>) {
        self.stop_preview_timer();

        if !self.preview.get() {
            return;
        }

        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_seconds_local(5, move || {
            let Some(app) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };

            if !app.preview.get() {
                return glib::ControlFlow::Break;
            }

            if app.window.is_active() && !app.banner.visible() && !app.editor.borrow().is_dirty() {
                app.refresh_preview();
            }

            glib::ControlFlow::Continue
        });

        *self.preview_source.borrow_mut() = Some(source);
    }

    fn stop_preview_timer(&self) {
        if let Some(source) = self.preview_source.borrow_mut().take() {
            source.remove();
        }
    }

    /// Ask a worker for stills.  grim is a separate process and a 4K capture is
    /// not instant, so the wait belongs off the GTK thread: the window, the
    /// Keep/Revert countdown and the rest of the interface stay responsive even
    /// when a compositor never answers.
    fn refresh_preview(self: &Rc<Self>) {
        if !self.preview.get() || self.preview_busy.get() {
            return;
        }

        let connectors: Vec<String> = self
            .editor
            .borrow()
            .outputs
            .iter()
            .filter(|output| output.enabled)
            .map(|output| output.connector.clone())
            .collect();

        if connectors.is_empty() {
            self.canvas.clear_preview();

            return;
        }

        let generation = self.preview_generation.get().wrapping_add(1);
        let (sender, receiver) = mpsc::channel();

        self.preview_generation.set(generation);
        self.preview_busy.set(true);
        *self.preview_channel.borrow_mut() = Some(receiver);
        self.window.set_cursor_from_name(Some("progress"));

        std::thread::spawn(move || {
            let _ = sender.send((generation, preview::capture(&connectors)));
        });

        let weak = Rc::downgrade(self);
        let source = glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(app) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let received = {
                let channel = app.preview_channel.borrow();

                channel.as_ref().map(|receiver| receiver.try_recv())
            };

            match received {
                Some(Ok((generation, result))) => {
                    *app.preview_channel.borrow_mut() = None;
                    *app.preview_poll.borrow_mut() = None;
                    app.finish_preview(generation, result);

                    glib::ControlFlow::Break
                }
                Some(Err(TryRecvError::Empty)) => glib::ControlFlow::Continue,
                Some(Err(TryRecvError::Disconnected)) | None => {
                    *app.preview_channel.borrow_mut() = None;
                    *app.preview_poll.borrow_mut() = None;
                    app.preview_busy.set(false);
                    app.window.set_cursor_from_name(None);

                    glib::ControlFlow::Break
                }
            }
        });

        *self.preview_poll.borrow_mut() = Some(source);
    }

    /// Make the accepted layout what the window shows.  It is not written to
    /// layout.json until Keep: a countdown that ends in Revert, or a window
    /// closed mid-countdown, must not become the next login's arrangement.
    /// The transaction file is what lets the next start put the previous
    /// arrangement back in the second case.  A profile Apply and a Revert both
    /// go through here, so the canvas, the sheet and the Apply button cannot
    /// drift away from the compositor.
    fn adopt_applied(&self, layout: Layout) {
        self.editor.borrow_mut().adopt(layout.clone());
        self.editor.borrow_mut().save_applied(layout);
    }

    /// Keep is the consent that makes the arrangement the login layout.  It
    /// writes the layout the backend accepted, not later edits made while the
    /// countdown was still on screen.
    fn keep_applied(self: &Rc<Self>, message: &str) {
        self.cancel_auto_apply();

        if self.transaction.borrow().pending().is_none() {
            self.banner.stop_timer();
            self.set_banner(
                BannerKind::Error,
                "There is no applied arrangement to keep.",
                false,
                false,
            );

            return;
        }

        // Mark the decision before writing the layout.  A crash from here on
        // is completed as a Keep by the next window or by `vindauga rescue`,
        // never mistaken for an abandoned apply that should be reverted.
        if let Err(error) = self.transaction.borrow_mut().mark_keeping() {
            self.banner.stop_timer();
            self.set_banner(
                BannerKind::Error,
                &format!(
                    "{message}  The Keep could not be recorded safely: {error}.  The \
                     arrangement is still applied, not saved."
                ),
                false,
                true,
            );

            return;
        }

        self.banner.stop_timer();
        self.banner.revealer.set_reveal_child(false);

        match self
            .transaction
            .borrow_mut()
            .complete_keep("kept from the window")
        {
            Ok(()) => {
                let message = self.maybe_enable_login_restore(message);

                self.set_banner(BannerKind::Success, &message, false, false);
            }
            Err(error) => self.set_banner(
                BannerKind::Error,
                &format!(
                    "The Keep is recorded, but the arrangement could not be saved for the next \
                     login: {error}.  Run “vindauga rescue” to finish saving it."
                ),
                false,
                false,
            ),
        }
    }

    /// The first Keep installs the login restore as well, so remembering a
    /// layout takes no second trip to Options.  The choice is recorded before
    /// the attempt: turning the feature off afterwards is respected, and a
    /// failed attempt is not retried on every Apply.
    fn maybe_enable_login_restore(self: &Rc<Self>, message: &str) -> String {
        if self.ui.borrow().login_restore_offered.unwrap_or(false) {
            return message.to_owned();
        }

        self.ui.borrow_mut().login_restore_offered = Some(true);
        self.persist();

        if autostart::status().enabled {
            return message.to_owned();
        }

        // A build in target/ is not a path the next login can rely on.  Leave
        // it to a person who has installed the binary to turn this on.
        let Some(executable) = autostart::executable_for_login() else {
            return format!(
                "{message}  Install vindauga to a stable path, then turn on Restore at login in Options."
            );
        };

        match autostart::enable(&executable, false) {
            Ok(_) => {
                format!("{message}  Restore at login is on; Options → Startup can turn it off.")
            }
            Err(error) => {
                eprintln!("vindauga: could not enable login restore: {error}");

                format!(
                    "{message}  Turn on Restore at login in Options to keep it across restarts."
                )
            }
        }
    }

    fn confirm(self: &Rc<Self>, message: &str) {
        let seconds = self.settings.borrow().confirm_seconds;

        if seconds == 0 {
            self.keep_applied(message);

            return;
        }

        self.set_banner(
            BannerKind::Info,
            &format!("{message} Reverting in {seconds}s — press Keep to keep it."),
            true,
            true,
        );
        self.countdown(seconds);
    }

    fn countdown(self: &Rc<Self>, seconds: u32) {
        self.banner.stop_timer();
        self.banner.keep.set_visible(true);
        self.banner.revert.set_visible(true);

        let weak = Rc::downgrade(self);
        // The banner has already shown the first whole second; the first tick
        // is one second from now, so fifteen seconds must not become sixteen.
        let remaining = Cell::new(seconds.saturating_sub(1));

        let source = glib::timeout_add_seconds_local(1, move || {
            let Some(app) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let left = remaining.get();

            if left == 0 {
                app.revert();

                return glib::ControlFlow::Break;
            }

            remaining.set(left - 1);
            app.banner.label.set_text(&format!(
                "Layout applied. Reverting in {left}s — press Keep to keep it, or Revert now."
            ));

            glib::ControlFlow::Continue
        });

        *self.banner.source.borrow_mut() = Some(source);
    }

    fn revert(self: &Rc<Self>) {
        self.cancel_auto_apply();
        self.banner.stop_timer();

        if self.transaction.borrow().before().is_none() {
            self.banner.revealer.set_reveal_child(false);

            return;
        }

        let layout = self
            .transaction
            .borrow()
            .before()
            .cloned()
            .expect("the transaction still holds the before arrangement");
        let outputs = match self.backend.borrow_mut().outputs() {
            Ok(outputs) => outputs,
            Err(error) => {
                self.set_banner(
                    BannerKind::Error,
                    &format!(
                        "Could not read the displays before reverting: {error}.  Nothing was \
                         changed."
                    ),
                    false,
                    true,
                );

                return;
            }
        };
        let present = layout.present(&outputs);

        if present.is_empty() {
            self.set_banner(
                BannerKind::Error,
                "None of the displays in the previous arrangement is connected; nothing was \
                 changed.  Use “vindauga rescue --discard” to abandon the transaction.",
                false,
                true,
            );

            return;
        }

        let missing: Vec<String> = layout
            .iter()
            .filter(|(connector, _)| !outputs.iter().any(|output| &output.connector == *connector))
            .map(|(connector, _)| connector.clone())
            .collect();

        // Mark the decision before touching the compositor.  If the process
        // stops during the Revert, the next start repeats the same restore.
        if let Err(error) = self.transaction.borrow_mut().mark_reverting() {
            self.set_banner(
                BannerKind::Error,
                &format!(
                    "Could not record the Revert safely: {error}.  The displays were not changed."
                ),
                false,
                true,
            );

            return;
        }

        let result = self.backend.borrow_mut().apply(&present);

        match result {
            Ok(()) => {
                self.reload_outputs();
                self.adopt_applied(present);

                let saved = self
                    .transaction
                    .borrow_mut()
                    .complete_revert("reverted from the window");

                self.sync_all();

                match saved {
                    Ok(()) => {
                        let message = if missing.is_empty() {
                            "Reverted to the previous arrangement.".to_owned()
                        } else {
                            format!(
                                "Reverted the connected displays; not connected: {}.",
                                missing.join(", ")
                            )
                        };

                        self.set_banner(BannerKind::Success, &message, false, false);
                    }
                    Err(error) => self.set_banner(
                        BannerKind::Error,
                        &format!(
                            "Reverted to the previous arrangement, but could not save it for \
                             the next login: {error}.  Run “vindauga rescue” to retry."
                        ),
                        false,
                        true,
                    ),
                }
            }
            Err(error) => self.set_banner(
                BannerKind::Error,
                &format!(
                    "Could not revert: {error}.  The displays still have the new \
                     arrangement; try again when the session has settled."
                ),
                false,
                true,
            ),
        }
    }

    fn apply_profile(self: &Rc<Self>, name: &str) {
        // A profile is a transaction; a timer from an earlier edit must not
        // apply the editor layout while the confirmation dialog is open.
        self.cancel_auto_apply();

        let reported = {
            let mut backend = self.backend.borrow_mut();

            backend.outputs()
        };
        let outputs = match reported {
            Ok(outputs) => {
                self.editor.borrow_mut().reload(outputs.clone());
                self.sync_all();

                outputs
            }
            Err(error) => {
                self.profile_error(
                    "Cannot read the displays",
                    &format!("The profile was not applied: {error}"),
                );

                return;
            }
        };
        let plan = {
            let settings = self.settings.borrow();
            let Some(profile) = settings.profile(name) else {
                self.set_banner(
                    BannerKind::Error,
                    &format!("There is no profile called “{name}”."),
                    false,
                    false,
                );

                return;
            };

            profile::preflight(profile, &outputs)
        };

        if let Some(reason) = &plan.blocked {
            self.profile_error(
                &format!("Cannot apply profile “{name}”"),
                &format!(
                    "{reason}\n\nPreflight:\n{}\n\nNo changes were made.",
                    plan.report_lines().join("\n")
                ),
            );

            return;
        }

        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message(format!("Apply profile “{name}”?"))
            .detail(plan.report_lines().join("\n"))
            .buttons(["Cancel", "Apply"])
            .cancel_button(0)
            .default_button(1)
            .build();
        let name = name.to_owned();
        let weak = Rc::downgrade(self);

        dialog.choose(
            Some(&self.window),
            None::<&gtk::gio::Cancellable>,
            move |choice| {
                if matches!(choice, Ok(1))
                    && let Some(app) = weak.upgrade()
                {
                    app.commit_profile(&name, plan);
                }
            },
        );
    }

    fn commit_profile(self: &Rc<Self>, name: &str, plan: ProfilePlan) {
        // Keep the previous transaction so a refusal or a fully restored
        // failure can put it back; a stale countdown still owns that undo.
        let previous = self.transaction.borrow().record().cloned();
        let backend = self.backend.borrow().kind().name().to_owned();

        if let Err(error) =
            self.transaction
                .borrow_mut()
                .begin(&backend, plan.before.clone(), plan.layout.clone())
        {
            self.profile_error(
                &format!("Cannot apply profile “{name}”"),
                &format!(
                    "The profile was not applied: the recovery record could not be written: \
                     {error}"
                ),
            );

            return;
        }

        let result = {
            let mut backend = self.backend.borrow_mut();

            profile::apply_plan(&mut **backend, &plan)
        };

        match result {
            Ok(_) => {
                if let Err(error) = self.transaction.borrow_mut().mark_applied() {
                    eprintln!("vindauga: could not update the apply transaction: {error}");
                }

                // The new profile is a new transaction; a countdown left over
                // from the arrangement it replaces must not revert it later.
                self.banner.stop_timer();
                self.cancel_auto_apply();

                let message = if plan.missing_optional.is_empty() {
                    format!("Profile “{name}” applied.")
                } else {
                    format!(
                        "Profile “{name}” applied; optional, not connected: {}.",
                        plan.missing_optional.join(", ")
                    )
                };

                self.after_apply(plan.layout, &message);
            }
            Err(failure @ ApplyFailure::Refused(_)) => {
                // Nothing reached the compositor, so a previous Keep/Revert
                // countdown is still the only undo for what is on screen.
                let restore = self.transaction.borrow_mut().restore(previous);
                let detail = match restore {
                    Ok(()) => format!("{}\n\nNo changes were made.", failure.message()),
                    Err(error) => format!(
                        "{}\n\nNo changes were made, but the previous recovery record could \
                         not be restored: {error}",
                        failure.message()
                    ),
                };

                self.profile_error(&format!("Cannot apply profile “{name}”"), &detail);
            }
            Err(failure @ ApplyFailure::Failed { .. }) => {
                self.cancel_auto_apply();

                match &failure {
                    ApplyFailure::Failed {
                        rollback: Rollback::Restored,
                        before,
                        ..
                    } => {
                        // The previous arrangement is back on screen.  If it
                        // was still inside a Keep/Revert countdown, that
                        // countdown is valid again and must not be removed by
                        // a failed attempt to replace it.  Reloading keeps
                        // edits the person had not applied yet.
                        let had_countdown = self.banner.counting_down();
                        let restored = self.transaction.borrow_mut().restore(previous);

                        if !had_countdown {
                            self.banner.stop_timer();
                        }

                        if let Err(error) = &restored {
                            eprintln!(
                                "vindauga: the previous recovery record could not be restored: \
                                 {error}"
                            );
                        }

                        self.reload_outputs();
                        // The compositor is back on the restored arrangement;
                        // record that baseline without replacing any edits
                        // the person has not applied yet.
                        self.editor.borrow_mut().save_applied(before.clone());
                        self.sync_all();

                        if had_countdown {
                            self.profile_error(
                                &format!("Profile “{name}” could not be applied"),
                                &format!(
                                    "{}.  The previous arrangement was restored, so the earlier \
                                     Keep/Revert countdown is still running.",
                                    failure.message()
                                ),
                            );
                        } else {
                            self.set_banner(
                                BannerKind::Error,
                                &format!("Profile “{name}”: {}.", failure.message()),
                                false,
                                false,
                            );
                        }
                    }
                    ApplyFailure::Failed { .. } => {
                        // The new transaction remains the only undo: its
                        // "before" arrangement is what the failed profile was
                        // trying to replace.
                        self.banner.stop_timer();
                        self.set_banner(
                            BannerKind::Error,
                            &format!(
                                "Profile “{name}”: {}.  Revert tries the previous \
                                 arrangement again.",
                                failure.message()
                            ),
                            false,
                            true,
                        );
                        self.banner.dismiss.set_visible(true);
                    }
                    ApplyFailure::Refused(_) => unreachable!(),
                }
            }
        }
    }

    fn profile_error(&self, message: &str, detail: &str) {
        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message(message)
            .detail(detail)
            .buttons(["Close"])
            .build();

        dialog.show(Some(&self.window));
    }

    fn persist(&self) {
        let settings = self.settings.borrow().clone();
        let selected = self.editor.borrow().selected.clone();
        let mut ui = self.ui.borrow_mut();

        ui.remember(&settings);
        ui.selected = selected;
        ui.save();
    }

    fn apply_appearance(self: &Rc<Self>) {
        let palette = {
            let settings = self.settings.borrow();

            style::palette(settings.theme, &settings.accent)
        };

        *self.palette.borrow_mut() = palette.clone();
        style::reload(&self.provider, &palette);
        self.canvas.refresh();
        self.sync_swatches();
        self.persist();
    }

    fn set_theme(self: &Rc<Self>, theme: Theme) {
        self.settings.borrow_mut().theme = theme;
        self.apply_appearance();
    }

    fn set_accent(self: &Rc<Self>, accent: &str) {
        let Some(colour) = crate::normalize_colour(accent) else {
            self.set_banner(
                BannerKind::Error,
                "That is not a colour.  Use a hex value such as #7aa2f7, or a name such as gold.",
                false,
                false,
            );

            return;
        };

        self.settings.borrow_mut().accent = colour;
        self.apply_appearance();

        if let Some(entry) = self.accent_entry.borrow().as_ref() {
            entry.set_text(&self.settings.borrow().accent);
        }
    }

    fn sync_swatches(&self) {
        let accent = self.settings.borrow().accent.clone();

        for (colour, button) in self.swatches.borrow().iter() {
            if *colour == accent {
                button.add_css_class("selected");
            } else {
                button.remove_css_class("selected");
            }
        }
    }

    fn open_config(self: &Rc<Self>) {
        let path = self.config_path.clone();

        if !path.exists()
            && let Err(error) = settings::create_example(&path)
        {
            self.set_banner(BannerKind::Error, &error, false, false);

            return;
        }

        let uri = format!("file://{}", path.display());

        if let Err(error) =
            gtk::gio::AppInfo::launch_default_for_uri(&uri, None::<&gtk::gio::AppLaunchContext>)
        {
            self.set_banner(
                BannerKind::Error,
                &format!("Could not open {}: {error}", path.display()),
                false,
                false,
            );
        }
    }

    fn about(self: &Rc<Self>) {
        let about = gtk::AboutDialog::new();

        about.set_program_name(Some("vindauga"));
        about.set_version(Some(VERSION));
        about.set_comments(Some(
            "A display configuration studio for Wayland desktops: arrange, scale, rotate \
             and set the mode of every monitor, from a window configured in GNU Guile Scheme.",
        ));
        about.set_website(Some("https://github.com/jjba23/vindauga"));
        about.set_website_label("github.com/jjba23/vindauga");
        about.set_copyright(Some("© 2026 Josep Bigorra"));
        about.set_license_type(gtk::License::MitX11);
        about.set_transient_for(Some(&self.window));
        about.set_modal(true);
        about.present();
    }

    fn rebuild_list(self: &Rc<Self>) {
        clear(&self.list);

        let (outputs, screens, selected) = {
            let editor = self.editor.borrow();

            (
                editor.outputs.clone(),
                editor.screens(),
                editor.selected.clone(),
            )
        };

        if outputs.is_empty() {
            self.list.append(&cards::empty(
                "No displays",
                "The compositor did not report any outputs.  Press Refresh when one is connected.",
            ));

            return;
        }

        let order: Vec<String> = screens
            .iter()
            .map(|screen| screen.connector.clone())
            .collect();

        for (fallback, output) in outputs.iter().enumerate() {
            let state = self
                .editor
                .borrow()
                .resolved(&output.connector)
                .unwrap_or_else(|| output.state());
            let number = order
                .iter()
                .position(|connector| *connector == output.connector)
                .map(|position| position + 1)
                .unwrap_or(order.len() + fallback + 1);
            let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 11);
            let preview = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let badge = gtk::Label::new(Some(&number.to_string()));
            let text = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let name = label(&output.connector, "display-name");
            let subtitle = {
                let detail = if output.make_and_model().is_empty() {
                    output.description.clone()
                } else {
                    output.make_and_model()
                };

                label(
                    &if detail.is_empty() {
                        "Display".to_owned()
                    } else {
                        detail
                    },
                    "display-detail",
                )
            };
            let detail = if state.enabled {
                let mode = state
                    .mode
                    .as_ref()
                    .map(Mode::describe)
                    .unwrap_or_else(|| "Preferred mode".to_owned());

                format!("{mode} · {:.2}×", state.scale)
            } else {
                "Off — settings are kept".to_owned()
            };
            let detail = label(&detail, "display-detail");
            let status = if state.enabled {
                chip("On", false)
            } else {
                let chip = chip("Off", false);

                chip.add_css_class("off");
                chip
            };

            row_box.add_css_class("display-row");
            row_box.set_cursor_from_name(Some("pointer"));
            row_box.set_tooltip_text(Some(&format!(
                "{}  ·  {}",
                output.connector,
                output.title()
            )));
            badge.add_css_class("display-number");
            badge.set_halign(gtk::Align::Center);
            badge.set_valign(gtk::Align::Center);
            badge.set_xalign(0.5);
            preview.add_css_class("display-preview");
            preview.set_size_request(44, 31);
            preview.set_valign(gtk::Align::Center);
            preview.append(&badge);
            text.set_hexpand(true);
            text.set_valign(gtk::Align::Center);
            text.append(&name);
            text.append(&subtitle);
            text.append(&detail);
            row_box.append(&preview);
            row_box.append(&text);
            row_box.append(&status);

            if selected.as_deref() == Some(output.connector.as_str()) {
                row_box.add_css_class("selected");
            }

            if !state.enabled {
                row_box.set_opacity(0.62);
            }

            let gesture = gtk::GestureClick::new();
            let weak = Rc::downgrade(self);
            let connector = output.connector.clone();

            gesture.connect_released(move |_, _, _, _| {
                if let Some(app) = weak.upgrade() {
                    app.select(&connector);
                }
            });
            row_box.add_controller(gesture);
            self.list.append(&row_box);
        }
    }

    fn rebuild_details(self: &Rc<Self>) {
        clear(&self.details);

        let selected = {
            let editor = self.editor.borrow();

            (
                editor.selected_output().cloned(),
                editor
                    .selected
                    .clone()
                    .and_then(|connector| editor.resolved(&connector)),
            )
        };

        let (Some(output), Some(state)) = selected else {
            self.details.append(&cards::empty(
                "No display selected",
                "Pick a display from the list to change its mode, scale or rotation.",
            ));

            return;
        };

        let (features, origin, backend, show_all_modes) = {
            let editor = self.editor.borrow();

            (
                editor.features,
                editor.origin(),
                editor.backend.clone(),
                editor.show_all_modes,
            )
        };
        let connector = output.connector.clone();

        self.details
            .append(&self.hero(&output, &state, origin.as_deref() == Some(&connector)));
        self.details
            .append(&self.mode_card(&output, &state, show_all_modes));
        self.details.append(&self.scale_card(&output, &state));
        self.details.append(&self.rotation_card(&output, &state));
        self.details
            .append(&self.vrr_card(&output, &state, features.vrr, features.vrr_on_demand));
        self.details.append(&self.position_card(
            &output,
            &state,
            origin.as_deref() == Some(&connector),
        ));
        self.details
            .append(&self.info_card(&output, &state, &backend));
    }

    fn hero(
        self: &Rc<Self>,
        output: &Output,
        state: &crate::model::State,
        origin: bool,
    ) -> gtk::Box {
        let (card, body) = cards::card();
        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        card.add_css_class("display-hero");
        title_row.append(&label(&output.title(), "display-title"));
        title_row.append(&chip(&output.connector, false));

        if origin {
            title_row.append(&chip("Origin", true));
        }

        if !state.enabled {
            let off = chip("Off", false);

            off.add_css_class("off");
            title_row.append(&off);
        }

        body.append(&title_row);

        let subtitle = if output.make_and_model().is_empty() {
            format!("{} modes reported", output.modes.len())
        } else {
            format!(
                "{} · {} modes reported",
                output.make_and_model(),
                output.modes.len()
            )
        };

        body.append(&wrapped(&subtitle, "card-subtitle"));

        let enabled = gtk::Switch::new();

        enabled.set_active(state.enabled);
        enabled.set_valign(gtk::Align::Center);

        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();

        enabled.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                app.editor
                    .borrow_mut()
                    .set_enabled(&connector, switch.is_active());
                app.touched();
            }
        });
        body.append(&row(
            "Enabled",
            Some("A display that is off keeps its settings and stops drawing."),
            &enabled,
        ));

        card
    }

    fn mode_card(
        self: &Rc<Self>,
        output: &Output,
        state: &crate::model::State,
        show_all: bool,
    ) -> gtk::Box {
        let (card, body) = titled_card(
            "Mode",
            Some("The resolution the panel runs at, and the rate it refreshes."),
        );
        let resolutions = self.editor.borrow().resolutions(&output.connector);
        let current = state
            .mode
            .as_ref()
            .map(|mode| (mode.width, mode.height))
            .or_else(|| {
                output
                    .current
                    .as_ref()
                    .map(|mode| (mode.width, mode.height))
            });
        let labels: Vec<String> = if resolutions.is_empty() {
            vec!["No modes available".to_owned()]
        } else {
            resolutions
                .iter()
                .map(|(width, height)| {
                    let preferred = output
                        .modes_at(*width, *height)
                        .iter()
                        .any(|mode| mode.preferred);

                    if preferred {
                        format!("{width} × {height}  (recommended)")
                    } else {
                        format!("{width} × {height}")
                    }
                })
                .collect()
        };
        let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let resolution = gtk::DropDown::from_strings(&refs);
        let selected = current
            .and_then(|current| {
                resolutions
                    .iter()
                    .position(|candidate| *candidate == current)
            })
            .unwrap_or(0) as u32;

        resolution.set_selected(selected);
        resolution.set_sensitive(!resolutions.is_empty());

        let data = Rc::new(resolutions);
        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();

        resolution.connect_selected_notify(move |dropdown| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let index = dropdown.selected() as usize;

            if let Some((width, height)) = data.get(index) {
                app.editor
                    .borrow_mut()
                    .set_resolution(&connector, *width, *height);
                app.touched();
            }
        });
        body.append(&row("Resolution", None, &resolution));

        let resolution_now = current.unwrap_or((0, 0));
        let modes =
            self.editor
                .borrow()
                .rates(&output.connector, resolution_now.0, resolution_now.1);
        let rate_labels: Vec<String> = if modes.is_empty() {
            vec!["—".to_owned()]
        } else {
            modes
                .iter()
                .map(|mode| {
                    if mode.preferred {
                        format!("{}  (preferred)", mode.rate_label())
                    } else {
                        mode.rate_label()
                    }
                })
                .collect()
        };
        let rate_refs: Vec<&str> = rate_labels.iter().map(String::as_str).collect();
        let refresh = gtk::DropDown::from_strings(&rate_refs);
        let chosen = state
            .mode
            .as_ref()
            .and_then(|mode| {
                modes
                    .iter()
                    .position(|candidate| candidate.refresh_mhz == mode.refresh_mhz)
            })
            .or_else(|| modes.iter().position(|mode| mode.preferred))
            .unwrap_or(0) as u32;

        refresh.set_selected(chosen);
        refresh.set_sensitive(modes.len() > 1);

        let data = Rc::new(modes);
        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();

        refresh.connect_selected_notify(move |dropdown| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let index = dropdown.selected() as usize;

            if let Some(mode) = data.get(index).cloned() {
                app.editor.borrow_mut().set_mode(&connector, mode);
                app.touched();
            }
        });
        body.append(&row("Refresh rate", None, &refresh));

        let preferred = output.modes.iter().find(|mode| mode.preferred).cloned();
        let recommended = gtk::Button::with_label("Use recommended");

        recommended.add_css_class("pill");
        recommended.set_sensitive(preferred.is_some());
        recommended.set_tooltip_text(Some(
            "Choose the resolution and rate the panel reports as preferred",
        ));

        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();
        let preferred_mode = preferred.clone();

        recommended.connect_clicked(move |_| {
            let Some(mode) = preferred_mode.clone() else {
                return;
            };

            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().set_mode(&connector, mode);
                app.touched();
            }
        });
        body.append(&row(
            "Default for display",
            Some("Return to the mode the panel itself recommends."),
            &recommended,
        ));

        let show = gtk::Switch::new();
        let weak = Rc::downgrade(self);

        show.set_active(show_all);
        show.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().show_all_modes = switch.is_active();
                app.touched();
            }
        });
        body.append(&row(
            "Show all resolutions",
            Some("Include 640 × 480 and the other modes a modern panel is not for."),
            &show,
        ));
        body.append(&cards::separator());
        body.append(&info("Current mode", &state.describe()));

        card
    }

    fn scale_card(self: &Rc<Self>, output: &Output, state: &crate::model::State) -> gtk::Box {
        let (card, body) = titled_card(
            "Scale",
            Some(
                "How large the interface looks.  2× doubles it; fractional factors are honoured when the compositor supports them.",
            ),
        );
        let presets = segmented();
        let mut first: Option<gtk::ToggleButton> = None;

        for preset in SCALE_PRESETS {
            let button = gtk::ToggleButton::with_label(&format!("{}%", (preset * 100.0).round()));

            button.add_css_class("pill");

            if let Some(first) = &first {
                button.set_group(Some(first));
            } else {
                first = Some(button.clone());
            }

            button.set_active((state.scale - preset).abs() < 0.001);

            let weak = Rc::downgrade(self);
            let connector = output.connector.clone();

            button.connect_toggled(move |button| {
                if !button.is_active() {
                    return;
                }

                if let Some(app) = weak.upgrade() {
                    app.editor.borrow_mut().set_scale(&connector, preset);
                    app.touched();
                }
            });
            presets.append(&button);
        }

        body.append(&row("Preset", None, &presets));

        let slider_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let slider = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.5, 4.0, 0.05);
        let value = label(&format!("{:.2}×", state.scale), "value");
        let looks = label("", "row-subtitle");
        let (width, height) = state.logical_size();

        looks.set_text(&format!("Looks like {width} × {height}"));

        slider.set_draw_value(false);
        slider.set_hexpand(true);
        slider.set_value(state.scale);
        slider_row.append(&slider);
        slider_row.append(&value);

        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();
        let value_for_slider = value.clone();
        let looks_for_slider = looks.clone();

        slider.connect_value_changed(move |slider| {
            let scale = slider.value();

            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().set_scale(&connector, scale);
                value_for_slider.set_text(&format!("{scale:.2}×"));

                if let Some((width, height)) = app.editor.borrow().looks_like(&connector) {
                    looks_for_slider.set_text(&format!("Looks like {width} × {height}"));
                }

                app.touched_live();
            }
        });
        body.append(&row("Custom", None, &slider_row));

        let looks_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        looks_row.append(&label("Logical size", "row-title"));
        looks_row.append(&looks);

        body.append(&looks_row);

        card
    }

    fn rotation_card(self: &Rc<Self>, output: &Output, state: &crate::model::State) -> gtk::Box {
        let (card, body) = titled_card(
            "Rotation",
            Some("Turn the panel with the desk, or flip it for a projector."),
        );
        let group = segmented();
        let mut first: Option<gtk::ToggleButton> = None;

        for degrees in [0_u16, 90, 180, 270] {
            let button = gtk::ToggleButton::with_label(&format!("{degrees}°"));

            button.add_css_class("pill");

            if let Some(first) = &first {
                button.set_group(Some(first));
            } else {
                first = Some(button.clone());
            }

            button.set_active(state.transform.degrees() == degrees);

            let weak = Rc::downgrade(self);
            let connector = output.connector.clone();

            button.connect_toggled(move |button| {
                if !button.is_active() {
                    return;
                }

                if let Some(app) = weak.upgrade() {
                    let transform = app
                        .editor
                        .borrow()
                        .state(&connector)
                        .map(|state| state.transform.rotated(degrees))
                        .unwrap_or(Transform::Normal);

                    app.editor.borrow_mut().set_transform(&connector, transform);
                    app.touched();
                }
            });
            group.append(&button);
        }

        body.append(&row("Orientation", None, &group));

        let flip = gtk::Switch::new();
        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();
        let degrees = state.transform.degrees();

        flip.set_active(state.transform.is_flipped());
        flip.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                let transform = Transform::Normal
                    .rotated(degrees)
                    .with_flipped(switch.is_active());

                app.editor.borrow_mut().set_transform(&connector, transform);
                app.touched();
            }
        });
        body.append(&row(
            "Mirror horizontally",
            Some("Reflect the picture left to right; the rotation is kept."),
            &flip,
        ));

        card
    }

    fn vrr_card(
        self: &Rc<Self>,
        output: &Output,
        state: &crate::model::State,
        backend_vrr: bool,
        on_demand: bool,
    ) -> gtk::Box {
        let (card, body) = titled_card(
            "Variable refresh rate",
            Some("Late frames wait for the panel instead of the panel waiting for them."),
        );

        if !backend_vrr || !output.vrr_supported {
            let reason = if !backend_vrr {
                "This compositor's display protocol has no adaptive-sync control."
            } else {
                "This display does not report variable refresh rate support."
            };

            body.append(&wrapped(reason, "row-subtitle"));

            return card;
        }

        let labels: Vec<&str> = if on_demand {
            vec!["Off", "Always on", "On demand"]
        } else {
            vec!["Off", "Always on"]
        };
        let dropdown = gtk::DropDown::from_strings(&labels);
        let selected = match state.vrr {
            Vrr::Off => 0,
            Vrr::On => 1,
            Vrr::OnDemand => {
                if on_demand {
                    2
                } else {
                    1
                }
            }
        };

        dropdown.set_selected(selected);

        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();

        dropdown.connect_selected_notify(move |dropdown| {
            let vrr = match dropdown.selected() {
                1 => Vrr::On,
                2 => Vrr::OnDemand,
                _ => Vrr::Off,
            };

            if let Some(app) = weak.upgrade() {
                app.editor.borrow_mut().set_vrr(&connector, vrr);
                app.touched();
            }
        });
        body.append(&row(
            "Mode",
            if on_demand {
                Some(
                    "On demand lets a game ask for it, which keeps the desktop's own frame pacing.",
                )
            } else {
                None
            },
            &dropdown,
        ));

        card
    }

    fn position_card(
        self: &Rc<Self>,
        output: &Output,
        state: &crate::model::State,
        origin: bool,
    ) -> gtk::Box {
        let (card, body) = titled_card(
            "Position",
            Some(
                "The display at 0, 0 anchors the arrangement.  Drag it on the canvas, or type exact coordinates.",
            ),
        );
        let coordinates = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let x = gtk::SpinButton::with_range(-100_000.0, 100_000.0, 1.0);
        let y = gtk::SpinButton::with_range(-100_000.0, 100_000.0, 1.0);

        x.set_width_chars(6);
        y.set_width_chars(6);
        x.set_value(f64::from(state.position.0));
        y.set_value(f64::from(state.position.1));
        coordinates.append(&x);
        coordinates.append(&label("×", "row-subtitle"));
        coordinates.append(&y);

        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();
        let x_for = x.clone();
        let y_for = y.clone();

        x.connect_value_changed(move |_| {
            if let Some(app) = weak.upgrade() {
                let position = (x_for.value() as i32, y_for.value() as i32);

                app.editor.borrow_mut().set_position(&connector, position);
                app.touched_live();
            }
        });

        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();
        let x_for = x.clone();
        let y_for = y.clone();

        y.connect_value_changed(move |_| {
            if let Some(app) = weak.upgrade() {
                let position = (x_for.value() as i32, y_for.value() as i32);

                app.editor.borrow_mut().set_position(&connector, position);
                app.touched_live();
            }
        });
        body.append(&row(
            "Coordinates",
            Some("Logical pixels, from the top-left of the desk."),
            &coordinates,
        ));

        let make_origin = gtk::Button::with_label("Make origin");
        let weak = Rc::downgrade(self);
        let connector = output.connector.clone();

        make_origin.add_css_class("pill");
        make_origin.set_sensitive(!origin);
        make_origin.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade()
                && app.editor.borrow_mut().set_origin(&connector)
            {
                app.touched();
                app.set_banner(
                    BannerKind::Info,
                    &format!("{connector} is now the origin display."),
                    false,
                    false,
                );
            }
        });
        body.append(&row(
            "Origin",
            Some(if origin {
                "This display is at 0, 0."
            } else {
                "Move this display to 0, 0 and carry the others with it."
            }),
            &make_origin,
        ));

        card
    }

    fn info_card(&self, output: &Output, state: &crate::model::State, backend: &str) -> gtk::Box {
        let (card, body) = titled_card("This display", None);

        body.append(&info("Connector", &output.connector));

        if !output.description.is_empty() {
            body.append(&info("Description", &output.description));
        }

        if let Some((width, height)) = output.physical_mm {
            let diagonal = (f64::from(width).powi(2) + f64::from(height).powi(2)).sqrt() / 25.4;

            body.append(&info(
                "Physical size",
                &format!("{width} × {height} mm  ({diagonal:.1}″)"),
            ));
        }

        let (width, height) = state.logical_size();

        body.append(&info("Logical size", &format!("{width} × {height}")));
        body.append(&info("Modes", &output.modes.len().to_string()));

        if let Some(serial) = &output.serial {
            body.append(&info("Serial", serial));
        }

        body.append(&cards::separator());
        body.append(&info("Backend", backend));

        card
    }

    fn rebuild_profiles(self: &Rc<Self>) {
        clear(&self.profiles);

        let (profiles, outputs) = {
            let settings = self.settings.borrow();
            let outputs = self.editor.borrow().outputs.clone();

            (settings.profiles.clone(), outputs)
        };
        if profiles.is_empty() {
            self.profiles.append(&cards::empty(
                "No profiles yet",
                "Add a (profile …) form to settings.scm, or capture the arrangement below and paste it there.",
            ));
        }

        for profile in &profiles {
            let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
            let heading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let plan = profile::preflight(profile, &outputs);

            card.add_css_class("profile-card");

            heading.append(&label(&profile.name, "display-title"));

            if profile.disable_others {
                heading.append(&chip("Owns the desk", false));
            }

            if let Some(reason) = &plan.blocked {
                let chip = chip("Blocked", false);

                chip.add_css_class("off");
                chip.set_tooltip_text(Some(reason));
                heading.append(&chip);
            } else if !plan.missing_optional.is_empty() {
                let chip = chip(
                    &format!(
                        "{} optional, not connected",
                        plan.missing_optional.join(", ")
                    ),
                    false,
                );

                chip.add_css_class("off");
                heading.append(&chip);
            } else {
                heading.append(&chip("Ready", true));
            }

            card.append(&heading);

            let mut described = Vec::new();

            for display in &profile.displays {
                let mut parts = vec![display.connector.clone()];

                if display.required {
                    parts.push("required".to_owned());
                }

                match &display.mode {
                    Some(crate::ModeChoice::Auto) => parts.push("auto".to_owned()),
                    Some(crate::ModeChoice::Fixed(mode)) => parts.push(mode.describe()),
                    None => {}
                }

                if let Some(scale) = display.scale {
                    parts.push(format!("{scale}×"));
                }

                if let Some(transform) = display.transform {
                    parts.push(transform.label().to_owned());
                }

                if let Some(position) = display.position {
                    parts.push(format!("at {}, {}", position.0, position.1));
                }

                if display.enabled == Some(false) {
                    parts.push("off".to_owned());
                }

                described.push(parts.join(" · "));
            }

            let summary = if described.is_empty() {
                "Every display keeps what it has.".to_owned()
            } else {
                described.join("\n")
            };
            let summary = wrapped(&summary, "row-subtitle");

            summary.set_margin_top(2);
            card.append(&summary);

            let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);

            actions.set_margin_top(4);

            let apply = gtk::Button::with_label("Apply");
            let copy = gtk::Button::with_label("Copy as Scheme");
            let weak = Rc::downgrade(self);
            let name = profile.name.clone();

            apply.add_css_class("suggested-action");
            apply.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.apply_profile(&name);
                }
            });

            let weak = Rc::downgrade(self);
            let text = profile_as_scheme(profile);

            copy.add_css_class("pill");
            copy.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.window.clipboard().set_text(&text);
                    app.set_banner(
                        BannerKind::Info,
                        "Profile copied.  Paste it into the (list …) of your settings file.",
                        false,
                        false,
                    );
                }
            });
            actions.append(&apply);
            actions.append(&copy);
            card.append(&actions);
            self.profiles.append(&card);
        }

        let (capture_card, capture_body) = titled_card(
            "Capture this arrangement",
            Some(
                "The layout on screen becomes a profile you can paste into settings.scm and apply at login.",
            ),
        );
        let name_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let name = gtk::Entry::new();
        let copy = gtk::Button::with_label("Copy profile");

        name.set_placeholder_text(Some("captured"));
        name.set_hexpand(true);
        copy.add_css_class("pill");
        name_row.append(&name);
        name_row.append(&copy);

        let weak = Rc::downgrade(self);

        copy.connect_clicked(move |_| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let named = name.text();
            let named = if named.trim().is_empty() {
                "captured".to_owned()
            } else {
                named.trim().to_owned()
            };
            let text = {
                let editor = app.editor.borrow();

                settings::layout_as_profile(&editor.resolved_layout(), &editor.outputs, &named)
            };

            app.window.clipboard().set_text(&text);
            app.set_banner(
                BannerKind::Info,
                &format!(
                    "Profile “{named}” copied.  Paste it into the (list …) of {}.",
                    app.config_path.display()
                ),
                false,
                false,
            );
        });
        capture_body.append(&name_row);
        self.profiles.append(&capture_card);

        let button = gtk::Button::with_label("Open settings file");
        let weak = Rc::downgrade(self);

        button.add_css_class("pill");
        button.set_halign(gtk::Align::Start);
        button.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.open_config();
            }
        });
        self.profiles.append(&button);
    }

    fn build_options(self: &Rc<Self>) {
        clear(&self.options);

        let settings = self.settings.borrow().clone();

        let (appearance, body) = titled_card(
            "Appearance",
            Some("The window follows the desktop unless you choose otherwise."),
        );
        let theme = gtk::DropDown::from_strings(&["Follow the desktop", "Dark", "Light"]);

        theme.set_selected(match settings.theme {
            Theme::Auto => 0,
            Theme::Dark => 1,
            Theme::Light => 2,
        });

        let weak = Rc::downgrade(self);

        theme.connect_selected_notify(move |dropdown| {
            if let Some(app) = weak.upgrade() {
                app.set_theme(match dropdown.selected() {
                    1 => Theme::Dark,
                    2 => Theme::Light,
                    _ => Theme::Auto,
                });
            }
        });
        body.append(&row("Theme", None, &theme));

        let swatches = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let mut buttons = Vec::new();

        for (colour, class) in SWATCHES {
            let button = gtk::Button::new();

            button.add_css_class("swatch");
            button.add_css_class(class);
            button.set_tooltip_text(Some(colour));

            if settings.accent == colour {
                button.add_css_class("selected");
            }

            let weak = Rc::downgrade(self);

            button.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.set_accent(colour);
                }
            });
            buttons.push((colour.to_owned(), button.clone()));
            swatches.append(&button);
        }

        let accent_entry = gtk::Entry::new();

        accent_entry.set_text(&settings.accent);
        accent_entry.set_width_chars(9);
        accent_entry.set_placeholder_text(Some("#7aa2f7"));

        let weak = Rc::downgrade(self);
        let entry = accent_entry.clone();

        accent_entry.connect_activate(move |_| {
            if let Some(app) = weak.upgrade() {
                app.set_accent(&entry.text());
            }
        });
        swatches.append(&accent_entry);
        body.append(&row("Accent", None, &swatches));

        *self.swatches.borrow_mut() = buttons;
        *self.accent_entry.borrow_mut() = Some(accent_entry);
        self.options.append(&appearance);

        let (behaviour, body) =
            titled_card("Behaviour", Some("What the window remembers between runs."));
        let snap = gtk::Switch::new();

        snap.set_active(settings.snap);

        let weak = Rc::downgrade(self);

        snap.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                app.settings.borrow_mut().snap = switch.is_active();
                app.persist();
            }
        });
        body.append(&row(
            "Snap to other displays",
            Some("Edges latch together while a display is dragged."),
            &snap,
        ));

        let grid = gtk::SpinButton::with_range(0.0, 64.0, 1.0);

        grid.set_value(f64::from(settings.grid));
        grid.set_width_chars(4);

        let weak = Rc::downgrade(self);

        grid.connect_value_changed(move |spin| {
            if let Some(app) = weak.upgrade() {
                app.settings.borrow_mut().grid = spin.value() as u32;
                app.persist();
            }
        });
        body.append(&row(
            "Grid",
            Some("Logical pixels a display falls onto; 0 turns the grid off."),
            &grid,
        ));

        let confirm = gtk::SpinButton::with_range(0.0, 120.0, 1.0);

        confirm.set_value(f64::from(settings.confirm_seconds));
        confirm.set_width_chars(4);

        let weak = Rc::downgrade(self);

        confirm.connect_value_changed(move |spin| {
            if let Some(app) = weak.upgrade() {
                app.settings.borrow_mut().confirm_seconds = spin.value() as u32;
                app.persist();
            }
        });
        body.append(&row(
            "Keep a new layout for",
            Some("Seconds before an applied arrangement is reverted unless it is kept; 0 keeps it at once."),
            &confirm,
        ));

        let identify = gtk::SpinButton::with_range(1.0, 30.0, 1.0);

        identify.set_value(f64::from(settings.identify_seconds));
        identify.set_width_chars(4);

        let weak = Rc::downgrade(self);

        identify.connect_value_changed(move |spin| {
            if let Some(app) = weak.upgrade() {
                app.settings.borrow_mut().identify_seconds = spin.value() as u32;
                app.persist();
            }
        });
        body.append(&row(
            "Identify for",
            Some("Seconds a number stays on each screen."),
            &identify,
        ));

        let show = gtk::Switch::new();

        show.set_active(settings.show_all_modes);

        let weak = Rc::downgrade(self);

        show.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                app.settings.borrow_mut().show_all_modes = switch.is_active();
                app.editor.borrow_mut().show_all_modes = switch.is_active();
                app.persist();
                app.touched();
            }
        });
        body.append(&row(
            "Show every mode by default",
            Some("Start the resolution list with 640 × 480 and its neighbours visible."),
            &show,
        ));

        let auto = gtk::Switch::new();

        auto.set_active(self.auto_apply.get());

        let weak = Rc::downgrade(self);

        auto.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                app.set_auto_apply(switch.is_active());
            }
        });
        body.append(&row(
            "Apply changes automatically",
            Some("Apply 0.9 seconds after an edit stops.  The Keep/Revert countdown still runs, so a layout that makes the screen unusable can still be undone."),
            &auto,
        ));
        self.options.append(&behaviour);

        let (canvas_card, body) = titled_card(
            "Canvas",
            Some("The arrangement's backdrop, and what a display shows inside it."),
        );
        let grim = preview::available();
        let preview_switch = gtk::Switch::new();

        preview_switch.set_active(self.preview.get());
        preview_switch.set_sensitive(grim);

        let refresh = gtk::Button::with_label("Refresh preview");

        refresh.add_css_class("pill");
        refresh.set_sensitive(grim && self.preview.get());
        *self.preview_switch.borrow_mut() = Some(preview_switch.clone());
        *self.preview_refresh.borrow_mut() = Some(refresh.clone());

        let weak = Rc::downgrade(self);
        let refresh_for_switch = refresh.clone();
        let switch_for_result = preview_switch.clone();

        preview_switch.connect_active_notify(move |switch| {
            if let Some(app) = weak.upgrade() {
                app.set_preview(switch.is_active());
                refresh_for_switch.set_sensitive(switch.is_active());

                if switch.is_active() && !app.preview.get() {
                    switch_for_result.set_active(false);
                }
            }
        });

        let weak = Rc::downgrade(self);

        refresh.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.refresh_preview();
            }
        });
        body.append(&row(
            "Show screen contents",
            Some(if grim {
                "Capture each display with grim and draw it inside its bezel.  Off by default; it refreshes every five seconds while this window is active, and Refresh takes one now."
            } else {
                "Install grim to draw each display's own contents inside its bezel."
            }),
            &preview_switch,
        ));

        let preview_actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        preview_actions.append(&refresh);
        body.append(&preview_actions);
        self.options.append(&canvas_card);

        let (startup_card, body) = titled_card(
            "Startup",
            Some("Restore the last kept arrangement when this graphical session starts."),
        );
        let current = autostart::status();
        let restore = gtk::Switch::new();
        let startup_detail = wrapped(&current.describe(), "row-subtitle");

        restore.set_active(current.enabled);
        restore.set_tooltip_text(Some("Install a login restore for this user"));
        startup_detail.set_margin_top(4);
        body.append(&row(
            "Restore my layout at login",
            Some("Uses a systemd user service when available, or the session's autostart folder."),
            &restore,
        ));
        body.append(&startup_detail);

        let weak = Rc::downgrade(self);
        let detail = startup_detail.clone();

        restore.connect_state_set(move |_, wanted| {
            let Some(app) = weak.upgrade() else {
                return glib::Propagation::Stop;
            };
            let result = if wanted {
                let Some(executable) = autostart::executable_for_login() else {
                    app.set_banner(
                        BannerKind::Error,
                        "vindauga is running from a build or package-store path that the next login \
                         cannot rely on.  Install it to a stable path first.",
                        false,
                        false,
                    );

                    return glib::Propagation::Stop;
                };

                autostart::enable(&executable, false)
            } else {
                autostart::disable(false)
            };

            match result {
                Ok(status) => {
                    app.ui.borrow_mut().login_restore_offered = Some(true);
                    app.persist();
                    detail.set_text(&status.describe());
                    app.set_banner(
                        BannerKind::Info,
                        if wanted {
                            "Restore at login is on.  The last kept arrangement will be applied when the session starts."
                        } else {
                            "Restore at login is off.  The saved layout is kept for a manual restore."
                        },
                        false,
                        false,
                    );
                    glib::Propagation::Proceed
                }
                Err(error) => {
                    app.set_banner(
                        BannerKind::Error,
                        &format!("Could not change login restore: {error}"),
                        false,
                        false,
                    );
                    glib::Propagation::Stop
                }
            }
        });
        self.options.append(&startup_card);

        let (session, body) = titled_card("Session", Some("What this program is talking to."));
        let (backend, features) = {
            let editor = self.editor.borrow();

            (editor.backend.clone(), editor.features)
        };

        body.append(&info("Backend", &backend));
        body.append(&info(
            "Variable refresh rate",
            if features.vrr {
                if features.vrr_on_demand {
                    "on, off and on demand"
                } else {
                    "on and off"
                }
            } else {
                "not offered by this compositor"
            },
        ));
        body.append(&info("Profiles", &settings.profiles.len().to_string()));
        body.append(&info(
            "Settings file",
            &self.config_path.display().to_string(),
        ));

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);

        buttons.set_margin_top(8);

        let open = gtk::Button::with_label("Open settings file");
        let about = gtk::Button::with_label("About vindauga");
        let weak = Rc::downgrade(self);

        open.add_css_class("pill");
        open.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.open_config();
            }
        });

        let weak = Rc::downgrade(self);

        about.add_css_class("pill");
        about.connect_clicked(move |_| {
            if let Some(app) = weak.upgrade() {
                app.about();
            }
        });
        buttons.append(&open);
        buttons.append(&about);
        body.append(&buttons);
        self.options.append(&session);
        self.sync_swatches();
    }
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);

    button.add_css_class("flat");
    button.set_tooltip_text(Some(tooltip));

    button
}

/// A scrollable page with standard margins.
fn scrollable(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    let scroll = gtk::ScrolledWindow::new();
    let holder = gtk::Box::new(gtk::Orientation::Vertical, 0);

    holder.set_hexpand(true);
    holder.set_margin_top(18);
    holder.set_margin_bottom(18);
    holder.set_margin_start(20);
    holder.set_margin_end(20);
    holder.append(child);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_child(Some(&holder));

    scroll
}

/// Access to the real window for the headless GTK integration test.  It is
/// feature-gated so the normal library API never exposes the window's private
/// state.
#[cfg(feature = "ui-tests")]
#[path = "window/test_support.rs"]
pub mod test_support;
