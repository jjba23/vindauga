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
use vindauga::profile;
use vindauga::restore::{self, Outcome, Wait};
use vindauga::settings::{self, Config};
use vindauga::state::{SavedLayout, UiState, layout_path, transaction_path};
use vindauga::transaction::{self, Phase, TransactionStore};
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
  vindauga rescue                    undo an apply that was not kept
  vindauga history                   show settled apply transactions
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
  --if-present          restore waits for saved displays; quiet when nothing is saved
  --force               act on a transaction whose window process is still running
  --discard             rescue throws the transaction away without changing displays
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
  vindauga rescue                   undo an apply left waiting for Keep or Revert
  vindauga history                  see what happened to earlier apply transactions
  vindauga identify                 find out which screen is DP-1
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Command {
    Ui,
    List,
    Dump,
    Apply,
    Restore,
    Rescue,
    History,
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
    force: bool,
    discard: bool,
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
            let mut backend = match backend::open(options.backend) {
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

            let mut notice = notice.map(|text| ui::StartupNotice { text, error: true });

            match transaction::recover_automatic(&mut *backend) {
                Ok(Some(recovery)) => {
                    notice = Some(startup_notice(notice, recovery.message, recovery.error));
                }
                Ok(None) => {}
                Err(error) => {
                    notice = Some(startup_notice(
                        notice,
                        format!(
                            "An unfinished apply transaction could not be read: {error}.  Run \
                             “vindauga rescue” after fixing the state directory."
                        ),
                        true,
                    ));
                }
            }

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

            save(
                &mut *backend,
                name,
                options.dry_run,
                options.json,
                options.force,
            )?;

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
                true,
                options.force,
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
            // on a slow login the socket may not be there yet either.  A file
            // that exists but cannot be read is not "nothing saved": it is
            // reported, because the session was not restored.
            let pending_keep = TransactionStore::open()
                .map(|store| store.phase() == Some(Phase::Keeping))
                .unwrap_or(false);

            if options.if_present
                && options.profile.is_none()
                && settings.default_profile.is_none()
                && !pending_keep
                && SavedLayout::read()?.is_none()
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
                options.force,
            )?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::Rescue => {
            rescue(
                options.backend,
                options.dry_run,
                options.json,
                options.force,
                options.discard,
            )?;

            Ok(glib::ExitCode::SUCCESS)
        }
        Command::History => {
            print_history(options.json)?;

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
        force: false,
        discard: false,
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
            "--force" => options.force = true,
            "--discard" => options.discard = true,
            "--print-config" => options.print_config = true,
            "-h" | "--help" => set_command(&mut command, Command::Help)?,
            "-V" | "--version" => set_command(&mut command, Command::Version)?,
            "ui" | "open" | "window" => set_command(&mut command, Command::Ui)?,
            "list" | "ls" => set_command(&mut command, Command::List)?,
            "dump" => set_command(&mut command, Command::Dump)?,
            "apply" => set_command(&mut command, Command::Apply)?,
            "restore" => set_command(&mut command, Command::Restore)?,
            "rescue" => set_command(&mut command, Command::Rescue)?,
            "history" => set_command(&mut command, Command::History)?,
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

fn save(
    backend: &mut dyn Backend,
    name: &str,
    dry: bool,
    json: bool,
    force: bool,
) -> Result<(), String> {
    let kind = backend.kind();
    let outputs = backend.outputs().map_err(|error| error.to_string())?;
    let layout = Layout::from_outputs(&outputs);

    if dry {
        print!("{}", settings::layout_as_profile(&layout, &outputs, name));

        return Ok(());
    }

    let saved = SavedLayout::new(kind.name(), layout);
    let mut transactions = TransactionStore::open()?;

    ensure_no_live_owner(&transactions, force)?;

    // An interrupted Keep has already been chosen.  Complete it before writing
    // the newer arrangement this save is about.
    if transactions.phase() == Some(Phase::Keeping) {
        transactions.complete_keep("completed before vindauga save")?;
    }

    saved.save()?;

    // Saving is a decision.  A transaction still waiting for Keep or Revert
    // must not undo it at the next window start.
    if transactions.phase().is_some() {
        transactions.settle(transaction::Outcome::Superseded, "vindauga save")?;
    }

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

/// Undo an Apply that never reached Keep or Revert, without opening a window.
///
/// A transaction that was already marked as Keeping is completed rather than
/// undone: the person had already made that decision before the process
/// stopped.
fn rescue(
    preference: Option<Kind>,
    dry: bool,
    json: bool,
    force: bool,
    discard: bool,
) -> Result<(), String> {
    let mut transaction = match TransactionStore::open() {
        Ok(transaction) => transaction,
        Err(error) if discard => {
            let path = transaction_path();

            if !path.exists() {
                return Err(error);
            }

            if !dry {
                std::fs::remove_file(&path)
                    .map_err(|remove| format!("could not discard {}: {remove}", path.display()))?;
            }

            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "pending": true,
                        "action": if dry { "would-discard" } else { "discarded" },
                        "unreadable": true,
                        "path": path,
                    })
                );
            } else if dry {
                println!(
                    "Would discard the unreadable transaction at {} without changing the \
                     displays.",
                    path.display()
                );
            } else {
                println!(
                    "Discarded the unreadable transaction at {}; the displays were left as they \
                     are.",
                    path.display()
                );
            }

            return Ok(());
        }
        Err(error) => return Err(error),
    };

    if discard {
        let report = transaction.discard(dry, force)?;

        return print_rescue(report, json);
    }

    let needs_backend = transaction
        .record()
        .is_some_and(|record| record.phase != Phase::Keeping);
    let recorded_backend = transaction
        .record()
        .and_then(|record| Kind::parse(&record.backend));
    let mut backend = if needs_backend {
        Some(open_backend(preference.or(recorded_backend))?)
    } else {
        None
    };
    let report = match backend.as_mut() {
        Some(backend) => transaction.rescue(Some(&mut **backend), dry, force)?,
        None => transaction.rescue(None, dry, force)?,
    };

    print_rescue(report, json)
}

