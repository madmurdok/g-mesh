//! One plugin's supervisor: its idle sleep, dirty-file queue, memory limit and
//! crash recovery. Decisions: `docs/adr/0004-daemon-lifecycle.md`.
//!
//! # Lock order
//!
//! The supervisor's lock is taken before the store, never under it: see
//! `storage::index_store`'s module doc.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::process::PluginProcess;
use crate::embedding::EmbeddingPipeline;
use crate::ingest::apply::{FileChangeOutcome, IncompleteWholeProjectPass, SemanticPassOutcome};
use crate::ingest::staleness::{self, StalenessOutcome};
use crate::paths::state_dir::StateDir;
use crate::plugin_manifest::PluginManifest;
use crate::protocol::jsonrpc::is_timeout;
use crate::storage::index_store::{self, IndexStore};

/// Grace for a sleeping plugin to exit after its stdin closes, before it is signalled.
pub(crate) const PLUGIN_EXIT_GRACE: Duration = Duration::from_millis(500);

/// The files changed while the plugin was asleep, in first-seen order and
/// without repeats. Replay must follow edit order so cross-file links end up
/// as the last edit meant; a file saved many times is one reparse, since the
/// plugin diffs against the file on disk now.
#[derive(Debug, Default)]
struct DirtyQueue {
    order: Vec<String>,
    seen: HashSet<String>,
}

impl DirtyQueue {
    fn push(&mut self, file_path: String) {
        if self.seen.insert(file_path.clone()) {
            self.order.push(file_path);
        }
    }

    fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Distinct files queued; read without draining by the replay progress ticker.
    fn len(&self) -> usize {
        self.order.len()
    }

    fn drain(&mut self) -> Vec<String> {
        self.seen.clear();
        std::mem::take(&mut self.order)
    }
}

struct SupervisedPlugin {
    /// `None` while the plugin is asleep.
    process: Option<PluginProcess>,
    dirty: DirtyQueue,
}

/// Owns one language's plugin process across its sleep/wake cycles, and the
/// dirty-file queue that makes sleeping safe. "Is it awake" and "what is
/// queued" live under one lock and are read together, or a file change could
/// be both applied and queued, or neither.
pub struct PluginSupervisor {
    /// Canonicalized: what the plugin is spawned against.
    project_root: PathBuf,
    /// Set once and never replaced: every spawn (first start, the wakes in
    /// `replay_pending` and `ensure_fresh`) must produce the same plugin, or a
    /// project's files get reindexed with the wrong extractor.
    manifest: PluginManifest,
    /// Rewritten on every wake and removed on every sleep, so `cli::status` and
    /// `cli::stop` never read the pid of a plugin that deliberately exited.
    pid_file: PathBuf,
    idle_timeout: Option<Duration>,
    /// Shared with the cold-start bulk walk; construction does no I/O, and the
    /// first [`apply`](EmbeddingPipeline::apply) loads the model lazily.
    embedding: Arc<EmbeddingPipeline>,
    inner: Mutex<SupervisedPlugin>,
    last_activity: Mutex<Instant>,
    /// Mirrors `inner.dirty.is_empty()` so a tool call with nothing queued never
    /// waits behind a reparse holding `inner`. Set inside the lock that queues, so
    /// a stale `false` defers a replay but never loses one.
    pending: AtomicBool,
    /// `[plugin] memoryLimitMb`, resolved once at startup; `None` (default) is off.
    memory_limit_mb: Option<u64>,
    /// Set when [`check_memory_limit`](Self::check_memory_limit) suspends this
    /// language; never cleared for this supervisor's life (config is read once at
    /// startup), so only a restart unsuspends. In memory, not in the index.
    semantic_suspended: AtomicBool,
    /// Makes the "could not sample" log once per supervisor, not once per tick.
    sampling_unavailable_logged: AtomicBool,
    /// Live [`AwakeHold`]s: while non-zero, [`sleep_if_idle`](Self::sleep_if_idle)
    /// leaves the plugin awake. A semantic run holds a language it told a pass
    /// is coming, so earlier languages' long passes cannot idle it out before
    /// its own pass is asked. `sleep_now` and `check_memory_limit` ignore it.
    semantic_holds: AtomicUsize,
    /// The whole-language reindex a file change asked for (GM-507,
    /// [`FileChangeOutcome::ReindexLanguage`]), as `(trigger, reason)`: run by
    /// the registry once this supervisor's lock is released
    /// ([`take_owed_reindex`](Self::take_owed_reindex)).
    owed_reindex: Mutex<Option<(String, String)>>,
    /// Set when a whole-project pass came back incomplete without naming its
    /// files ([`IncompleteWholeProjectPass`]), as a plugin whose engine could
    /// not start answers. The next per-file pass answered complete moves it
    /// to `owed_pass_due` ([`note`](Self::note)).
    owed_pass_armed: AtomicBool,
    /// The whole-project pass to ask again, run by the registry once this
    /// supervisor's lock is released
    /// ([`take_owed_semantic_pass`](Self::take_owed_semantic_pass)).
    owed_pass_due: AtomicBool,
}

