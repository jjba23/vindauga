// vindauga -- a display configuration studio for Wayland desktops
//
// SPDX-License-Identifier: MIT
// Copyright © Josep Bigorra <jjbigorra@gmail.com>

//! The transaction an Apply starts, and the way back if it is interrupted.
//!
//! An arrangement is written to `transaction.json` before the compositor is
//! asked to change anything.  That record holds the arrangement from before the
//! Apply and the one being applied, so a window that closes, a compositor that
//! disappears, or a process that is killed can still be recovered from another
//! process.  Keep marks the record as being committed before writing
//! `layout.json`; Revert marks it before putting the previous arrangement back.
//! A later start either finishes an interrupted Keep or restores the recorded
//! "before" arrangement.
//!
//! [`history.json`](crate::state::history_path) is the bounded ledger of the
//! transactions that were settled.  It is diagnostic rather than part of the
//! safety path: a failure to write it never makes an Apply appear to have
//! failed after the displays were already changed.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::backend::{Backend, planned_screens};
use crate::model::{Layout, same_state};
use crate::state::{SavedLayout, history_path, layout_path, now, transaction_path, write_json};

/// How many settled transactions the history keeps.  Layout snapshots make an
/// entry useful for diagnosis, so the file is bounded rather than unbounded.
pub const HISTORY_LIMIT: usize = 20;

/// Where a transaction is between the first Apply and its Keep or Revert.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// The record exists, but the compositor has not yet answered.
    #[default]
    Applying,
    /// The compositor accepted the arrangement; Keep or Revert is still open.
    Applied,
    /// Keep was chosen.  The pending arrangement still has to reach
    /// `layout.json`, even if the process stops before it does.
    Keeping,
    /// Revert was chosen.  The recorded "before" arrangement still has to be
    /// restored, even if the process stops partway through.
    Reverting,
}

impl Phase {
    pub fn key(self) -> &'static str {
        match self {
            Phase::Applying => "applying",
            Phase::Applied => "applied",
            Phase::Keeping => "keeping",
            Phase::Reverting => "reverting",
        }
    }
}

/// How a transaction ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Kept,
    Reverted,
    /// Restored by a later window start or by `vindauga rescue`.
    Recovered,
    /// Applied by an explicit command that does not save a Keep layout, such
    /// as `vindauga restore`.
    Applied,
    /// An explicit command replaced the transaction before it was settled by
    /// Keep or Revert.
    Superseded,
    /// The session changed first, so the old "before" arrangement was not
    /// applied to the new session.
    Abandoned,
}

impl Outcome {
    pub fn key(self) -> &'static str {
        match self {
            Outcome::Kept => "kept",
            Outcome::Reverted => "reverted",
            Outcome::Recovered => "recovered",
            Outcome::Applied => "applied",
            Outcome::Superseded => "superseded",
            Outcome::Abandoned => "abandoned",
        }
    }
}

/// One Apply attempt, persisted beside the layouts it protects.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    pub id: String,
    pub backend: String,
    /// A marker for the login session.  It keeps a transaction from an earlier
    /// login from replacing the layout a new login restored; a compositor
    /// restart inside the same login still gets the automatic rollback.
    #[serde(default)]
    pub session: String,
    /// The process that started the Apply, so a second window can avoid
    /// recovering a transaction that the first one is still using.
    #[serde(default)]
    pub owner_pid: u32,
    /// Linux process start time, which distinguishes the owner from a later
    /// process that happens to reuse its pid.
    #[serde(default)]
    pub owner_start: Option<u64>,
    /// The boot the owner belongs to.  `/proc` start times are relative to a
    /// boot, so they can repeat after a reboot.
    #[serde(default)]
    pub owner_boot: Option<String>,
    pub started_at: u64,
    pub updated_at: u64,
    #[serde(default)]
    pub phase: Phase,
    /// What was on screen when Apply started.
    pub before: Layout,
    /// What Apply handed to the compositor.
    pub pending: Layout,
}

/// One settled transaction in `history.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: String,
    pub backend: String,
    pub started_at: u64,
    pub ended_at: u64,
    pub outcome: Outcome,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub before: Layout,
    #[serde(default)]
    pub pending: Layout,
}

#[derive(Default, Serialize, Deserialize)]
struct HistoryFile {
    #[serde(default)]
    entries: Vec<HistoryEntry>,
}

/// A transaction store and the files it owns.  The paths are fields rather
/// than globals so the store can be exercised in a temporary directory.
#[derive(Debug)]
pub struct TransactionStore {
    path: PathBuf,
    history_path: PathBuf,
    layout_path: PathBuf,
    record: Option<Transaction>,
}

impl TransactionStore {
    /// The store in the user's state directory.
    pub fn open() -> Result<Self, String> {
        Self::open_at(transaction_path(), history_path(), layout_path())
    }

    pub fn open_at(
        path: PathBuf,
        history_path: PathBuf,
        layout_path: PathBuf,
    ) -> Result<Self, String> {
        let record = read_transaction(&path)?;

        Ok(Self {
            path,
            history_path,
            layout_path,
            record,
        })
    }

    /// An empty store at the user's usual paths.  The window uses this after
    /// startup recovery has already settled anything that was on disk.
    pub fn empty() -> Self {
        Self::empty_at(transaction_path(), history_path(), layout_path())
    }

    pub fn empty_at(path: PathBuf, history_path: PathBuf, layout_path: PathBuf) -> Self {
        Self {
            path,
            history_path,
            layout_path,
            record: None,
        }
    }