fn print_rescue(report: Option<transaction::RescueReport>, json: bool) -> Result<(), String> {
    let Some(report) = report else {
        if json {
            println!("{}", serde_json::json!({ "pending": false }));
        } else {
            println!("No unfinished apply transaction.");
        }

        return Ok(());
    };
    let dry = report.dry_run;
    let action = report.action.key(dry);

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "pending": true,
                "id": report.id,
                "backend": report.backend,
                "phase": report.phase.key(),
                "action": action,
                "dry_run": dry,
                "started_at": report.started_at,
                "layout": &report.layout,
                "missing": &report.missing,
            }))
            .map_err(|error| format!("could not write JSON: {error}"))?
        );

        return Ok(());
    }

    if report.action == transaction::RescueAction::Discarded {
        if dry {
            println!(
                "Would discard transaction {} without changing the displays.",
                report.id
            );
        } else {
            println!(
                "Discarded transaction {}; the displays were left as they are.",
                report.id
            );
        }

        return Ok(());
    }

    match report.action {
        transaction::RescueAction::Kept if dry => {
            println!("Would finish the interrupted Keep and save this arrangement:");
            print_layout(&report.layout);
        }
        transaction::RescueAction::Kept => {
            println!(
                "Finished the interrupted Keep; the arrangement is now saved for the next login."
            );
        }
        transaction::RescueAction::Restored if dry => {
            println!(
                "Would restore the arrangement from before transaction {}:",
                report.id
            );
            print_layout(&report.layout);
            print_missing(&report.missing);
        }
        transaction::RescueAction::Restored => {
            println!(
                "Restored the arrangement from before transaction {}:",
                report.id
            );
            print_layout(&report.layout);
            print_missing(&report.missing);
        }
        transaction::RescueAction::Discarded => {
            println!(
                "Discarded transaction {}; the displays were left as they are.",
                report.id
            );
        }
    }

    Ok(())
}

fn print_missing(missing: &[String]) {
    if !missing.is_empty() {
        println!("  Not connected, so not restored: {}.", missing.join(", "));
    }
}

fn startup_notice(
    existing: Option<ui::StartupNotice>,
    message: String,
    error: bool,
) -> ui::StartupNotice {
    match existing {
        Some(existing) => ui::StartupNotice {
            text: format!("{}\n{message}", existing.text),
            error: existing.error || error,
        },
        None => ui::StartupNotice {
            text: message,
            error,
        },
    }
}

