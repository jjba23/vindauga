// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The command line.
//!
//! With no command the window opens.  Everything the window can do can also be
//! done from a script: `list` reports the outputs, `dump` prints the
//! arrangement as a profile, `apply` and `restore` put one back, `save` keeps
//! the arrangement that is on screen, and `identify` paints a number on every
//! screen.  The window is the pleasant way; the commands are the reliable one,
//! and the one a login script can call.

use std::path::{Path, PathBuf};

use gtk::glib;

use vindauga::backend::{self, Backend, Kind};
use vindauga::editor::Editor;
use vindauga::model::{Layout, Mode, Output};
use vindauga::settings::{self, Config};
use vindauga::state::{SavedLayout, UiState, layout_path};
use vindauga::ui;
use vindauga::{Settings, VERSION};

const HELP: &str = "\
vindauga — a display configuration studio for Wayland

Usage:
  vindauga [options]                 open the window
  vindauga list                      print the outputs
  vindauga dump                      print the arrangement as a profile
  vindauga apply [PROFILE]           apply a profile from settings.scm
  vindauga save                      save the arrangement on screen
  vindauga restore [PROFILE]         restore a saved arrangement or profile
  vindauga autostart [ACTION]        restore at login: status, enable or disable
  vindauga identify                  put a number on every display
  vindauga profiles                  list the profiles in settings.scm
  vindauga config                    print the effective settings

Options:
  --config PATH         read PATH instead of $XDG_CONFIG_HOME/vindauga/settings.scm
  --backend NAME        niri or wlr; chosen automatically by default
  --json                print machine-readable output where it applies
  --dry-run, -n         print what would be applied, without applying it
  --name NAME           the name for dump or save (default: captured)
  --profile NAME        the profile for apply or restore
  --if-present          restore succeeds quietly when nothing is saved
  --print-config        the same as `vindauga config`
  -h, --help            this page
  -V, --version         the version

Autostart actions:
  status (default)      show whether login restore is installed
  enable                install and enable it for this user
  disable               remove it

Examples:
  vindauga                          arrange, then press Apply and Keep
  vindauga dump                     print the arrangement as a profile form
  vindauga apply desk                put the desk profile back
  vindauga restore                  what the last Keep saved, at login
  vindauga identify                 find out which screen is DP-1
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Ui,
    List,
    Dump,
    Apply,
    Restore,
    Save,
    Identify,
    Profiles,
    Config,
    Autostart,
    Help,
    Version,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutostartAction {
    Status,
    Enable,
    Disable,
}

impl AutostartAction {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "status" | "show" => Some(Self::Status),
            "enable" | "on" | "install" => Some(Self::Enable),
            "disable" | "off" | "remove" => Some(Self::Disable),
            _ => None,
        }
    }
}

struct Options {
    config: Option<PathBuf>,
    backend: Option<Kind>,
    json: bool,
    dry_run: bool,
    if_present: bool,
    print_config: bool,
    name: Option<String>,
    profile: Option<String>,
    autostart: Option<AutostartAction>,
    command: Command,
}