    pub fn record(&self) -> Option<&Transaction> {
        self.record.as_ref()
    }

    pub fn before(&self) -> Option<&Layout> {
        self.record.as_ref().map(|record| &record.before)
    }

    pub fn pending(&self) -> Option<&Layout> {
        self.record.as_ref().map(|record| &record.pending)
    }

    pub fn phase(&self) -> Option<Phase> {
        self.record.as_ref().map(|record| record.phase)
    }

    /// Whether the record belongs to a window process that is still running.
    pub fn owned_by_live_window(&self) -> bool {
        self.record.as_ref().is_some_and(owner_is_alive)
    }

    pub fn owner_pid(&self) -> Option<u32> {
        self.record.as_ref().map(|record| record.owner_pid)
    }

    /// Start a transaction.  This writes the recovery record before the caller
    /// is allowed to ask the compositor for anything.
    pub fn begin(&mut self, backend: &str, before: Layout, pending: Layout) -> Result<(), String> {
        let record = Transaction::new(backend, before, pending)?;

        write_json(&self.path, &record)?;
        self.record = Some(record);

        Ok(())
    }

    pub fn mark_applied(&mut self) -> Result<(), String> {
        self.transition(Phase::Applied)
    }

    pub fn mark_keeping(&mut self) -> Result<(), String> {
        self.transition(Phase::Keeping)
    }

    pub fn mark_reverting(&mut self) -> Result<(), String> {
        self.transition(Phase::Reverting)
    }

    /// Put back a transaction that was temporarily replaced by an attempted
    /// profile apply.  `None` removes the attempted transaction.
    pub fn restore(&mut self, record: Option<Transaction>) -> Result<(), String> {
        match record {
            Some(record) => {
                write_json(&self.path, &record)?;
                self.record = Some(record);
            }
            None => {
                remove_transaction(&self.path)?;
                self.record = None;
            }
        }

        Ok(())
    }

    /// Finish a Keep: write the arrangement the compositor accepted, then
    /// settle the transaction.  The phase is checked so a rescue can never
    /// turn a Revert into a saved layout.
    pub fn complete_keep(&mut self, detail: &str) -> Result<(), String> {
        let (backend, layout) = {
            let record = self.current_record()?;

            if record.phase != Phase::Keeping {
                return Err("the transaction is not marked as a Keep".to_owned());
            }

            (record.backend.clone(), record.pending.clone())
        };

        SavedLayout::new(&backend, layout).save_at(&self.layout_path)?;
        self.finish(Outcome::Kept, detail)
    }

    /// Finish a Revert chosen in the window.
    pub fn complete_revert(&mut self, detail: &str) -> Result<(), String> {
        self.complete_restore(Outcome::Reverted, detail)
    }

    /// Finish a Revert performed by startup recovery or `vindauga rescue`.
    pub fn complete_recovery(&mut self, detail: &str) -> Result<(), String> {
        self.complete_restore(Outcome::Recovered, detail)
    }

    fn complete_restore(&mut self, outcome: Outcome, detail: &str) -> Result<(), String> {
        let (backend, layout) = {
            let record = self.current_record()?;

            if record.phase != Phase::Reverting {
                return Err("the transaction is not marked as a Revert".to_owned());
            }

            (record.backend.clone(), record.before.clone())
        };

        SavedLayout::new(&backend, layout).save_at(&self.layout_path)?;
        self.finish(outcome, detail)
    }

    /// Remove the recovery record and append the settled transaction to the
    /// history.  The record is removed first: keeping a completed transaction
    /// on disk would make the next window undo an arrangement that was already
    /// decided.  History is best effort for the same reason.
    pub fn finish(&mut self, outcome: Outcome, detail: &str) -> Result<(), String> {
        let record = self.current_record()?.clone();

        remove_transaction(&self.path)?;
        self.record = None;

        let entry = HistoryEntry {
            id: record.id,
            backend: record.backend,
            started_at: record.started_at,
            ended_at: now(),
            outcome,
            detail: detail.to_owned(),
            before: record.before,
            pending: record.pending,
        };

        if let Err(error) = HistoryFile::record_at(&self.history_path, entry) {
            eprintln!(
                "vindauga: could not write {}: {error}",
                self.history_path.display()
            );
        }

        Ok(())
    }

    /// Settle a pending transaction because an explicit command already made
    /// the decision.  The layout file is the caller's responsibility; this
    /// only removes the recovery record and records the outcome.
    pub fn settle(&mut self, outcome: Outcome, detail: &str) -> Result<bool, String> {
        if self.record.is_none() {
            return Ok(false);
        }

        self.finish(outcome, detail)?;

        Ok(true)
    }