fn apply_profile(
    settings: &Settings,
    backend: &mut dyn Backend,
    requested: Option<&str>,
    dry: bool,
    remember: bool,
    force: bool,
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
    let plan = profile::preflight(profile, &outputs);

    println!("Profile “{name}” preflight:");

    for line in plan.report_lines() {
        println!("  {line}");
    }

    if let Some(reason) = &plan.blocked {
        return Err(format!("profile “{name}” was not applied: {reason}"));
    }

    if dry {
        println!("Would apply profile “{name}”.");

        return Ok(());
    }

    let action = if remember {
        "vindauga apply"
    } else {
        "vindauga restore"
    };
    let mut transactions = TransactionStore::open()?;

    supersede_pending(&mut transactions, action, force)?;
    transactions.begin(
        backend.kind().name(),
        Layout::from_outputs(&outputs),
        plan.layout.clone(),
    )?;

    match profile::apply_plan(backend, &plan) {
        Ok(_) => {
            transactions.mark_applied()?;

            if remember {
                // `apply` is a Keep: write the arrangement before settling, so
                // a process that stops during the save can finish it next time.
                transactions.mark_keeping()?;
                transactions.complete_keep(action)?;
            } else {
                // `restore` only puts a known arrangement back; it must leave
                // the saved file alone.
                transactions.finish(transaction::Outcome::Applied, action)?;
            }
        }
        Err(failure) => {
            match &failure {
                profile::ApplyFailure::Refused(_) => {
                    transactions.finish(
                        transaction::Outcome::Abandoned,
                        "the profile was refused before the compositor was touched",
                    )?;
                }
                profile::ApplyFailure::Failed {
                    rollback: profile::Rollback::Restored,
                    ..
                } => {
                    transactions.finish(
                        transaction::Outcome::Reverted,
                        "the profile failed and the previous arrangement was restored",
                    )?;
                }
                // A failed or unverified rollback is exactly what rescue is
                // for; keep the transaction so the next start can finish it.
                profile::ApplyFailure::Failed { .. } => {}
            }

            return Err(format!("could not apply “{name}”: {}", failure.message()));
        }
    }

    println!("Applied profile “{name}”.");

    Ok(())
}