/// Keeps a [`PluginSupervisor`] from idling to sleep while it lives
/// ([`PluginSupervisor::hold_awake`]). Dropping it releases the hold and
/// restarts the idle clock from that moment, not from the last request
/// before the hold.
#[must_use = "the plugin is only held awake while the hold lives"]
pub struct AwakeHold {
    supervisor: Arc<PluginSupervisor>,
}

impl Drop for AwakeHold {
    fn drop(&mut self) {
        self.supervisor.semantic_holds.fetch_sub(1, Ordering::SeqCst);
        self.supervisor.touch();
    }
}

impl PluginSupervisor {
    /// The supervised plugin. Taken before the store, never under it.
    fn inner(&self) -> MutexGuard<'_, SupervisedPlugin> {
        index_store::assert_not_held();
        self.inner.lock().unwrap()
    }

    /// Spawns `manifest`'s plugin and records its pid. The manifest is kept for
    /// every later spawn (a wake, a crash relaunch), so the plugin never changes.
    pub fn start(
        project_root: &Path,
        manifest: PluginManifest,
        pid_file: PathBuf,
        idle_timeout: Option<Duration>,
        memory_limit_mb: Option<u64>,
        embedding: Arc<EmbeddingPipeline>,
    ) -> Result<Arc<Self>> {
        let process = PluginProcess::spawn(project_root, &manifest, pid_file.clone())
            .with_context(|| format!("failed to start the {} plugin", manifest.language))?;
        crate::paths::state_dir::write_pid_file(&pid_file, process.pid());

        Ok(Arc::new(Self {
            project_root: project_root.to_path_buf(),
            manifest,
            pid_file,
            idle_timeout,
            embedding,
            inner: Mutex::new(SupervisedPlugin { process: Some(process), dirty: DirtyQueue::default() }),
            last_activity: Mutex::new(Instant::now()),
            pending: AtomicBool::new(false),
            memory_limit_mb,
            semantic_suspended: AtomicBool::new(false),
            sampling_unavailable_logged: AtomicBool::new(false),
            semantic_holds: AtomicUsize::new(0),
            owed_reindex: Mutex::new(None),
            owed_pass_armed: AtomicBool::new(false),
            owed_pass_due: AtomicBool::new(false),
        }))
    }

    /// The manifest's `language`, already checked against the live handshake by
    /// `PluginProcess::spawn`.
    pub fn language(&self) -> &str {
        &self.manifest.language
    }

    /// This supervisor's manifest: always the one it was spawned with.
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    /// The plugin's pid right now, or `None` while it is asleep. Changes across a
    /// crash relaunch and a sleep/wake cycle.
    pub fn pid(&self) -> Option<u32> {
        self.inner().process.as_ref().map(PluginProcess::pid)
    }

    /// Hands the running plugin a new round-trip budget; a no-op while asleep
    /// (the next wake reads the env override afresh).
    #[cfg(test)]
    pub(crate) fn set_round_trip_timeouts(&self, timeouts: crate::daemon::plugin_host::RoundTripTimeouts) {
        let mut inner = self.inner();
        if let Some(process) = inner.process.as_mut() {
            process.set_round_trip_timeouts(timeouts);
        }
    }

    /// Whether anything is queued for the next wake; cheap enough for every tool call.
    pub fn has_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// How many files are queued: a snapshot under the lock `replay_pending`
    /// holds, `0` once it has drained the queue.
    pub fn pending_len(&self) -> usize {
        self.inner().dirty.len()
    }

    /// The watcher thread's entry point: reindex `file_path` now if the plugin is
    /// awake, or queue it for the next wake. Failures are logged and dropped, so
    /// one bad file never takes the watcher thread down.
    pub fn file_changed(&self, conn: &IndexStore, file_path: String) {
        crate::log_timing!("route file={file_path} language={}", self.manifest.language);
        let mut inner = self.inner();
        crate::log_timing!("plugin_taken file={file_path} queued={}", inner.process.is_none());
        let Some(process) = inner.process.as_ref() else {
            inner.dirty.push(file_path);
            self.pending.store(true, Ordering::SeqCst);
            return;
        };
        // Stamped before the round trip, so an idle check during a long reparse
        // measures from its start.
        self.touch();
        let retry_path = file_path.clone();
        let applied =
            process.apply_file_change(conn, file_path, &self.embedding, self.is_semantic_suspended());
        if let Err(err) = applied.map(|outcome| self.note(&retry_path, outcome)) {
            if is_timeout(&err) {
                // A timed-out request is not replayed inline (the plugin may have been
                // mid-write, and it has already been killed and relaunched). Queue it
                // like a change seen while asleep, so the next `replay_pending` sends it
                // to the fresh process instead of dropping it.
                crate::log_role!(
                    "{} plugin timed out applying a file change ({err:#}) - \
                     the plugin was relaunched and {retry_path} is queued for replay",
                    self.manifest.language
                );
                inner.dirty.push(retry_path);
                self.pending.store(true, Ordering::SeqCst);
            } else {
                crate::log_role!("failed to apply file change: {err:#}");
            }
        }
    }

    /// Brings the index up to date with everything queued while the plugin was
    /// asleep, waking it if needed. Returns how many queued files were replayed:
    /// `0`, without touching the plugin, when nothing is queued.
    pub fn replay_pending(&self, conn: &IndexStore) -> Result<usize> {
        let mut inner = self.inner();
        if inner.dirty.is_empty() {
            self.pending.store(false, Ordering::SeqCst);
            return Ok(0);
        }

        // Spawned before the queue is drained, so a plugin that fails to start
        // leaves the queue intact for the next request to retry.
        if inner.process.is_none() {
            let process = PluginProcess::spawn(&self.project_root, &self.manifest, self.pid_file.clone())
                .with_context(|| format!("failed to wake the {} plugin", self.manifest.language))?;
            crate::paths::state_dir::write_pid_file(&self.pid_file, process.pid());
            inner.process = Some(process);
        }

        let queued = inner.dirty.drain();
        self.pending.store(false, Ordering::SeqCst);
        // Lists the paths, so the log tells a queue replay from a project rescan.
        crate::log_role!(
            "waking the {} plugin to replay {} queued file change(s): {}",
            self.manifest.language,
            queued.len(),
            queued.join(", ")
        );

        let process = inner.process.as_ref().expect("just spawned or already running");
        self.touch();
        let semantic_suspended = self.is_semantic_suspended();
        let mut replayed = 0;
        for file_path in &queued {
            match process.apply_file_change(conn, file_path.clone(), &self.embedding, semantic_suspended) {
                Ok(outcome) => {
                    self.note(file_path, outcome);
                    replayed += 1;
                }
                // One unreadable file does not cost the rest of the queue its replay.
                Err(err) => {
                    crate::log_role!("failed to replay queued change to {file_path}: {err:#}")
                }
            }
        }
        Ok(replayed)
    }

    /// Runs a whole-project semantic pass - or, with `file_paths`, a residual
    /// language's pass over its owed files (`PluginProcess::semantic_pass`) -
    /// if the plugin is awake. Returns its outcome, or `None` when it did not
    /// run; a sleeping plugin is left asleep. A suspended language answers
    /// `Ok(None)` first: core never sends `semanticPass` to a suspended
    /// language, and both `daemon::semantic` and `daemon::workspace_reindex` go
    /// through this gate. The timeout scales with `file_count`.
    pub fn semantic_pass(
        &self,
        conn: &IndexStore,
        file_paths: Vec<String>,
        file_count: usize,
    ) -> Result<Option<SemanticPassOutcome>> {
        if self.is_semantic_suspended() {
            return Ok(None);
        }
        let inner = self.inner();
        let Some(process) = inner.process.as_ref() else { return Ok(None) };
        self.touch();
        let outcome = process.semantic_pass(conn, file_paths, file_count, &self.embedding);
        if outcome.as_ref().is_err_and(|err| err.downcast_ref::<IncompleteWholeProjectPass>().is_some()) {
            self.owed_pass_armed.store(true, Ordering::SeqCst);
        }
        outcome.map(Some)
    }

    /// Tells the plugin a whole-project pass is owed, so it can start its
    /// engine before [`semantic_pass`](Self::semantic_pass) asks
    /// (`PluginProcess::notify_prepare_semantic_pass`). Returns whether it was
    /// told. Gated like `semantic_pass`: a suspended language, or a sleeping
    /// plugin, is left alone.
    pub fn prepare_semantic_pass(&self) -> Result<bool> {
        if self.is_semantic_suspended() {
            return Ok(false);
        }
        let inner = self.inner();
        let Some(process) = inner.process.as_ref() else { return Ok(false) };
        self.touch();
        process.notify_prepare_semantic_pass()
    }

    /// Tells a running plugin that `file_paths` were created in one batch,
    /// before their own `fileChanged`s reach it
    /// (`PluginProcess::notify_files_created`). Returns whether it was told.
    ///
    /// Never spawns, wakes or queues: a sleeping plugin's wake, like a fresh
    /// spawn, builds its model from the disk after the batch, so it already
    /// sees every created file, and its `DirtyQueue` replays each one per file.
    pub fn files_created(&self, file_paths: &[String]) -> Result<bool> {
        let inner = self.inner();
        let Some(process) = inner.process.as_ref() else { return Ok(false) };
        self.touch();
        process.notify_files_created(file_paths)
    }

    /// Runs `f` under this supervisor's serialization lock, the one every plugin
    /// round trip here takes. A workspace reindex must be atomic against a file
    /// change, or a `fileChanged` diff committed between its delete and its
    /// re-walk is resurrected or wiped. `f` may use the store (this lock first,
    /// the store inside it) but must not take this lock again. `f` gets the live
    /// process if the plugin is awake; nothing here wakes a sleeping one.
    pub fn with_exclusive_access<T>(&self, f: impl FnOnce(Option<&PluginProcess>) -> T) -> T {
        let inner = self.inner();
        self.touch();
        f(inner.process.as_ref())
    }

    /// [`with_exclusive_access`](Self::with_exclusive_access), waking the
    /// plugin first if it is asleep: `f` always gets a live process. A plugin
    /// that fails to start is the error, and `f` does not run.
    pub fn with_awake_exclusive_access<T>(&self, f: impl FnOnce(&PluginProcess) -> T) -> Result<T> {
        let mut inner = self.inner();
        if inner.process.is_none() {
            let process = PluginProcess::spawn(&self.project_root, &self.manifest, self.pid_file.clone())
                .with_context(|| format!("failed to wake the {} plugin", self.manifest.language))?;
            crate::paths::state_dir::write_pid_file(&self.pid_file, process.pid());
            inner.process = Some(process);
        }
        self.touch();
        Ok(f(inner.process.as_ref().expect("just spawned or already running")))
    }

    /// Synchronously reindexes `file_path` if it changed since it was last
    /// indexed: the safety net for a change the watcher never saw (made while the
    /// daemon was down, or dropped by the backend). The common case resolves off
    /// `indexed_files` alone, without the plugin lock; only a reindex wakes it.
    pub fn ensure_fresh(&self, conn: &IndexStore, file_path: &str) -> Result<StalenessOutcome> {
        self.ensure_fresh_with(conn, file_path, false)
    }

    /// [`ensure_fresh`](Self::ensure_fresh) with the reparse's per-file
    /// semantic pass left out: the caller runs one scoped pass over every
    /// file it reparsed this way (the seeded start, `daemon::seed`).
    pub fn ensure_fresh_structural(&self, conn: &IndexStore, file_path: &str) -> Result<StalenessOutcome> {
        self.ensure_fresh_with(conn, file_path, true)
    }

    fn ensure_fresh_with(
        &self,
        conn: &IndexStore,
        file_path: &str,
        defer_semantic: bool,
    ) -> Result<StalenessOutcome> {
        if !conn.with(|conn| staleness::is_stale(conn, &self.project_root, file_path))? {
            return Ok(StalenessOutcome::AlreadyFresh);
        }

        let mut inner = self.inner();
        if inner.process.is_none() {
            let process = PluginProcess::spawn(&self.project_root, &self.manifest, self.pid_file.clone())
                .with_context(|| {
                    format!(
                        "failed to wake the {} plugin for a query-time staleness check",
                        self.manifest.language
                    )
                })?;
            crate::paths::state_dir::write_pid_file(&self.pid_file, process.pid());
            inner.process = Some(process);
        }
        self.touch();
        let process = inner.process.as_ref().expect("just spawned or already running");
        // A suspended language and a deferred pass both take the reparse's
        // structural-only branch.
        let (outcome, change) = process.ensure_fresh(
            conn,
            file_path,
            &self.embedding,
            self.is_semantic_suspended() || defer_semantic,
        )?;
        self.note(file_path, change);
        Ok(outcome)
    }

    /// Keeps the whole-language reindex `outcome` asks for, if any, for
    /// [`take_owed_reindex`](Self::take_owed_reindex); the first one asked
    /// for wins, since one reindex covers every later edit too. A per-file
    /// pass answered complete after an incomplete whole-project one makes
    /// that whole-project pass due again
    /// ([`take_owed_semantic_pass`](Self::take_owed_semantic_pass)): the
    /// plugin's engine runs now (a language server was installed meanwhile),
    /// and without it only edited files would get semantic edges until a
    /// restart.
    fn note(&self, trigger: &str, outcome: FileChangeOutcome) {
        match outcome {
            FileChangeOutcome::ReindexLanguage { reason } => {
                let mut owed = self.owed_reindex.lock().unwrap();
                if owed.is_none() {
                    *owed = Some((trigger.to_string(), reason));
                }
            }
            FileChangeOutcome::Applied { semantic_complete: true, .. } => {
                if self.owed_pass_armed.swap(false, Ordering::SeqCst) {
                    self.owed_pass_due.store(true, Ordering::SeqCst);
                }
            }
            FileChangeOutcome::Applied { semantic_complete: false, .. } => {}
        }
    }

    /// Whether the whole-project pass is due again since the last call
    /// ([`note`](Self::note)). The caller runs it
    /// (`PluginRegistry::run_owed_semantic_pass`) outside this supervisor's
    /// lock, which the pass takes.
    pub(crate) fn take_owed_semantic_pass(&self) -> bool {
        self.owed_pass_due.swap(false, Ordering::SeqCst)
    }

    /// The whole-language reindex a file change asked for since the last
    /// call, as `(trigger, reason)`. The caller runs it
    /// (`PluginRegistry::run_owed_reindex`): it takes this supervisor's lock,
    /// so the file change that asked for it could not.
    pub(crate) fn take_owed_reindex(&self) -> Option<(String, String)> {
        self.owed_reindex.lock().unwrap().take()
    }

    /// Puts the plugin to sleep if it has gone [`idle_timeout`] without work
    /// and no [`AwakeHold`] is live. Returns whether it actually slept.
    ///
    /// [`idle_timeout`]: IdleTimeouts::plugin
    pub fn sleep_if_idle(&self) -> bool {
        let Some(timeout) = self.idle_timeout else { return false };
        // Checked outside the lock so a busy plugin's tick never queues behind
        // the reparse keeping it busy...
        if self.is_held_awake() || self.idle_for() < timeout {
            return false;
        }
        let mut inner = self.inner();
        // ...and again inside it, because the round trip just waited on is
        // activity that calls the sleep off, and a hold may have been taken
        // meanwhile.
        if self.is_held_awake() || self.idle_for() < timeout {
            return false;
        }
        let Some(process) = inner.process.take() else { return false };
        self.put_to_sleep(process, &format!("idle for {timeout:?}"));
        true
    }

    /// Stops the plugin however idle it is: the core's way out, so the plugin is
    /// reaped deliberately rather than left to notice its parent's pipes closing.
    pub fn sleep_now(&self, reason: &str) {
        let mut inner = self.inner();
        let Some(process) = inner.process.take() else { return };
        self.put_to_sleep(process, reason);
    }

    /// Whether this language's semantic passes are suspended. Gates the per-file
    /// `semanticPass` round trip and [`semantic_pass`](Self::semantic_pass).
    pub fn is_semantic_suspended(&self) -> bool {
        self.semantic_suspended.load(Ordering::SeqCst)
    }

    /// Samples this plugin's process-tree RSS (`daemon::memory::process_tree_rss_mb`)
    /// and suspends the language on a confirmed overage. Early-outs, in order:
    ///
    /// - `memory_limit_mb` unset: returns before taking any lock or sampling.
    /// - The plugin is asleep (idle, or already suspended).
    /// - A sample answers `None`: no evidence; logged once per supervisor.
    /// - Measured at or under the limit.
    /// - Over the limit once: suspends only if an immediate second sample is over
    ///   too. Suspension is irreversible for this daemon's life, and one reading of
    ///   an unstable process tree is not evidence of a sustained overage.
    ///
    /// Suspending sleeps the plugin with a reason naming the limit and the
    /// measured figures, sets `semantic_suspended`, and writes a
    /// `plugin-<language>.suspended` marker so `g-mesh status` can report it.
    pub fn check_memory_limit(&self) {
        self.check_memory_limit_sampled_by(super::memory::process_tree_rss_mb);
    }

    /// [`check_memory_limit`](Self::check_memory_limit)'s body with the sampler
    /// as a parameter, so tests can script a sequence of readings.
    pub(crate) fn check_memory_limit_sampled_by(&self, sample: impl Fn(u32) -> Option<u64>) {
        let Some(limit_mb) = self.memory_limit_mb else { return };
        let mut inner = self.inner();
        let Some(process) = inner.process.as_ref() else { return };
        let pid = process.pid();

        let Some(measured_mb) = sample(pid) else {
            self.log_sampling_unavailable_once(pid);
            return;
        };
        if measured_mb <= limit_mb {
            return;
        }

        // Suspension is irreversible, so it waits for a second reading that agrees.
        let Some(confirmed_mb) = sample(pid) else {
            self.log_sampling_unavailable_once(pid);
            return;
        };
        if confirmed_mb <= limit_mb {
            crate::log_role!(
                "the {} plugin's process tree read {measured_mb}MB against a \
                 memoryLimitMb of {limit_mb}MB, but a confirming sample read {confirmed_mb}MB - \
                 treating that as a transient member of the tree rather than a sustained overage, \
                 and leaving the plugin running",
                self.manifest.language
            );
            return;
        }

        let process = inner.process.take().expect("checked Some above");
        self.semantic_suspended.store(true, Ordering::SeqCst);
        let reason = format!(
            "memoryLimitMb {limit_mb}MB exceeded - measured {measured_mb}MB across its process \
             tree and confirmed at {confirmed_mb}MB by a second sample"
        );
        self.write_suspended_marker(&reason);
        self.put_to_sleep(process, &reason);
    }

    /// The "no evidence either way" log, emitted once per supervisor.
    fn log_sampling_unavailable_once(&self, pid: u32) {
        if !self.sampling_unavailable_logged.swap(true, Ordering::SeqCst) {
            crate::log_role!(
                "could not sample the {} plugin's process-tree memory \
                 (pid {pid}) - memoryLimitMb has nothing to enforce against until a later \
                 sample succeeds; logged once",
                self.manifest.language
            );
        }
    }

    /// This language's suspension marker: next to the pid file and named the same
    /// way, so `cli::status`/`cli::stop` find it by listing the state directory.
    fn suspended_marker_path(&self) -> PathBuf {
        StateDir::at(
            self.pid_file.parent().expect("a pid file is always inside the project's state directory"),
        )
        .plugin_suspended_marker(&self.manifest.language)
    }

    /// Best-effort write of the suspension marker, temp-then-rename like
    /// [`crate::paths::state_dir::write_pid_file`] so a reader never sees a half-written one;
    /// `reason` is the only record of why a language was suspended.
    fn write_suspended_marker(&self, reason: &str) {
        let path = self.suspended_marker_path();
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        if let Err(err) = fs::write(&temporary, format!("{reason}\n")) {
            crate::log_role!("failed to write suspension marker {}: {err}", temporary.display());
            return;
        }
        if let Err(err) = fs::rename(&temporary, &path) {
            crate::log_role!("failed to put suspension marker {} in place: {err}", path.display());
            let _ = fs::remove_file(&temporary);
        }
    }

    /// Shared tail of every sleep path. The caller has already taken the process
    /// out of `inner`, so this cannot fail.
    fn put_to_sleep(&self, process: PluginProcess, reason: &str) {
        let pid = process.pid();
        if let Err(err) = process.shutdown(PLUGIN_EXIT_GRACE) {
            crate::log_role!("the plugin (pid {pid}) did not shut down cleanly: {err:#}");
        }
        // Removed: a pid file naming a deliberately exited process reads as a
        // crashed daemon to `cli::stop` and `cli::status`.
        let _ = fs::remove_file(&self.pid_file);
        crate::log_role!(
            "{} plugin (pid {pid}) put to sleep - {reason}; file changes will be \
             queued until a request needs it again",
            self.manifest.language
        );
    }

    fn touch(&self) {
        *self.last_activity.lock().unwrap() = Instant::now();
    }

    /// Keeps the plugin from idling to sleep until the returned hold drops.
    /// Only [`sleep_if_idle`](Self::sleep_if_idle) honours it: `sleep_now`
    /// (core shutdown) and `check_memory_limit` (a deliberate suspension) do
    /// not. It does not wake a plugin that is already asleep.
    pub fn hold_awake(self: &Arc<Self>) -> AwakeHold {
        self.semantic_holds.fetch_add(1, Ordering::SeqCst);
        AwakeHold { supervisor: Arc::clone(self) }
    }

    fn is_held_awake(&self) -> bool {
        self.semantic_holds.load(Ordering::SeqCst) > 0
    }

    fn idle_for(&self) -> Duration {
        self.last_activity.lock().unwrap().elapsed()
    }
}
#[cfg(test)]
mod tests;