    /// A no-GUI rescue.  With `dry_run`, the arrangement is validated and
    /// returned but nothing is changed.  `force` is for a window that is still
    /// running but cannot be used.
    pub fn rescue(
        &mut self,
        backend: Option<&mut dyn Backend>,
        dry_run: bool,
        force: bool,
    ) -> Result<Option<RescueReport>, String> {
        let Some(record) = self.record.clone() else {
            return Ok(None);
        };

        if !dry_run && !force && owner_is_alive(&record) {
            return Err(format!(
                "the unfinished transaction is still owned by running vindauga (pid {}).  \
                 Close it first, or pass --force.",
                record.owner_pid
            ));
        }

        if record.phase == Phase::Keeping {
            if !dry_run {
                self.complete_keep("finished by vindauga rescue")?;
            }

            return Ok(Some(RescueReport {
                id: record.id,
                backend: record.backend,
                started_at: record.started_at,
                phase: record.phase,
                action: RescueAction::Kept,
                layout: record.pending,
                missing: Vec::new(),
                dry_run,
            }));
        }

        let backend = backend.ok_or_else(|| {
            "a display backend is needed to restore the arrangement this transaction holds"
                .to_owned()
        })?;

        if backend.kind().name() != record.backend {
            return Err(format!(
                "the unfinished transaction belongs to {}, but this session uses {}.  \
                 Run vindauga rescue --backend {} from the matching session.",
                record.backend,
                backend.kind().name(),
                backend_argument(&record.backend)
            ));
        }

        let restored = restore_before(self, backend, dry_run, "vindauga rescue")?;

        Ok(Some(RescueReport {
            id: record.id,
            backend: record.backend,
            started_at: record.started_at,
            phase: record.phase,
            action: RescueAction::Restored,
            layout: restored.layout,
            missing: restored.missing,
            dry_run,
        }))
    }

    /// Throw away a transaction that cannot be restored safely, without
    /// touching the displays.  This is the escape from a missing dock that
    /// overlaps an extra head, or from a record whose displays are all gone.
    pub fn discard(&mut self, dry_run: bool, force: bool) -> Result<Option<RescueReport>, String> {
        let Some(record) = self.record.clone() else {
            return Ok(None);
        };

        if !dry_run && !force && owner_is_alive(&record) {
            return Err(format!(
                "the unfinished transaction is still owned by running vindauga (pid {}).  \
                 Close it first, or pass --force.",
                record.owner_pid
            ));
        }

        if !dry_run {
            self.finish(Outcome::Abandoned, "discarded by vindauga rescue")?;
        }

        Ok(Some(RescueReport {
            id: record.id,
            backend: record.backend,
            started_at: record.started_at,
            phase: record.phase,
            action: RescueAction::Discarded,
            layout: record.before,
            missing: Vec::new(),
            dry_run,
        }))
    }

    fn transition(&mut self, phase: Phase) -> Result<(), String> {
        let record = self
            .record
            .as_mut()
            .ok_or_else(|| "there is no unfinished apply transaction".to_owned())?;
        let previous = record.phase;

        record.phase = phase;
        record.updated_at = now_millis();

        if let Err(error) = write_json(&self.path, record) {
            record.phase = previous;

            return Err(error);
        }

        Ok(())
    }

    fn current_record(&self) -> Result<&Transaction, String> {
        self.record
            .as_ref()
            .ok_or_else(|| "there is no unfinished apply transaction".to_owned())
    }
}

impl Transaction {
    fn new(backend: &str, before: Layout, pending: Layout) -> Result<Self, String> {
        if backend.trim().is_empty() {
            return Err("a transaction needs the backend that made it".to_owned());
        }

        if before.is_empty() || pending.is_empty() {
            return Err("a transaction needs both arrangements to be recoverable".to_owned());
        }

        let now = now();

        Ok(Self {
            id: next_id(),
            backend: backend.to_owned(),
            session: current_session(),
            owner_pid: std::process::id(),
            owner_start: process_start(std::process::id()),
            owner_boot: boot_id(),
            started_at: now,
            updated_at: now_millis(),
            phase: Phase::Applying,
            before,
            pending,
        })
    }
}

/// What a rescue did, or would do in a dry run.
#[derive(Clone, Debug, PartialEq)]
pub struct RescueReport {
    pub id: String,
    pub backend: String,
    pub started_at: u64,
    pub phase: Phase,
    pub action: RescueAction,
    pub layout: Layout,
    /// Displays in the recorded arrangement that are not connected now.
    pub missing: Vec<String>,
    pub dry_run: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RescueAction {
    Kept,
    Restored,
    Discarded,
}

impl RescueAction {
    pub fn key(self, dry_run: bool) -> &'static str {
        match (self, dry_run) {
            (RescueAction::Kept, true) => "would-keep",
            (RescueAction::Kept, false) => "kept",
            (RescueAction::Restored, true) => "would-restore",
            (RescueAction::Restored, false) => "restored",
            (RescueAction::Discarded, true) => "would-discard",
            (RescueAction::Discarded, false) => "discarded",
        }
    }
}

/// A sentence for the window's startup banner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryNotice {
    pub message: String,
    pub error: bool,
}

/// Settle an unfinished transaction before the window opens.
///
/// A transaction owned by a live process is left alone: a second launch must
/// not undo the first window's Apply.  A transaction from another session is
/// archived rather than applied, because its "before" arrangement belongs to a
/// desk that no longer exists.  An interrupted Keep is completed, not undone.
pub fn recover_automatic(backend: &mut dyn Backend) -> Result<Option<RecoveryNotice>, String> {
    recover_automatic_at(
        backend,
        transaction_path(),
        history_path(),
        layout_path(),
        &current_session(),
    )
}