fn restore(
    settings: &Settings,
    backend: &mut dyn Backend,
    requested: Option<&str>,
    dry: bool,
    if_present: bool,
    force: bool,
) -> Result<(), String> {
    if let Some(name) = requested {
        return apply_profile(settings, backend, Some(name), dry, false, force);
    }

    if let Some(name) = settings.default_profile.as_deref() {
        return apply_profile(settings, backend, Some(name), dry, false, force);
    }

    // An interrupted Keep has already been chosen and may be the layout this
    // restore is about.  Complete it before reading layout.json.
    let mut prepared = if dry {
        None
    } else {
        let mut store = TransactionStore::open()?;

        ensure_no_live_owner(&store, force)?;

        if store.phase() == Some(Phase::Keeping) {
            store.complete_keep("completed before vindauga restore")?;
        }

        Some(store)
    };
    let saved = match SavedLayout::read()? {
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

    if let Some(store) = prepared.as_mut()
        && store.phase().is_some()
    {
        store.settle(transaction::Outcome::Superseded, "vindauga restore")?;
    }

    let current = backend.kind().name();

    if !saved.backend.is_empty() && saved.backend != current {
        eprintln!(
            "vindauga: the saved arrangement came from {}, this session uses {current}",
            saved.backend
        );
    }

    // The wait belongs to the login path: a person running restore at a shell
    // asked for it now, while a login service may start before a dock's heads
    // enumerate.  `--if-present` is what the service always passes.
    let wait = if if_present && !dry {
        Some(Wait::default())
    } else {
        None
    };
    let before = if dry || saved.layout.is_empty() {
        None
    } else {
        Some(backend.outputs().map_err(|error| error.to_string())?)
    };
    let mut transactions = match (prepared, before) {
        (Some(mut store), Some(before)) if !before.is_empty() => {
            store.begin(
                backend.kind().name(),
                Layout::from_outputs(&before),
                saved.layout.clone(),
            )?;
            Some(store)
        }
        _ => None,
    };
    let outcome = restore::restore_saved(&saved.layout, backend, wait, dry)?;
    let path = layout_path();

    // A Complete or Partial restore is a successful explicit decision.  A
    // Fallback is not: leave the transaction so the next start can put the
    // pre-restore arrangement back.
    if !dry
        && matches!(&outcome, Outcome::Complete { .. } | Outcome::Partial { .. })
        && let Some(mut store) = transactions.take()
    {
        store.mark_applied()?;
        store.finish(transaction::Outcome::Applied, "vindauga restore")?;
    }

    match outcome {
        Outcome::Complete { layout } => {
            if dry {
                println!("Would restore the arrangement saved at {}:", path.display());
                print_layout(&layout);
            } else {
                // Restore reads layout.json; it must never rewrite the
                // arrangement it was asked to restore.  Persisting the
                // applied layout would fold a transient extra display into
                // the next login's expectations.
                println!("Restored the arrangement saved at {}.", path.display());
            }

            Ok(())
        }
        Outcome::Partial { layout, missing } => {
            if dry {
                println!(
                    "Would restore the arrangement saved at {}, except {}:",
                    path.display(),
                    missing.join(", ")
                );
                print_layout(&layout);
            } else {
                println!(
                    "Restored part of the arrangement saved at {}; not restored: {}.",
                    path.display(),
                    missing.join(", ")
                );
            }

            Ok(())
        }
        Outcome::Fallback {
            layout,
            saved,
            absent,
        } => {
            if dry {
                println!(
                    "Would arrange the connected displays at their preferred modes because {}:",
                    if absent {
                        "none of the saved displays is connected"
                    } else {
                        "the saved arrangement cannot be applied"
                    }
                );
                print_layout(&layout);

                return Ok(());
            }

            if absent {
                Err(format!(
                    "none of the displays saved at {} ({}) is connected; arranged the connected \
                     displays at their preferred modes instead",
                    path.display(),
                    saved.join(", ")
                ))
            } else {
                Err(format!(
                    "the arrangement saved at {} cannot be applied to the connected displays; \
                     arranged them at their preferred modes instead",
                    path.display()
                ))
            }
        }
    }
}

/// An explicit command replaces a transaction that is still waiting.  A Keep
/// that was already chosen is completed first; anything else is recorded as
/// superseded so the next window does not undo the command.
fn supersede_pending(
    store: &mut TransactionStore,
    detail: &str,
    force: bool,
) -> Result<(), String> {
    ensure_no_live_owner(store, force)?;

    let Some(phase) = store.phase() else {
        return Ok(());
    };

    if phase == Phase::Keeping {
        store.complete_keep(&format!("completed before {detail}"))?;
    } else {
        store.settle(transaction::Outcome::Superseded, detail)?;
    }

    Ok(())
}

fn ensure_no_live_owner(store: &TransactionStore, force: bool) -> Result<(), String> {
    if store.owned_by_live_window() && !force {
        return Err(format!(
            "the pending transaction is still owned by running vindauga (pid {}).  Close it \
             first, or pass --force.",
            store.owner_pid().unwrap_or(0)
        ));
    }

    Ok(())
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
                    "required": profile.displays.iter().filter(|display| display.required).count(),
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

fn print_history(json: bool) -> Result<(), String> {
    let entries = transaction::history()?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "transactions": entries }))
                .map_err(|error| format!("could not write JSON: {error}"))?
        );

        return Ok(());
    }

    if entries.is_empty() {
        println!("No settled apply transactions.");

        return Ok(());
    }

    println!("{:<20} {:<12} {:<28} DETAIL", "ENDED", "OUTCOME", "BACKEND");

    for entry in entries.iter().rev() {
        let when = glib::DateTime::from_unix_local(entry.ended_at as i64)
            .ok()
            .and_then(|time| time.format("%Y-%m-%d %H:%M").ok())
            .map(|text| text.to_string())
            .unwrap_or_else(|| entry.ended_at.to_string());

        println!(
            "{:<20} {:<12} {:<28} {}",
            when,
            entry.outcome.key(),
            entry.backend,
            entry.detail
        );
    }

    Ok(())
}