fn main() -> glib::ExitCode {
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("vindauga: {error}");

            glib::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<glib::ExitCode, String> {
    let options = parse()?;

    match options.command {
        Command::Help => {
            print!("{HELP}");

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Version => {
            println!("vindauga {VERSION}");

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Config => {
            let path = options
                .config
                .clone()
                .unwrap_or_else(settings::default_config_path);
            let settings = command_settings(&path)?;

            print_config(&path, &settings, options.json);

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Profiles => {
            let path = options
                .config
                .clone()
                .unwrap_or_else(settings::default_config_path);
            let settings = command_settings(&path)?;

            print_profiles(&path, &settings, options.json);

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Ui => {
            let path = options
                .config
                .clone()
                .unwrap_or_else(settings::default_config_path);
            let (settings, notice) = load_settings(&path);
            let backend = match backend::open(options.backend) {
                Ok(backend) => backend,
                Err(error) => {
                    // A session without a display protocol still gets a window
                    // that says what was looked for; a terminal that cannot open
                    // a window gets the same sentence on stderr.
                    let message = format!("{error}");

                    eprintln!("vindauga: {message}");

                    return Ok(ui::run_unavailable(message));
                }
            };

            Ok(ui::run(settings, backend, UiState::load(), path, notice))
        }
        Command::List => {
            let mut backend = open_backend(options.backend)?;
            let kind = backend.kind();
            let outputs = backend.outputs().map_err(|error| error.to_string())?;

            print_outputs(kind.name(), &outputs, options.json)?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Dump => {
            let mut backend = open_backend(options.backend)?;
            let name = options.name.as_deref().unwrap_or("captured");

            dump(&mut *backend, name, options.json)?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Save => {
            let mut backend = open_backend(options.backend)?;
            let name = options.name.as_deref().unwrap_or("captured");

            save(&mut *backend, name, options.dry_run, options.json)?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Apply => {
            let path = options
                .config
                .clone()
                .unwrap_or_else(settings::default_config_path);
            let settings = command_settings(&path)?;
            let mut backend = open_backend(options.backend)?;

            apply_profile(
                &settings,
                &mut *backend,
                options.profile.as_deref(),
                options.dry_run,
            )?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Restore => {
            let path = options
                .config
                .clone()
                .unwrap_or_else(settings::default_config_path);
            let settings = command_settings(&path)?;

            // A login service must not fail just because a fresh account has
            // nothing saved.  Check that before opening the compositor socket:
            // on a slow login the socket may not be there yet either.
            if options.if_present
                && options.profile.is_none()
                && settings.default_profile.is_none()
                && SavedLayout::load().is_none()
            {
                println!(
                    "Nothing is saved at {} yet; leaving the displays as they are.",
                    layout_path().display()
                );

                return Ok(glib::ExitCode::SUCCESS);
            }

            let mut backend = open_backend(options.backend)?;

            restore(
                &settings,
                &mut *backend,
                options.profile.as_deref(),
                options.dry_run,
                options.if_present,
            )?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Autostart => {
            let action = options.autostart.unwrap_or(AutostartAction::Status);

            match action {
                AutostartAction::Status => {
                    print_autostart(&vindauga::autostart::status(), options.json);
                }
                AutostartAction::Enable => {
                    let executable =
                        vindauga::autostart::executable_for_login().ok_or_else(|| {
                            "vindauga is running from a build or package-store path that the next \
                         login cannot rely on; install it to a stable path first"
                                .to_owned()
                        })?;
                    let status = vindauga::autostart::enable(&executable, options.dry_run)?;

                    if !options.dry_run {
                        print_autostart(&status, options.json);
                    }
                }
                AutostartAction::Disable => {
                    let status = vindauga::autostart::disable(options.dry_run)?;

                    if !options.dry_run {
                        // A CLI disable is a choice too: the first Keep in the
                        // window must not quietly turn the service back on.
                        let mut ui = UiState::load();

                        ui.login_restore_offered = Some(true);
                        ui.save();
                        print_autostart(&status, options.json);
                    }
                }
            }

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Identify => {
            let path = options
                .config
                .clone()
                .unwrap_or_else(settings::default_config_path);
            let (settings, notice) = load_settings(&path);

            if let Some(notice) = notice {
                eprintln!("vindauga: {notice}");
            }

            let mut backend = open_backend(options.backend)?;
            let outputs = backend.outputs().map_err(|error| error.to_string())?;
            let enabled: Vec<Output> = outputs
                .into_iter()
                .filter(|output| output.enabled)
                .collect();

            if enabled.is_empty() {
                return Err("there is no enabled display to identify".to_owned());
            }

            Ok(vindauga::identify::run(
                enabled,
                settings.identify_seconds,
                settings.theme,
                settings.accent,
            ))
        }
    }
}

fn parse() -> Result<Options, String> {
    let mut options = Options {
        config: None,
        backend: None,
        json: false,
        dry_run: false,
        if_present: false,
        print_config: false,
        name: None,
        profile: None,
        autostart: None,
        command: Command::Ui,
    };
    let mut command: Option<Command> = None;
    let mut arguments = std::env::args().skip(1);

    while let Some(argument) = arguments.next() {
        if let Some(value) = argument.strip_prefix("--config=") {
            options.config = Some(PathBuf::from(value));

            continue;
        }

        if let Some(value) = argument.strip_prefix("--backend=") {
            options.backend = Some(parse_backend(value)?);

            continue;
        }

        if let Some(value) = argument.strip_prefix("--name=") {
            options.name = Some(value.to_owned());

            continue;
        }

        if let Some(value) = argument.strip_prefix("--profile=") {
            options.profile = Some(value.to_owned());

            continue;
        }

        match argument.as_str() {
            "--config" => {
                options.config = Some(PathBuf::from(value(&mut arguments, "--config")?));
            }
            "--backend" => {
                let chosen = value(&mut arguments, "--backend")?;

                options.backend = Some(parse_backend(&chosen)?);
            }
            "--name" => options.name = Some(value(&mut arguments, "--name")?),
            "--profile" => options.profile = Some(value(&mut arguments, "--profile")?),
            "--json" => options.json = true,
            "--dry-run" | "-n" => options.dry_run = true,
            "--if-present" => options.if_present = true,
            "--print-config" => options.print_config = true,
            "-h" | "--help" => set_command(&mut command, Command::Help)?,
            "-V" | "--version" => set_command(&mut command, Command::Version)?,
            "ui" | "open" | "window" => set_command(&mut command, Command::Ui)?,
            "list" | "ls" => set_command(&mut command, Command::List)?,
            "dump" => set_command(&mut command, Command::Dump)?,
            "apply" => set_command(&mut command, Command::Apply)?,
            "restore" => set_command(&mut command, Command::Restore)?,
            "save" => set_command(&mut command, Command::Save)?,
            "identify" | "id" => set_command(&mut command, Command::Identify)?,
            "profiles" => set_command(&mut command, Command::Profiles)?,
            "config" => set_command(&mut command, Command::Config)?,
            "autostart" | "startup" => set_command(&mut command, Command::Autostart)?,
            other if other.starts_with('-') => {
                return Err(format!("unknown option “{other}”.  Try “vindauga --help”."));
            }
            other => {
                let profile_command =
                    matches!(command, Some(Command::Apply) | Some(Command::Restore));
                let autostart_command = matches!(command, Some(Command::Autostart));

                if profile_command && options.profile.is_none() {
                    options.profile = Some(other.to_owned());
                } else if autostart_command && options.autostart.is_none() {
                    options.autostart = Some(AutostartAction::parse(other).ok_or_else(|| {
                        format!(
                            "unknown autostart action “{other}”.  Use “status”, “enable” or \
                             “disable”."
                        )
                    })?);
                } else if command.is_none() {
                    return Err(format!(
                        "unknown command “{other}”.  Try “vindauga --help”."
                    ));
                } else {
                    return Err(format!("unexpected argument “{other}”"));
                }
            }
        }
    }

    if options.print_config {
        match command {
            None | Some(Command::Config) => command = Some(Command::Config),
            Some(_) => {
                return Err("--print-config cannot be combined with another command".to_owned());
            }
        }
    }

    options.command = command.unwrap_or(Command::Ui);

    Ok(options)
}

fn set_command(slot: &mut Option<Command>, command: Command) -> Result<(), String> {
    match slot {
        Some(existing) if *existing != command => {
            Err("only one command can be given at a time".to_owned())
        }
        _ => {
            *slot = Some(command);

            Ok(())
        }
    }
}

fn value(arguments: &mut impl Iterator<Item = String>, option: &str) -> Result<String, String> {
    arguments
        .next()
        .ok_or_else(|| format!("{option} needs a value"))
}

fn parse_backend(value: &str) -> Result<Kind, String> {
    Kind::parse(value).ok_or_else(|| format!("unknown backend “{value}”.  Use “niri” or “wlr”."))
}

fn open_backend(preference: Option<Kind>) -> Result<Box<dyn Backend>, String> {
    backend::open(preference).map_err(|error| error.to_string())
}

/// The settings file, or the defaults with the reason they were not read.
///
/// The window still opens when a settings file is broken: a display program
/// that refuses to start because of an accent typo is worse than one that says
/// what the typo was and lets it be fixed.
fn load_settings(path: &Path) -> (Settings, Option<String>) {
    match Config::open() {
        Ok(config) => match config.read_optional(path) {
            Ok(settings) => (settings, None),
            Err(error) => (Settings::default(), Some(error)),
        },
        Err(error) => (Settings::default(), Some(error)),
    }
}

/// Settings for a command that cannot do its job with the defaults when the
/// file it was pointed at is broken.  The window deliberately opens anyway;
/// `config`, `profiles`, `apply` and `restore` must not report success for a
/// file that failed to load.
fn command_settings(path: &Path) -> Result<Settings, String> {
    let (settings, notice) = load_settings(path);

    match notice {
        Some(error) => Err(error),
        None => Ok(settings),
    }
}

fn print_outputs(backend: &str, outputs: &[Output], json: bool) -> Result<(), String> {
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(outputs)
                .map_err(|error| format!("could not write JSON: {error}"))?
        );

        return Ok(());
    }

    if outputs.is_empty() {
        println!("No outputs reported by {backend}.");

        return Ok(());
    }

    println!(
        "Backend: {backend} · {} display{}",
        outputs.len(),
        if outputs.len() == 1 { "" } else { "s" }
    );
    println!(
        "{:<12} {:<27} {:<6} {:>12} {:<4} DESCRIPTION",
        "CONNECTOR", "MODE", "SCALE", "POSITION", "ON"
    );

    for output in outputs {
        let mode = output
            .effective_mode()
            .map(Mode::describe)
            .unwrap_or_else(|| "preferred".to_owned());
        let position = format!("{},{}", output.position.0, output.position.1);

        println!(
            "{:<12} {:<27} {:<6.2} {:>12} {:<4} {}",
            output.connector,
            mode,
            output.scale,
            position,
            if output.enabled { "yes" } else { "no" },
            output.title()
        );
    }

    Ok(())
}

fn dump(backend: &mut dyn Backend, name: &str, json: bool) -> Result<(), String> {
    let features = backend.features();
    let kind = backend.kind();
    let outputs = backend.outputs().map_err(|error| error.to_string())?;
    let editor = Editor::new(outputs, features, kind.name());
    let layout = editor.resolved_layout();

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&layout)
                .map_err(|error| format!("could not write JSON: {error}"))?
        );
    } else {
        print!(
            "{}",
            settings::layout_as_profile(&layout, &editor.outputs, name)
        );
    }

    Ok(())
}

fn save(backend: &mut dyn Backend, name: &str, dry: bool, json: bool) -> Result<(), String> {
    let kind = backend.kind();
    let outputs = backend.outputs().map_err(|error| error.to_string())?;
    let mut layout = Layout::new();

    for output in &outputs {
        layout.insert(output.connector.clone(), output.state());
    }

    if dry {
        print!("{}", settings::layout_as_profile(&layout, &outputs, name));

        return Ok(());
    }

    let saved = SavedLayout::new(kind.name(), layout);

    saved.save()?;

    if json {
        println!(
            "{}",
            serde_json::json!({
                "path": layout_path(),
                "backend": kind.name(),
            })
        );
    } else {
        println!("Saved the arrangement to {}.", layout_path().display());
    }

    Ok(())
}

fn apply_profile(
    settings: &Settings,
    backend: &mut dyn Backend,
    requested: Option<&str>,
    dry: bool,
) -> Result<(), String> {
    let name = requested
        .map(str::to_owned)
        .or_else(|| settings.default_profile.clone())
        .or_else(|| {
            settings
                .profiles
                .first()
                .map(|profile| profile.name.clone())
        })
        .ok_or_else(|| {
            "no profile to apply: name one, or add (profile \"name\" …) to settings.scm".to_owned()
        })?;
    let profile = settings
        .profile(&name)
        .ok_or_else(|| format!("there is no profile called “{name}”"))?;
    let outputs = backend.outputs().map_err(|error| error.to_string())?;
    let (layout, missing) = profile.resolve(&outputs);

    if !missing.is_empty() {
        eprintln!("vindauga: not connected: {}", missing.join(", "));
    }

    if dry {
        println!("Would apply profile “{name}”:");

        print_layout(&layout);

        return Ok(());
    }

    backend
        .apply(&layout)
        .map_err(|error| format!("could not apply “{name}”: {error}"))?;
    remember_layout(backend, &layout);
    println!("Applied profile “{name}”.");

    Ok(())
}

fn restore(
    settings: &Settings,
    backend: &mut dyn Backend,
    requested: Option<&str>,
    dry: bool,
    if_present: bool,
) -> Result<(), String> {
    if let Some(name) = requested {
        return apply_profile(settings, backend, Some(name), dry);
    }

    if let Some(name) = settings.default_profile.as_deref() {
        return apply_profile(settings, backend, Some(name), dry);
    }

    let saved = match SavedLayout::load() {
        Some(saved) => saved,
        None if if_present => {
            println!(
                "Nothing is saved at {} yet; leaving the displays as they are.",
                layout_path().display()
            );

            return Ok(());
        }
        None => {
            return Err(format!(
                "nothing is saved at {}.  Arrange the displays, press Apply and then Keep (or \
                 run “vindauga save” once) to keep the arrangement for the next login.",
                layout_path().display()
            ));
        }
    };
    let outputs = backend.outputs().map_err(|error| error.to_string())?;
    let mut layout = Layout::new();

    for output in &outputs {
        if let Some(state) = saved.layout.get(&output.connector) {
            layout.insert(output.connector.clone(), state.clone());
        }
    }

    if layout.is_empty() {
        if if_present {
            println!(
                "The arrangement saved at {} names no connected display; leaving the displays as they are.",
                layout_path().display()
            );

            return Ok(());
        }

        return Err(format!(
            "the arrangement saved at {} does not name any connected display",
            layout_path().display()
        ));
    }

    let current = backend.kind().name();

    if !saved.backend.is_empty() && saved.backend != current {
        eprintln!(
            "vindauga: the saved arrangement came from {}, this session uses {current}",
            saved.backend
        );
    }

    if dry {
        println!(
            "Would restore the arrangement saved at {}:",
            layout_path().display()
        );

        print_layout(&layout);

        return Ok(());
    }

    backend
        .apply(&layout)
        .map_err(|error| format!("could not restore the arrangement: {error}"))?;
    remember_layout(backend, &layout);
    println!(
        "Restored the arrangement saved at {}.",
        layout_path().display()
    );

    Ok(())
}

/// An Apply from the command line is the same kind of Apply as one from the
/// window: it becomes the arrangement `restore` puts back at login.
fn remember_layout(backend: &dyn Backend, layout: &Layout) {
    let saved = SavedLayout::new(backend.kind().name(), layout.clone());

    if let Err(error) = saved.save() {
        eprintln!("vindauga: {error}");
    }
}

fn print_autostart(status: &vindauga::autostart::Status, json: bool) {
    if json {
        println!(
            "{}",
            serde_json::json!({
                "enabled": status.enabled,
                "method": status.method.key(),
                "label": status.method.label(),
                "path": status.path,
            })
        );

        return;
    }

    println!("Restore at login: {}", status.describe());

    if !status.enabled {
        println!("Run “vindauga autostart enable” to install it.");
    }
}

fn print_layout(layout: &Layout) {
    for (connector, state) in layout.iter() {
        let mode = state
            .mode
            .as_ref()
            .map(Mode::describe)
            .unwrap_or_else(|| "preferred".to_owned());

        println!(
            "  {:<12} {:<27} scale {:<5.2} {} at {}, {}",
            connector,
            mode,
            state.scale,
            state.transform.label(),
            state.position.0,
            state.position.1
        );
    }
}

fn print_config(path: &Path, settings: &Settings, json: bool) {
    if json {
        let profiles: Vec<&str> = settings.profile_names();

        println!(
            "{}",
            serde_json::json!({
                "path": path,
                "present": path.is_file(),
                "theme": settings.theme.name(),
                "accent": settings.accent,
                "snap": settings.snap,
                "grid": settings.grid,
                "confirm_seconds": settings.confirm_seconds,
                "show_all_modes": settings.show_all_modes,
                "identify_seconds": settings.identify_seconds,
                "default_profile": settings.default_profile,
                "profiles": profiles,
            })
        );

        return;
    }

    println!("settings          {}", path.display());
    println!(
        "source            {}",
        if path.is_file() {
            "the file above"
        } else {
            "the built-in defaults (no file yet)"
        }
    );
    println!("theme             {}", settings.theme.name());
    println!("accent            {}", settings.accent);
    println!("snap              {}", yes_no(settings.snap));
    println!("grid              {}", settings.grid);
    println!("confirm-seconds   {}", settings.confirm_seconds);
    println!("show-all-modes    {}", yes_no(settings.show_all_modes));
    println!("identify-seconds  {}", settings.identify_seconds);
    println!(
        "default-profile   {}",
        settings.default_profile.as_deref().unwrap_or("(none)")
    );
    println!(
        "profiles          {}",
        if settings.profiles.is_empty() {
            "(none)".to_owned()
        } else {
            settings.profile_names().join(", ")
        }
    );
}

fn print_profiles(path: &Path, settings: &Settings, json: bool) {
    if json {
        let profiles: Vec<serde_json::Value> = settings
            .profiles
            .iter()
            .map(|profile| {
                serde_json::json!({
                    "name": profile.name,
                    "displays": profile.displays.len(),
                    "disable_others": profile.disable_others,
                })
            })
            .collect();

        println!(
            "{}",
            serde_json::json!({
                "path": path,
                "default": settings.default_profile,
                "profiles": profiles,
            })
        );

        return;
    }

    if settings.profiles.is_empty() {
        println!("No profiles in {}.", path.display());
        println!("Capture one from the Profiles page, or add (profile \"name\" …) to the file.");

        return;
    }

    for profile in &settings.profiles {
        let default = if settings.default_profile.as_deref() == Some(profile.name.as_str()) {
            "  (default)"
        } else {
            ""
        };

        println!(
            "{:<18} {} display{}{}",
            profile.name,
            profile.displays.len(),
            if profile.displays.len() == 1 { "" } else { "s" },
            default
        );
    }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}