fn recover_automatic_at(
    backend: &mut dyn Backend,
    path: PathBuf,
    history_path: PathBuf,
    layout_path: PathBuf,
    session: &str,
) -> Result<Option<RecoveryNotice>, String> {
    let mut store = TransactionStore::open_at(path, history_path, layout_path)?;
    let Some(record) = store.record().cloned() else {
        return Ok(None);
    };

    let changed_session = session_changed(&record, session, boot_id().as_deref());

    // A live owner is a second window, not a recovery.  The start time makes
    // this precise: a process that merely reused the pid after a reboot or a
    // later login is not the owner, so its transaction must not be kept alive.
    if owner_is_alive(&record) {
        return Ok(None);
    }

    if record.phase == Phase::Keeping {
        store.complete_keep("completed after an interrupted Keep")?;

        return Ok(Some(RecoveryNotice {
            message: "Finished saving the arrangement from an interrupted Keep.".to_owned(),
            error: false,
        }));
    }

    if changed_session {
        store.finish(
            Outcome::Abandoned,
            "the session changed before the transaction was recovered",
        )?;

        return Ok(Some(RecoveryNotice {
            message: format!(
                "Discarded an unfinished apply transaction from an earlier session ({}).",
                record.backend
            ),
            error: false,
        }));
    }

    let current = backend.kind().name();

    if record.backend != current {
        return Ok(Some(RecoveryNotice {
            message: format!(
                "An unfinished apply transaction belongs to {}, but this session uses {current}.  \
                 Run “vindauga rescue --backend {}” from the matching session before applying again.",
                record.backend,
                backend_argument(&record.backend)
            ),
            error: true,
        }));
    }

    match restore_before(
        &mut store,
        backend,
        false,
        "automatic recovery at the next window start",
    ) {
        Ok(restored) => Ok(Some(RecoveryNotice {
            message: if restored.missing.is_empty() {
                "Recovered the arrangement from before an apply that was not kept.".to_owned()
            } else {
                format!(
                    "Recovered the arrangement from before an apply that was not kept; not \
                     connected: {}.",
                    restored.missing.join(", ")
                )
            },
            error: false,
        })),
        Err(error) => Ok(Some(RecoveryNotice {
            message: format!(
                "An unfinished apply transaction could not be recovered: {error}.  \
                 Run “vindauga rescue” after fixing the displays."
            ),
            error: true,
        })),
    }
}

struct Restored {
    layout: Layout,
    missing: Vec<String>,
}

fn restore_before(
    store: &mut TransactionStore,
    backend: &mut dyn Backend,
    dry_run: bool,
    detail: &str,
) -> Result<Restored, String> {
    let record = store.current_record()?.clone();

    if record.before.is_empty() {
        return Err("the transaction records no arrangement to restore".to_owned());
    }

    let outputs = backend
        .outputs()
        .map_err(|error| format!("could not read the displays before restoring: {error}"))?;
    let connected: BTreeSet<&str> = outputs
        .iter()
        .map(|output| output.connector.as_str())
        .collect();
    let restorable = record
        .before
        .iter()
        .filter(|(connector, _)| connected.contains(connector.as_str()))
        .count();

    if restorable == 0 {
        return Err(
            "none of the displays in the recorded arrangement is connected; the transaction is \
             still saved"
                .to_owned(),
        );
    }

    // niri rejects a layout that names an output it cannot find.  Apply only
    // the recorded heads that are connected now; the full recorded layout is
    // still what the report and the saved arrangement describe.
    let apply_layout = record.before.present(&outputs);

    planned_screens(&apply_layout, &outputs)
        .map_err(|error| format!("the recorded arrangement cannot be applied: {error}"))?;

    if dry_run {
        let missing = missing_from(&record.before, &outputs);

        return Ok(Restored {
            layout: record.before,
            missing,
        });
    }

    store.mark_reverting()?;

    backend
        .apply(&apply_layout)
        .map_err(|error| format!("could not restore the previous arrangement: {error}"))?;

    let reported = backend.outputs().map_err(|error| {
        format!(
            "the previous arrangement was applied but could not be verified: {error}.  \
             The transaction is still saved."
        )
    })?;

    if !restored_matches(&apply_layout, &reported) {
        return Err(
            "the compositor accepted the previous arrangement, but the displays do not match it.  \
             The transaction is still saved."
                .to_owned(),
        );
    }

    store.complete_recovery(detail).map_err(|error| {
        format!(
            "the previous arrangement was restored, but the transaction could not be settled: \
             {error}.  Run vindauga rescue again to retry."
        )
    })?;

    let missing = missing_from(&record.before, &reported);

    Ok(Restored {
        layout: record.before,
        missing,
    })
}

fn missing_from(wanted: &Layout, reported: &[crate::model::Output]) -> Vec<String> {
    let connected: BTreeSet<&str> = reported
        .iter()
        .map(|output| output.connector.as_str())
        .collect();

    wanted
        .iter()
        .filter(|(connector, _)| !connected.contains(connector.as_str()))
        .map(|(connector, _)| connector.clone())
        .collect()
}

/// Compare only the displays that are connected now.  A dock that was present
/// when the transaction started and is absent now cannot be restored, and must
/// not turn a successful restore of the remaining heads into a failure.
fn restored_matches(wanted: &Layout, reported: &[crate::model::Output]) -> bool {
    let connected: BTreeSet<&str> = reported
        .iter()
        .map(|output| output.connector.as_str())
        .collect();
    let compared = wanted
        .iter()
        .filter(|(connector, _)| connected.contains(connector.as_str()))
        .collect::<Vec<_>>();

    !compared.is_empty()
        && compared.into_iter().all(|(connector, state)| {
            reported
                .iter()
                .find(|output| &output.connector == connector)
                .is_some_and(|current| same_state(state, &current.state()))
        })
}

fn read_transaction(path: &Path) -> Result<Option<Transaction>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not read {}: {error}", path.display())),
    };
    let record: Transaction = serde_json::from_slice(&bytes)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;

    if record.id.trim().is_empty() {
        return Err(format!("{} names no transaction", path.display()));
    }

    if record.backend.trim().is_empty() {
        return Err(format!("{} names no backend", path.display()));
    }

    if record.before.is_empty() || record.pending.is_empty() {
        return Err(format!(
            "{} does not hold both arrangements needed to recover it",
            path.display()
        ));
    }

    Ok(Some(record))
}

fn remove_transaction(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("could not remove {}: {error}", path.display())),
    }
}

impl HistoryFile {
    fn read_at(path: &Path) -> Result<Vec<HistoryEntry>, String> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("could not read {}: {error}", path.display())),
        };
        let history: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;

        Ok(history.entries)
    }

    fn record_at(path: &Path, entry: HistoryEntry) -> Result<(), String> {
        // History is diagnostic, not the safety record.  A corrupt file must
        // not stop every later transaction from being recorded; start a fresh
        // ledger rather than failing forever on the same bytes.
        let mut entries = match Self::read_at(path) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("vindauga: could not read {}: {error}", path.display());

                Vec::new()
            }
        };

        entries.push(entry);

        if entries.len() > HISTORY_LIMIT {
            entries.drain(0..entries.len() - HISTORY_LIMIT);
        }

        write_json(path, &Self { entries })
    }
}

/// The settled transactions, newest last.
pub fn history() -> Result<Vec<HistoryEntry>, String> {
    HistoryFile::read_at(&history_path())
}

fn current_session() -> String {
    std::env::var("XDG_SESSION_ID")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
}

fn session_changed(record: &Transaction, current: &str, current_boot: Option<&str>) -> bool {
    // A compositor restart uses the same login session and must still get the
    // automatic rollback.  A reboot is a different session even when the
    // environment did not expose XDG_SESSION_ID.
    if let (Some(record_boot), Some(current_boot)) = (record.owner_boot.as_deref(), current_boot)
        && record_boot != current_boot
    {
        return true;
    }

    !record.session.is_empty() && !current.is_empty() && record.session != current
}

fn process_alive(pid: u32) -> bool {
    pid != 0 && Path::new("/proc").join(pid.to_string()).exists()
}

fn owner_is_alive(record: &Transaction) -> bool {
    if record.owner_pid == 0 {
        return false;
    }

    if record
        .owner_boot
        .as_deref()
        .is_some_and(|record_boot| boot_id().as_deref() != Some(record_boot))
    {
        return false;
    }

    match record.owner_start {
        Some(start) => process_start(record.owner_pid) == Some(start),
        // A record written before start times were stored can only use the
        // pid.  Being conservative here avoids disturbing a running window.
        None => process_alive(record.owner_pid),
    }
}

fn boot_id() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();

    if id.is_empty() {
        None
    } else {
        Some(id.to_owned())
    }
}

#[cfg(target_os = "linux")]
fn process_start(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;

    // After the process name, field 3 is `state`; starttime is field 22, so it
    // is index 19 in the split of everything after the closing parenthesis.
    rest.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start(_pid: u32) -> Option<u64> {
    None
}

fn backend_argument(backend: &str) -> &str {
    match crate::backend::Kind::parse(backend) {
        Some(crate::backend::Kind::Niri) => "niri",
        Some(crate::backend::Kind::Wlr) => "wlr",
        None => backend,
    }
}

fn next_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    format!(
        "{}-{}-{}",
        now_millis(),
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BackendError, Features, Kind};
    use crate::model::{Mode, Output, State, Transform, Vrr};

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

    fn layout(scale: f64) -> Layout {
        let mut layout = Layout::new();

        layout.insert(
            "eDP-1",
            State {
                scale,
                ..state(0, 1920, 1200)
            },
        );
        layout.insert("DP-1", state(1920, 2560, 1440));

        layout
    }

    fn paths(directory: &tempfile::TempDir) -> (PathBuf, PathBuf, PathBuf) {
        (
            directory.path().join("transaction.json"),
            directory.path().join("history.json"),
            directory.path().join("layout.json"),
        )
    }

    fn store(directory: &tempfile::TempDir) -> TransactionStore {
        let (path, history, layout) = paths(directory);

        TransactionStore::empty_at(path, history, layout)
    }

    fn begun(directory: &tempfile::TempDir) -> TransactionStore {
        let mut store = store(directory);

        store
            .begin("wlr-output-management", layout(1.0), layout(2.0))
            .expect("begin a transaction");

        store
    }

    /// Recovery tests are not the process that owns the transaction.
    fn no_owner(store: &mut TransactionStore) {
        let record = store.record.as_mut().expect("the record");

        record.owner_pid = 0;
        write_json(&store.path, record).expect("save the owner-less record");
    }

    #[test]
    fn a_transaction_round_trips_through_its_file() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let store = begun(&directory);
        let record = store.record().expect("the record");
        let reopened = TransactionStore::open_at(
            store.path.clone(),
            store.history_path.clone(),
            store.layout_path.clone(),
        )
        .expect("read the record");

        assert_eq!(reopened.record(), Some(record));
        assert_eq!(record.phase, Phase::Applying);
        assert_eq!(record.pending, layout(2.0));
    }

    #[test]
    fn every_phase_is_saved_before_it_is_used() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        store.mark_applied().expect("mark applied");

        let reopened = TransactionStore::open_at(
            store.path.clone(),
            store.history_path.clone(),
            store.layout_path.clone(),
        )
        .expect("read the applied record");

        assert_eq!(reopened.phase(), Some(Phase::Applied));

        store.mark_keeping().expect("mark keeping");

        let reopened = TransactionStore::open_at(
            store.path.clone(),
            store.history_path.clone(),
            store.layout_path.clone(),
        )
        .expect("read the keeping record");

        assert_eq!(reopened.phase(), Some(Phase::Keeping));
    }

    #[test]
    fn a_keep_writes_the_pending_layout_and_settles_the_transaction() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        store.mark_applied().expect("mark applied");
        store.mark_keeping().expect("mark keeping");
        store.complete_keep("test Keep").expect("complete the Keep");

        assert!(!store.path.exists());
        assert!(store.record().is_none());

        let saved = SavedLayout::read_from(&store.layout_path).expect("read the saved layout");
        let saved = saved.expect("a saved layout");

        assert_eq!(saved.layout, layout(2.0));

        let entries = HistoryFile::read_at(&store.history_path).expect("read history");

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].outcome, Outcome::Kept);
        assert_eq!(entries[0].before, layout(1.0));
        assert_eq!(entries[0].pending, layout(2.0));
    }

    #[test]
    fn a_revert_writes_the_before_layout_and_settles_the_transaction() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        store.mark_applied().expect("mark applied");
        store.mark_reverting().expect("mark reverting");
        store
            .complete_revert("test Revert")
            .expect("complete the Revert");

        assert!(!store.path.exists());

        let saved = SavedLayout::read_from(&store.layout_path)
            .expect("read the saved layout")
            .expect("a saved layout");

        assert_eq!(saved.layout, layout(1.0));

        let entries = HistoryFile::read_at(&store.history_path).expect("read history");

        assert_eq!(entries[0].outcome, Outcome::Reverted);
    }

    #[test]
    fn automatic_recovery_applies_the_recorded_before_arrangement() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);
        let record = store.record().cloned().expect("the record");

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        ]);

        let notice = recover_automatic_at(&mut backend, path.clone(), history, layout_path, "")
            .expect("recover")
            .expect("a notice");

        assert!(!notice.error);
        assert!(notice.message.contains("Recovered"));
        assert_eq!(backend.applies, vec![record.before.clone()]);
        assert!(!path.exists());

        let saved = SavedLayout::read_from(&store.layout_path)
            .expect("read the saved layout")
            .expect("a saved layout");

        assert_eq!(saved.layout, record.before);
    }

    #[test]
    fn automatic_recovery_leaves_a_live_window_alone() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);

        store.record.as_mut().expect("the record").owner_pid = std::process::id();
        store.record.as_mut().expect("the record").owner_start = process_start(std::process::id());
        store.record.as_mut().expect("the record").session = "old-session".to_owned();

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);

        // The live owner wins even when the compositor marker changed: a
        // compositor restart must not cause a running window's transaction to
        // be archived and forgotten.
        let notice = recover_automatic_at(
            &mut backend,
            path.clone(),
            history,
            layout_path,
            "new-session",
        )
        .expect("recover");

        assert!(notice.is_none());
        assert!(path.exists());
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn automatic_recovery_archives_a_transaction_from_another_session() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);

        no_owner(&mut store);
        store.record.as_mut().expect("the record").session = "old-session".to_owned();
        write_json(&path, store.record.as_ref().expect("the record"))
            .expect("save the session record");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);

        let notice = recover_automatic_at(
            &mut backend,
            path.clone(),
            history.clone(),
            layout_path,
            "new-session",
        )
        .expect("recover")
        .expect("a notice");

        assert!(!notice.error);
        assert!(notice.message.contains("Discarded"));
        assert!(!path.exists());
        assert!(backend.applies.is_empty());
        assert_eq!(
            HistoryFile::read_at(&history).expect("read history")[0].outcome,
            Outcome::Abandoned
        );
    }

    #[test]
    fn a_reused_pid_does_not_keep_a_transaction_from_another_session_alive() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);

        store.record.as_mut().expect("the record").owner_pid = std::process::id();
        store.record.as_mut().expect("the record").owner_start = Some(1);
        store.record.as_mut().expect("the record").session = "old-session".to_owned();
        write_json(&path, store.record.as_ref().expect("the record"))
            .expect("save the reused-pid record");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);
        let notice = recover_automatic_at(
            &mut backend,
            path.clone(),
            history.clone(),
            layout_path,
            "new-session",
        )
        .expect("recover")
        .expect("a notice");

        assert!(notice.message.contains("Discarded"));
        assert!(!path.exists());
        assert!(backend.applies.is_empty());
        assert_eq!(
            HistoryFile::read_at(&history).expect("read history")[0].outcome,
            Outcome::Abandoned
        );
    }

    #[test]
    fn a_pid_from_another_boot_is_not_the_owner() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);

        store.record.as_mut().expect("the record").owner_pid = std::process::id();
        store.record.as_mut().expect("the record").owner_start = process_start(std::process::id());
        store.record.as_mut().expect("the record").owner_boot = Some("a-previous-boot".to_owned());
        store.record.as_mut().expect("the record").session = "old-session".to_owned();
        write_json(&path, store.record.as_ref().expect("the record"))
            .expect("save the old-boot record");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);
        let notice = recover_automatic_at(
            &mut backend,
            path.clone(),
            history.clone(),
            layout_path,
            "new-session",
        )
        .expect("recover")
        .expect("a notice");

        assert!(notice.message.contains("Discarded"));
        assert!(!path.exists());
        assert_eq!(
            HistoryFile::read_at(&history).expect("read history")[0].outcome,
            Outcome::Abandoned
        );
    }

    #[test]
    fn automatic_recovery_completes_an_interrupted_keep() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");
        store.mark_keeping().expect("mark keeping");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);

        let notice = recover_automatic_at(&mut backend, path.clone(), history, layout_path, "")
            .expect("recover")
            .expect("a notice");

        assert!(!notice.error);
        assert!(notice.message.contains("interrupted Keep"));
        assert!(!path.exists());
        assert!(backend.applies.is_empty());

        let saved = SavedLayout::read_from(&store.layout_path)
            .expect("read the saved layout")
            .expect("a saved layout");

        assert_eq!(saved.layout, layout(2.0));
    }

    #[test]
    fn an_explicit_command_can_settle_a_pending_transaction() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        store.mark_applied().expect("mark applied");
        assert!(
            !HistoryFile::read_at(&store.history_path)
                .expect("read history before")
                .iter()
                .any(|entry| entry.outcome == Outcome::Superseded)
        );
        assert!(
            store
                .settle(Outcome::Superseded, "vindauga save")
                .expect("settle")
        );
        assert!(
            !store
                .settle(Outcome::Superseded, "vindauga save")
                .expect("settling an empty store is harmless")
        );
        assert!(!store.path.exists());
        assert_eq!(
            HistoryFile::read_at(&store.history_path).expect("read history")[0].outcome,
            Outcome::Superseded
        );
    }

    #[test]
    fn automatic_recovery_does_not_apply_to_a_different_backend() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let (path, history, layout_path) = paths(&directory);

        no_owner(&mut store);
        store.record.as_mut().expect("the record").backend = "niri".to_owned();
        write_json(&path, store.record.as_ref().expect("the record"))
            .expect("save the backend record");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);

        let notice = recover_automatic_at(&mut backend, path.clone(), history, layout_path, "")
            .expect("recover")
            .expect("a notice");

        assert!(notice.error);
        assert!(notice.message.contains("--backend niri"));
        assert!(path.exists());
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn rescue_dry_run_validates_without_changing_anything() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);
        let report = store
            .rescue(Some(&mut backend), true, false)
            .expect("dry-run rescue")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Restored);
        assert!(report.dry_run);
        assert_eq!(report.layout, layout(1.0));
        assert!(store.path.exists());
        assert!(store.record().is_some());
        assert!(backend.applies.is_empty());
        assert!(!store.history_path.exists());
    }

    #[test]
    fn rescue_restores_the_before_arrangement_and_records_it() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        ]);
        let report = store
            .rescue(Some(&mut backend), false, false)
            .expect("rescue")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Restored);
        assert_eq!(backend.applies, vec![layout(1.0)]);
        assert!(!store.path.exists());
        assert_eq!(
            HistoryFile::read_at(&store.history_path).expect("read history")[0].outcome,
            Outcome::Recovered
        );

        let saved = SavedLayout::read_from(&store.layout_path)
            .expect("read the saved layout")
            .expect("a saved layout");

        assert_eq!(saved.layout, layout(1.0));
    }

    #[test]
    fn rescue_ignores_a_display_that_was_not_in_the_transaction() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let mut before = Layout::new();

        before.insert("eDP-1", state(0, 1920, 1200));
        store
            .begin("wlr-output-management", before.clone(), layout(2.0))
            .expect("begin a transaction with one recorded display");
        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
        ]);
        let report = store
            .rescue(Some(&mut backend), false, false)
            .expect("rescue")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Restored);
        assert!(report.missing.is_empty());
        assert_eq!(backend.applies, vec![before]);
        assert!(!store.path.exists());
    }

    #[test]
    fn rescue_reports_a_recorded_display_that_is_no_longer_connected() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![
            vec![output("eDP-1", 1920, 1200, 0)],
            vec![output("eDP-1", 1920, 1200, 0)],
        ]);
        let report = store
            .rescue(Some(&mut backend), false, false)
            .expect("rescue")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Restored);
        assert_eq!(report.missing, ["DP-1"]);
        assert!(!store.path.exists());
        assert_eq!(
            HistoryFile::read_at(&store.history_path).expect("read history")[0].detail,
            "vindauga rescue"
        );
    }

    #[test]
    fn rescue_does_not_claim_a_restore_when_no_recorded_display_is_connected() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);
        let mut before = Layout::new();

        before.insert("DP-1", state(1920, 2560, 1440));
        store
            .begin("wlr-output-management", before, layout(2.0))
            .expect("begin a transaction for the dock only");
        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![vec![output("eDP-1", 1920, 1200, 0)]]);
        let error = store
            .rescue(Some(&mut backend), false, false)
            .expect_err("there is nothing recorded to restore");

        assert!(error.contains("none of the displays"));
        assert!(store.path.exists());
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn rescue_refuses_a_transaction_owned_by_a_running_window_unless_forced() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        store.record.as_mut().expect("the record").owner_pid = std::process::id();

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);
        let error = store
            .rescue(Some(&mut backend), false, false)
            .expect_err("a live owner is refused");

        assert!(error.contains("--force"));
        assert!(store.path.exists());

        let report = store
            .rescue(Some(&mut backend), true, true)
            .expect("a forced dry run")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Restored);
        assert!(backend.applies.is_empty());
    }

    #[test]
    fn rescue_refuses_the_wrong_backend() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![vec![
            output("eDP-1", 1920, 1200, 0),
            output("DP-1", 2560, 1440, 1920),
        ]]);
        let mut backend = WrongBackend(&mut backend);
        let error = store
            .rescue(Some(&mut backend), false, false)
            .expect_err("the backend does not match");

        assert!(error.contains("belongs to"));
        assert!(store.path.exists());
    }

    #[test]
    fn rescue_completes_a_keep_without_a_backend() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");
        store.mark_keeping().expect("mark keeping");

        let report = store
            .rescue(None, false, false)
            .expect("rescue")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Kept);
        assert!(!store.path.exists());
        assert_eq!(
            SavedLayout::read_from(&store.layout_path)
                .expect("read the saved layout")
                .expect("a saved layout")
                .layout,
            layout(2.0)
        );
    }

    #[test]
    fn rescue_without_a_transaction_reports_nothing() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = store(&directory);

        assert!(store.rescue(None, false, false).expect("rescue").is_none());
    }

    #[test]
    fn rescue_can_discard_a_transaction_without_touching_the_displays() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let report = store
            .discard(false, false)
            .expect("discard")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Discarded);
        assert_eq!(report.layout, layout(1.0));
        assert!(!store.path.exists());
        assert_eq!(
            HistoryFile::read_at(&store.history_path).expect("read history")[0].outcome,
            Outcome::Abandoned
        );
    }

    #[test]
    fn a_discard_dry_run_leaves_the_transaction_alone() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let report = store
            .discard(true, false)
            .expect("discard")
            .expect("a report");

        assert_eq!(report.action, RescueAction::Discarded);
        assert!(report.dry_run);
        assert!(store.path.exists());
        assert!(!store.history_path.exists());
    }

    #[test]
    fn a_malformed_transaction_is_reported_and_left_in_place() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let (path, history, layout) = paths(&directory);

        std::fs::write(&path, b"{not json").expect("write a broken record");

        let error = TransactionStore::open_at(path.clone(), history, layout)
            .expect_err("a broken record is an error");

        assert!(error.contains("could not read"));
        assert!(path.exists());
    }

    #[test]
    fn the_history_is_bounded() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("history.json");

        for index in 0..HISTORY_LIMIT + 5 {
            HistoryFile::record_at(
                &path,
                HistoryEntry {
                    id: index.to_string(),
                    backend: "wlr-output-management".to_owned(),
                    started_at: 0,
                    ended_at: 0,
                    outcome: Outcome::Kept,
                    detail: String::new(),
                    before: Layout::new(),
                    pending: Layout::new(),
                },
            )
            .expect("record history");
        }

        let entries = HistoryFile::read_at(&path).expect("read history");

        assert_eq!(entries.len(), HISTORY_LIMIT);
        assert_eq!(entries[0].id, "5");
    }

    #[test]
    fn a_read_back_that_does_not_match_keeps_the_transaction() {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let mut store = begun(&directory);

        no_owner(&mut store);
        store.mark_applied().expect("mark applied");

        let mut backend = FakeBackend::new(vec![
            vec![
                output("eDP-1", 1920, 1200, 0),
                output("DP-1", 2560, 1440, 1920),
            ],
            vec![
                output("eDP-1", 1280, 800, 0),
                output("DP-1", 2560, 1440, 1280),
            ],
        ]);

        backend.ignore_applies = true;

        let error = store
            .rescue(Some(&mut backend), false, false)
            .expect_err("the read-back differs");

        assert!(error.contains("do not match"));
        assert!(store.path.exists());
        assert_eq!(store.phase(), Some(Phase::Reverting));
    }

    struct FakeBackend {
        outputs: Vec<Output>,
        snapshots: Vec<Vec<Output>>,
        calls: usize,
        applies: Vec<Layout>,
        ignore_applies: bool,
    }

    impl FakeBackend {
        fn new(snapshots: Vec<Vec<Output>>) -> Self {
            Self {
                outputs: snapshots.first().cloned().unwrap_or_default(),
                snapshots,
                calls: 0,
                applies: Vec::new(),
                ignore_applies: false,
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

            let index = (self.calls - 1).min(self.snapshots.len().saturating_sub(1));

            Ok(self.snapshots[index].clone())
        }

        fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
            if let Some(unknown) = layout
                .iter()
                .map(|(connector, _)| connector)
                .find(|connector| {
                    !self
                        .outputs
                        .iter()
                        .any(|output| &output.connector == *connector)
                })
            {
                return Err(BackendError::Failed(format!("{unknown} is not connected")));
            }

            self.applies.push(layout.clone());

            if self.ignore_applies {
                return Ok(());
            }

            for output in &mut self.outputs {
                if let Some(state) = layout.get(&output.connector) {
                    output.enabled = state.enabled;
                    output.current = state.mode.clone();
                    output.scale = state.scale;
                    output.transform = state.transform;
                    output.position = state.position;
                    output.vrr = state.vrr;

                    if let Some(mode) = &state.mode
                        && !output.modes.iter().any(|candidate| candidate == mode)
                    {
                        output.modes.push(mode.clone());
                    }
                }
            }

            self.snapshots = vec![self.outputs.clone()];

            Ok(())
        }
    }

    struct WrongBackend<'a>(&'a mut FakeBackend);

    impl Backend for WrongBackend<'_> {
        fn kind(&self) -> Kind {
            Kind::Niri
        }

        fn detail(&self) -> String {
            "wrong".to_owned()
        }

        fn features(&self) -> Features {
            Features::default()
        }

        fn outputs(&mut self) -> Result<Vec<Output>, BackendError> {
            self.0.outputs()
        }

        fn apply(&mut self, layout: &Layout) -> Result<(), BackendError> {
            self.0.apply(layout)
        }
    }
}
