//! One [`PluginSupervisor`] per language, spawned the first time a file of
//! that language is actually touched.
//!
//! It answers the two questions the rest of the daemon has about plugins -
//! *which* plugin claims this file (through its [`LanguageRouter`], built
//! from discovery's results) and *is it running yet* - and dispatches file
//! changes to the supervisor of the language that claims them, while
//! `PluginSupervisor` and `PluginProcess` run one plugin each. The
//! reconciliation of the index with the disk is a second `impl` block of
//! this type, in `plugin_host::reconcile`. See
//! `docs/architecture/plugin-modularity.md`'s Components and Data Flow
//! sections; this module implements the `PluginRegistry` described there.
//!
//! # Lazy, not eager
//!
//! Nothing is spawned by [`PluginRegistry::new`]. A plugin costs a real
//! process (for the bundled JS/TS one, a Node runtime with the TypeScript
//! compiler in it), and a project with no `.py` file in it must not pay for a
//! Python plugin that would have nothing to say - the resource-footprint
//! constraint the architecture doc rejects eager spawning on. The first file
//! of a language is what brings its plugin up, and from that moment the
//! supervisor's existing sleep/wake and crash-recovery machinery takes over
//! unchanged.
//!
//! # Independence between languages
//!
//! Each language's supervisor owns its own process, its own dirty-file queue
//! and its own idle timer, so a plugin that crashes, hangs or sleeps affects
//! exactly the files its own manifest claims. A change must keep that: no
//! state shared between languages' supervisors may let one plugin's failure
//! stop another's files from being indexed.
//!
//! # Lock order, and why nothing waits behind a spawn
//!
//! `supervisors` is the outermost lock in the daemon (the whole order is in
//! `storage::index_store`'s module doc). It is released before any caller
//! touches the supervisor it got back, and it is only ever held for a map
//! lookup or a single insert/remove - never across a spawn, which would
//! stall every other caller of the map, including the `has_pending` check
//! every MCP tool call makes.
//!
//! [`SupervisorSlot`] makes that possible: a language being spawned right now
//! has a `Spawning` marker in the map from before the lock is released until
//! after the spawn ends, so the get-or-insert that rules out a double spawn is
//! still one short critical section, and the spawn itself happens with no lock
//! held at all. Readers skip a `Spawning` slot (there is no process to sleep,
//! no queue to replay and no idle timer to check behind it yet); a second
//! caller wanting the *same* language waits on the marker itself rather than
//! on the map. See [`SpawnInProgress`] and [`SpawnReservation`].
//!
//! An `RwLock` alone would not have fixed this and is not what this uses: the
//! problem was never that readers exclude each other, it was that one writer
//! held the map for hundreds of milliseconds. A write guard taken across the
//! same spawn would block readers for exactly as long. Once the spawn happens
//! outside the lock there is nothing left for a read/write split to buy - every
//! remaining critical section is a hash lookup.
//!
//! # Wired into `daemon::run`
//!
//! `daemon::run` holds one `Arc<PluginRegistry>`: `discover(default_roots())`'s
//! result becomes this registry at startup (a `discover()` failure is a hard
//! daemon-startup failure, like a bad manifest), the watcher loop calls
//! [`file_changed`](PluginRegistry::file_changed), `daemon::lifecycle::supervise`
//! drives every active supervisor's idle timer through
//! [`sleep_if_idle_all`](PluginRegistry::sleep_if_idle_all) /
//! [`sleep_all_now`](PluginRegistry::sleep_all_now), and the MCP layer wakes
//! and queries plugins through
//! [`replay_pending`](PluginRegistry::replay_pending) /
//! [`ensure_fresh`](PluginRegistry::ensure_fresh). Each supervisor records
//! its pid in a file of its own language
//! ([`pid_file_for`](PluginRegistry::pid_file_for)), on a crash relaunch as
//! on a sleep, so two languages never step on each other's record;
//! `cli::status`/`cli::stop`/`cli::clean` read every `plugin-<language>.pid`
//! file present ([`StateDir::plugin_pid_files`]).
//!
//! # The index's generation string
//!
//! [`indexer_version`] (in `plugin_manifest::fingerprint`, re-exported here)
//! hashes every discovered plugin, so `daemon::run` discovers plugins
//! *before* it opens and validates the index: with N plugins, "is what is in
//! this index still what today's pipeline would produce?" cannot be answered
//! by looking at one of them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};

use crate::daemon::path_case;
use crate::daemon::plugin_host::{LanguageRouter, PluginSupervisor};
use crate::daemon::watch_loop::WatcherClock;
use crate::embedding::EmbeddingPipeline;
use crate::ingest::staleness::{self, StalenessOutcome};
use crate::mcp::PathCoverage;
use crate::paths::state_dir::StateDir;
pub use crate::plugin_manifest::fingerprint::indexer_version;
use crate::plugin_manifest::DiscoveredPlugins;
use crate::project_walk::extension_of;
use crate::storage::index_store::{self, IndexStore};
use crate::storage::language_outcome::LanguageOutcome;
use crate::storage::schema;

/// What the `supervisors` map holds for one language: a plugin that is up, or
/// the reservation left behind by whoever is bringing it up right now.
///
/// The second arm is what keeps the map lock short (see this module's doc
/// comment). A spawn is hundreds of milliseconds of process launch and
/// handshake; a map entry saying "someone is already doing that" costs one
/// pointer and lets the map lock be released for every bit of it.
#[derive(Clone)]
enum SupervisorSlot {
    /// A spawn is in flight. Cloned out from under the map lock by whoever
    /// needs to wait for it - never waited on while that lock is held.
    Spawning(Arc<SpawnInProgress>),
    /// The plugin is up, and this is the supervisor every caller for this
    /// language gets from now on.
    Running(Arc<PluginSupervisor>),
}

impl SupervisorSlot {
    /// The supervisor behind this slot, or `None` while its spawn is still in
    /// flight.
    ///
    /// `None` rather than a wait, because every caller of
    /// [`PluginRegistry::active_supervisors`] is asking about a *live* plugin:
    /// a language still spawning has no process to put to sleep, no queue to
    /// replay and no idle timer that could have expired, so there is nothing
    /// for those callers to do about it even once it arrives. Waiting would
    /// buy them exactly the stall this design exists to remove.
    fn running(&self) -> Option<Arc<PluginSupervisor>> {
        match self {
            Self::Running(supervisor) => Some(Arc::clone(supervisor)),
            Self::Spawning(_) => None,
        }
    }
}

/// The rendezvous behind a [`SupervisorSlot::Spawning`] entry: how a second
/// caller for the same language finds out how the first one's spawn ended.
///
/// The outcome is carried here rather than left for waiters to re-read out of
/// the map because a *failed* spawn leaves no map entry at all (a failure
/// memoizes nothing - see [`PluginRegistry::get_or_spawn`]), so "look again"
/// would say "absent" and send every waiter off to repeat a spawn that has
/// just been shown not to work. Answering them with the failure the spawn
/// actually hit is both cheaper and more honest.
struct SpawnInProgress {
    /// `None` until the spawning thread settles it.
    ///
    /// The failure side is a rendered string, not an `anyhow::Error`: one
    /// failure has to be handed to arbitrarily many waiters and
    /// `anyhow::Error` is not `Clone`. `{err:#}` keeps the whole context
    /// chain, which is all any caller here does with it anyway (every one of
    /// them logs it).
    outcome: Mutex<Option<Result<Arc<PluginSupervisor>, String>>>,
    settled: Condvar,
}

impl SpawnInProgress {
    fn new() -> Arc<Self> {
        Arc::new(Self { outcome: Mutex::new(None), settled: Condvar::new() })
    }

    /// Blocks until the spawn this marker stands for has ended, and answers
    /// with whatever it produced.
    ///
    /// Called with no other lock held - in particular not the map's, which is
    /// the entire point - so a language spawning slowly holds up only the
    /// callers that asked for that same language.
    fn wait(&self) -> Result<Arc<PluginSupervisor>> {
        let mut outcome = self.outcome.lock().unwrap();
        while outcome.is_none() {
            outcome = self.settled.wait(outcome).unwrap();
        }
        match outcome.as_ref().expect("the loop above only exits once it is settled") {
            Ok(supervisor) => Ok(Arc::clone(supervisor)),
            Err(message) => Err(anyhow!("{message}")),
        }
    }

    /// Publishes how the spawn ended and releases everyone waiting on it.
    fn settle(&self, outcome: Result<Arc<PluginSupervisor>, String>) {
        *self.outcome.lock().unwrap() = Some(outcome);
        self.settled.notify_all();
    }
}

/// The [`SupervisorSlot::Spawning`] entry one caller put in the map, and the
/// promise that it is replaced (on success) or removed (on failure) however
/// the spawn ends.
///
/// A guard rather than a plain pair of statements because "however it ends"
/// includes a panic. A reservation left behind by a thread that unwound would
/// be a language nothing can ever spawn again and a marker every later caller
/// waits on forever - a hang, where the old code's equivalent (a panic while
/// holding the map lock) was at least a loud, poisoned-mutex failure. [`Drop`]
/// below turns it back into a loud one.
struct SpawnReservation<'registry> {
    registry: &'registry PluginRegistry,
    language: String,
    marker: Arc<SpawnInProgress>,
    settled: bool,
}

impl SpawnReservation<'_> {
    /// Hands `spawned` back to the caller after making it the map's answer for
    /// this language and releasing anyone who waited on it.
    ///
    /// The map is updated *before* the marker is settled, so a waiter released
    /// by it can never observe a supervisor that
    /// [`PluginRegistry::active_supervisors`] would still be blind to.
    fn settle(&mut self, spawned: Result<Arc<PluginSupervisor>>) -> Result<Arc<PluginSupervisor>> {
        let published = {
            let mut supervisors = self.registry.supervisors.lock().unwrap();
            match &spawned {
                Ok(supervisor) => {
                    supervisors
                        .insert(self.language.clone(), SupervisorSlot::Running(Arc::clone(supervisor)));
                    Ok(Arc::clone(supervisor))
                }
                // A spawn that failed memoizes nothing, so the reservation
                // goes too: the next file of this language tries again, which
                // is the right behaviour for a plugin whose runtime is missing
                // or briefly unavailable.
                Err(err) => {
                    supervisors.remove(&self.language);
                    Err(format!("{err:#}"))
                }
            }
        };
        self.marker.settle(published);
        self.settled = true;
        spawned
    }
}

impl Drop for SpawnReservation<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        // Only reachable while unwinding out of the spawn, so this deviates
        // from the `.lock().unwrap()` this module uses everywhere else: a
        // second panic here would abort the process outright, and the point of
        // this guard is to leave a *reportable* failure behind rather than a
        // permanently wedged language.
        if let Ok(mut supervisors) = self.registry.supervisors.lock() {
            supervisors.remove(&self.language);
        }
        self.marker.settle(Err(format!(
            "the thread spawning the {} plugin panicked before it finished",
            self.language
        )));
    }
}

/// The daemon's plugins: what was discovered, and which of them are running.
///
/// The `pub(super)` fields are touched only by the sibling `plugin_host`
/// modules (`reconcile.rs`); everything outside goes through methods.
pub struct PluginRegistry {
    /// Canonicalized, exactly as [`PluginSupervisor`] wants it - every
    /// supervisor this registry creates is spawned against the same root.
    pub(super) project_root: PathBuf,
    /// The project's state directory - `~/.g-mesh/projects/<hash>/` - taken
    /// as an explicit argument rather than recomputed from `project_root`
    /// via `storage::connection::project_dir`. Those two must not be
    /// conflated: `daemon::run` hashes its state directory from the *raw*
    /// root it was given (`dir`), matching the socket, the main pid file,
    /// and the index it already opened, but passes this registry the
    /// *canonicalized* root (`canonical_root`) for spawning plugins against,
    /// because that is what lets `relative_wire_path` turn a
    /// `ProjectWatcher`-reported path back into a project-relative one (see
    /// `daemon::run`'s own comment on `canonical_root`). On a filesystem
    /// where the two differ as strings - `/var` vs. `/private/var` on macOS,
    /// which is exactly what `tempfile::tempdir()` returns there - hashing
    /// the canonicalized root instead of reusing `dir` would put every
    /// `plugin-<language>.pid` file in a *different* directory than every
    /// other piece of this project's state, and `cli::status`/`cli::stop`
    /// (which read `dir`, not this type) would never find them.
    state_dir: PathBuf,
    /// Routing over discovery's output, built once in [`new`](Self::new) from
    /// the same root as `project_root` and never rebuilt: a plugin install
    /// takes effect on the next start.
    pub(super) router: LanguageRouter,
    /// Handed to every supervisor as it is created, so all languages honor
    /// the one `plugin.idleTimeoutMinutes` the project configured.
    idle_timeout: Option<Duration>,
    /// Handed to every supervisor as it is created, exactly like
    /// `idle_timeout` beside it - `[plugin] memoryLimitMb` is
    /// one number for every language, not a per-language override (see the
    /// architecture doc's "Plugin memory limit" section for why).
    memory_limit_mb: Option<u64>,
    /// Shared with every supervisor and with the cold-start bulk walk - one
    /// pipeline, one lazily-loaded model, however many plugins ask it to
    /// embed something.
    embedding: Arc<EmbeddingPipeline>,
    /// language -> its supervisor, or the reservation standing in for one
    /// while it is being spawned ([`SupervisorSlot`]), filled in lazily by
    /// [`get_or_spawn`](Self::get_or_spawn). A language absent from this map
    /// is one whose files this daemon has not seen yet, not one that failed.
    ///
    /// Held for a lookup or a single insert/remove and nothing else - see this
    /// module's doc comment for why that is a hard rule and not a preference.
    supervisors: Mutex<HashMap<String, SupervisorSlot>>,
    /// Extensions already reported as unclaimed. A mixed-language repo where
    /// only some languages have plugins is an expected steady state, not an
    /// error, so it gets one line per extension for the whole daemon run
    /// rather than one per file - see [`unroutable_notice`](Self::unroutable_notice).
    unroutable: Mutex<HashSet<String>>,
    /// Languages whose bulk walk failed, set by the walk (or seeded from its
    /// recorded outcomes at startup); a language leaves it only when a start's
    /// retry has swapped it in. Their files are not routed: a single-file
    /// update would put part of a language into an index that holds it wholly
    /// or not at all (ADR 0021).
    failed_languages: Mutex<HashSet<String>>,
    /// When the watcher's consumer last took an event; read by the MCP host.
    watcher_clock: WatcherClock,
    /// language -> the files a `.gitignore` change would have added to it,
    /// left out by [`GITIGNORE_REINDEX_GUARD`](super::GITIGNORE_REINDEX_GUARD). Filled and trimmed by
    /// [`gitignore_changed`](Self::gitignore_changed); a language's set is
    /// cleared by its whole-language reindex
    /// ([`clear_deferred_unignores`](Self::clear_deferred_unignores)), and a
    /// file leaves it when its own change is routed
    /// ([`file_changed`](Self::file_changed)). In memory only: a restart
    /// rebuilds it from [`recheck_gitignores_since_index`](Self::recheck_gitignores_since_index),
    /// which runs before the start's reconcile. Held for a lookup or an update
    /// and nothing else.
    pub(super) deferred_unignores: Mutex<BTreeMap<String, HashSet<String>>>,
}

impl PluginRegistry {
    /// The canonicalized project root, for the one caller that needs to read
    /// the project's files rather than route a request about them: the MCP
    /// server, whose handlers answer out of the index and so have no root of
    /// their own. `find_definition` uses it to return the source its
    /// coordinates point at.
    ///
    /// Read-only by design. Nothing outside this module may substitute a root -
    /// every supervisor a registry spawns is bound to this one, and two answers
    /// about "the project" disagreeing on which project would be a bug with no
    /// visible symptom.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// The embedding pipeline every supervisor this registry spawns already
    /// shares, for the callers that walk a language in bulk
    /// (`daemon::workspace_reindex`, `daemon::bulk_index::walk_one_language`)
    /// and apply each committed batch to it.
    pub(crate) fn embedding(&self) -> &Arc<EmbeddingPipeline> {
        &self.embedding
    }

    /// The project's state directory, where `daemon::workspace_reindex` puts
    /// its staging index.
    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Builds a registry over `discovered`. Spawns nothing - see this
    /// module's doc comment.
    pub fn new(
        project_root: &Path,
        state_dir: PathBuf,
        discovered: DiscoveredPlugins,
        idle_timeout: Option<Duration>,
        memory_limit_mb: Option<u64>,
        embedding: Arc<EmbeddingPipeline>,
    ) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            state_dir,
            router: LanguageRouter::new(project_root, discovered),
            idle_timeout,
            memory_limit_mb,
            embedding,
            supervisors: Mutex::new(HashMap::new()),
            unroutable: Mutex::new(HashSet::new()),
            failed_languages: Mutex::new(HashSet::new()),
            watcher_clock: WatcherClock::new(),
            deferred_unignores: Mutex::new(BTreeMap::new()),
        }
    }

    /// When the watcher's consumer last took an event off the watcher.
    pub(crate) fn watcher_clock(&self) -> &WatcherClock {
        &self.watcher_clock
    }

    /// Records the languages the bulk walk failed, replacing any earlier set.
    pub(crate) fn set_failed_languages(&self, languages: impl IntoIterator<Item = String>) {
        let mut failed = self.failed_languages.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *failed = languages.into_iter().collect();
    }

    /// Loads the languages the last walk failed (`language_outcome` rows
    /// recorded as `Failed`), so a failed language stays out of single-file
    /// updates across daemon restarts, not only in the process that walked:
    /// see `docs/adr/0021-per-language-bulk-outcome.md`, section 2. The daemon
    /// calls it once at startup, before anything that routes a file (the tool
    /// listener, the watcher's consumer) exists; a later walk replaces the set
    /// with its own result.
    ///
    /// A table that cannot be read leaves the set empty rather than failing
    /// startup: the structural index is otherwise usable, and refusing to
    /// serve it over this table would turn a degraded guarantee into an outage.
    pub(crate) fn seed_failed_languages(&self, conn: &IndexStore) {
        match conn.with(schema::language_outcomes) {
            Ok(outcomes) => {
                self.set_failed_languages(outcomes.into_iter().filter_map(|(language, outcome)| {
                    matches!(outcome, LanguageOutcome::Failed { .. }).then_some(language)
                }))
            }
            Err(err) => crate::log_role!(
                "could not read the recorded language outcomes - failed languages are not \
                 excluded from incremental updates until the next walk: {err:#}"
            ),
        }
    }

    /// Removes `language` from the failed set, so its files are routed again.
    /// Called once a retry has swapped the whole language in and recorded its
    /// staleness baselines.
    pub(crate) fn clear_failed_language(&self, language: &str) {
        self.failed_languages.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(language);
    }

    /// Whether the bulk walk failed `language`, so its files are not routed.
    pub(crate) fn is_failed_language(&self, language: &str) -> bool {
        self.failed_languages.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(language)
    }

    /// The routing answers discovery gives: which plugin claims a path, and
    /// what each discovered manifest declares.
    pub(crate) fn router(&self) -> &LanguageRouter {
        &self.router
    }

    /// Why the index can hold nothing of `file_path`
    /// ([`LanguageRouter::coverage`]), with this registry's failed languages.
    pub(crate) fn path_coverage(&self, file_path: &str) -> Option<PathCoverage> {
        self.router.coverage(file_path, |language| self.is_failed_language(language))
    }

    /// The languages a save of `file_path` reloads the resolution model of
    /// ([`LanguageRouter::watch_languages`]): the manifests' static
    /// `watch_files` plus the languages whose stored `watchPaths` hold the
    /// path ([`schema::watch_path_languages`], keyed by [`path_case::key`]),
    /// less the failed languages. A failed lookup is reported and leaves the
    /// static answer.
    pub fn watch_languages(&self, conn: &IndexStore, file_path: &str) -> Vec<String> {
        let key = path_case::key(&self.project_root, file_path);
        let stored = match conn.with(|conn| schema::watch_path_languages(conn, &key)) {
            Ok(stored) => stored,
            Err(err) => {
                crate::log_role!("could not look up {file_path} among the plugins' watch paths: {err:#}");
                Vec::new()
            }
        };
        self.router.watch_languages(file_path, stored, |language| self.is_failed_language(language))
    }

    /// The supervisor for `language`, spawning its plugin if this is the
    /// first time anything has needed it.
    ///
    /// # Why the map is not locked across the spawn
    ///
    /// Spawning is not free - it is a process launch plus a handshake round
    /// trip, and for a plugin that starts a type checker it is the most
    /// expensive thing the daemon ever does. Held under the map lock, it
    /// would stall every reader of the map, including
    /// [`has_pending`](Self::has_pending), which every MCP tool call asks
    /// about languages it has nothing to do with. Released before the spawn
    /// with no marker left (look, unlock, spawn, relock, insert), two callers
    /// racing on the same new language would start two processes, one of
    /// which is then either killed or left running with nothing reading its
    /// pipes.
    ///
    /// So the reservation, not the spawn, is what this holds the lock for:
    /// insert a [`SupervisorSlot::Spawning`] marker, release the map, spawn
    /// with nothing locked, then swap the marker for the finished supervisor
    /// under a second, equally short critical section
    /// ([`SpawnReservation::settle`]). A concurrent caller for the *same*
    /// language finds the marker and waits on that instead of on the map, so
    /// it still cannot start a second process - the double-spawn guarantee is
    /// unchanged - while a caller for any other language, and every reader,
    /// is held up for a hash lookup rather than a handshake.
    ///
    /// Nothing can deadlock behind it: `PluginSupervisor::start` takes no lock
    /// this daemon shares (the supervisor it builds is not reachable by anyone
    /// else until it is published), no supervisor ever calls back into the
    /// registry, and the wait above is entered only after the map lock has
    /// been dropped.
    ///
    /// A spawn that *fails* memoizes nothing: the error goes to the caller
    /// and the next file of that language tries again, which is the right
    /// behaviour for a plugin whose runtime is missing or briefly
    /// unavailable. Callers that were already waiting on that same spawn are
    /// given its failure rather than each repeating it, which is the one
    /// behavioural difference from the serialized version - and the honest
    /// one: they asked while it was in flight, so it is their answer too.
    pub fn get_or_spawn(&self, language: &str) -> Result<Arc<PluginSupervisor>> {
        index_store::assert_not_held();
        let mut supervisors = self.supervisors.lock().unwrap();
        // Cloned out of the map so the decision below can act with the guard
        // dropped - both arms leave the map lock before doing anything that
        // takes longer than a hash lookup.
        match supervisors.get(language).cloned() {
            Some(SupervisorSlot::Running(running)) => return Ok(running),
            Some(SupervisorSlot::Spawning(marker)) => {
                drop(supervisors);
                return marker.wait().with_context(|| {
                    format!("the in-progress spawn of the {language} plugin this call waited on failed")
                });
            }
            None => {}
        }

        // Ahead of the reservation, so a language nothing was discovered for
        // never leaves a marker behind for a spawn that is not going to happen.
        let manifest = self.router.manifest(language).with_context(|| {
            format!(
                "no plugin was discovered for language \"{language}\" (discovered: {})",
                self.router.discovered_languages()
            )
        })?;

        let marker = SpawnInProgress::new();
        supervisors.insert(language.to_string(), SupervisorSlot::Spawning(Arc::clone(&marker)));
        drop(supervisors);

        let mut reservation =
            SpawnReservation { registry: self, language: language.to_string(), marker, settled: false };
        let spawned = PluginSupervisor::start(
            &self.project_root,
            manifest.clone(),
            self.pid_file_for(language),
            self.idle_timeout,
            self.memory_limit_mb,
            Arc::clone(&self.embedding),
        );
        reservation.settle(spawned)
    }

    /// The watcher thread's actual entry point: decides, for one
    /// settled path, whether it is a **workspace** file for some language
    /// ([`LanguageRouter::workspace_language_matches`]) or
    /// an ordinary source file routed by extension
    /// ([`file_changed`](Self::file_changed)) - never both, and in that
    /// order, matching the architecture doc's "routes a settled path whose
    /// file name matches a manifest's watch_files... to that language"
    /// wording: a workspace match is a *different kind* of event for that
    /// path (a per-language reindex, not a reparse of the path itself - a
    /// `go.mod` is never itself an indexable source file), so it supersedes
    /// extension routing for the same settled path rather than running
    /// alongside it.
    ///
    /// The match is [`watch_languages`](Self::watch_languages): the static
    /// `watch_files` plus the plugins' stored watch paths. Every matching
    /// language is reindexed (see [`LanguageRouter::workspace_language_matches`]
    /// on why that can be more than one), each independently - one
    /// language's reindex failing must not skip another's, the same
    /// "failures are reported and dropped, never propagated" contract every
    /// other watcher-thread entry point in this module already has.
    pub fn route_settled_path(&self, conn: &IndexStore, file_path: String) {
        let workspace_languages = self.watch_languages(conn, &file_path);
        if workspace_languages.is_empty() {
            self.file_changed(conn, file_path);
            return;
        }
        for language in workspace_languages {
            if self.is_failed_language(&language) {
                continue;
            }
            self.workspace_file_changed(conn, &language, &file_path);
        }
    }

    /// Announces one batch's created paths, per language, before any of them
    /// is routed ([`route_settled_path`](Self::route_settled_path) still routes
    /// every one of them afterwards). A path counts for the language that would
    /// receive its `fileChanged`, under the same filters
    /// [`file_changed`](Self::file_changed) applies: not a watch file
    /// ([`watch_languages`](Self::watch_languages)), claimed,
    /// not under that language's `exclude_dirs`, not a failed language.
    ///
    /// Only a language with at least two such paths is told: one created file
    /// cannot be both the importer and the target the notification exists for.
    /// Only a running supervisor is asked, so nothing is spawned or woken; a
    /// plugin that starts later reads the disk after the batch. Whether the
    /// plugin understands the message is its manifest's `files_created`,
    /// checked where the message is sent. A failed send is reported and
    /// dropped: the per-file routing that follows meets the same process.
    pub fn announce_created(&self, conn: &IndexStore, created: &[String]) {
        let mut by_language: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for file_path in created {
            if !self.watch_languages(conn, file_path).is_empty() {
                continue;
            }
            let Some(language) = self.router.indexing_language(file_path) else {
                continue;
            };
            if self.is_failed_language(language) {
                continue;
            }
            by_language.entry(language.to_string()).or_default().push(file_path.clone());
        }
        for (language, file_paths) in by_language {
            if file_paths.len() < 2 {
                continue;
            }
            let running = self.supervisors.lock().unwrap().get(&language).and_then(SupervisorSlot::running);
            let Some(supervisor) = running else { continue };
            if let Err(err) = supervisor.files_created(&file_paths) {
                crate::log_role!(
                    "could not tell the {language} plugin about {} created files: {err:#}",
                    file_paths.len()
                );
            }
        }
    }

    /// The watcher thread's ordinary (extension-routed) entry point: hands
    /// `file_path` to the supervisor for the language that claims it,
    /// spawning that plugin if this is the first file of its kind.
    ///
    /// Nothing here propagates. A file no plugin claims is skipped (see
    /// [`unroutable_notice`](Self::unroutable_notice)), and a plugin that
    /// cannot be started is reported - the same "failures are reported and
    /// dropped" contract `PluginSupervisor::file_changed` already has, for
    /// the same reason: one file the daemon cannot index must not take the
    /// watcher thread, or the other languages, down with it.
    ///
    /// A second silent skip, beside the unclaimed-extension one: a file
    /// under the claiming language's own `[plugin.workspace] exclude_dirs`
    /// (`project_walk::under_excluded_dir`) is not routed at all, matching
    /// the architecture doc's "watcher should never route to it either" for
    /// that field, and mirroring
    /// [`LanguageRouter::workspace_language_matches`]'s
    /// identical check on the workspace-routing side - so `dist/bundle.js`
    /// under the bundled TS plugin's own `exclude_dirs = ["node_modules",
    /// "dist"]` stops reaching a live plugin process here exactly as it
    /// already stops being walked by that plugin's own bulk index. Silent,
    /// not logged via [`unroutable_notice`](Self::unroutable_notice): that
    /// helper's whole point is naming an extension *nothing* claims, and an
    /// excluded file's extension is claimed just fine - it is the directory
    /// that says not to route this one instance of it, which is exactly as
    /// ordinary and expected as `.gitignore` already is at the filesystem-
    /// watch layer.
    pub fn file_changed(&self, conn: &IndexStore, file_path: String) {
        if self.router.language_for(&file_path).is_none() {
            if let Some(notice) = self.unroutable_notice(&file_path) {
                crate::log_line!("{notice}");
            }
            return;
        }
        // Claimed, but under that language's own `exclude_dirs` - the same
        // `DiscoveredPlugins::indexing_language` filter `g-mesh status`'s
        // coverage walk applies, so the two agree on which files exist.
        let Some(language) = self.router.indexing_language(&file_path).map(str::to_string) else {
            return;
        };
        if self.is_failed_language(&language) {
            return;
        }
        self.forget_deferred(&language, &file_path);

        match self.get_or_spawn(&language) {
            Ok(supervisor) => {
                supervisor.file_changed(conn, file_path);
                self.run_owed_reindex(conn, &supervisor);
                self.run_owed_semantic_pass(conn, &supervisor);
            }
            Err(err) => crate::log_role!(
                "could not start the {language} plugin for {file_path}: {err:#} - \
                 the change was not indexed"
            ),
        }
    }

    /// Runs the whole-language reindex a file change of `supervisor`'s
    /// language asked for (its `affected` answer was `unknown`, above
    /// `config_reindex::FALLBACK_SHARE_PERCENT`, or a re-extract failed), if
    /// one did. Always the whole reindex, never a `resolutionChanged`: the
    /// trigger is a source file, not a watch file.
    fn run_owed_reindex(&self, conn: &IndexStore, supervisor: &Arc<PluginSupervisor>) {
        let Some((trigger, reason)) = supervisor.take_owed_reindex() else { return };
        let language = supervisor.language();
        crate::log_role!("reindexing all of {language} after {trigger} changed: {reason}");
        if let Err(err) = crate::daemon::workspace_reindex::run(self, supervisor, conn, &trigger) {
            crate::log_role!(
                "failed to reindex the {language} workspace after {trigger} changed: \
                 {err:#} - {language}'s previous graph keeps serving, and the reindex runs again on \
                 the next daemon start"
            );
        }
    }

    /// Asks `supervisor`'s language its whole-project pass again when a file
    /// change made it due (`PluginSupervisor::take_owed_semantic_pass`): its
    /// engine answers now, after an earlier whole-project pass came back
    /// incomplete. On the watcher's thread like a file change, so no
    /// incremental pass of this language runs beside it. A query's freshness
    /// check or replay never runs it, leaving it to the next file change.
    fn run_owed_semantic_pass(&self, conn: &IndexStore, supervisor: &Arc<PluginSupervisor>) {
        if !supervisor.take_owed_semantic_pass() {
            return;
        }
        let language = supervisor.language();
        crate::log_role!(
            "{language} answered a per-file semantic pass after its whole-project pass was incomplete - \
             asking the whole project again"
        );
        crate::daemon::semantic::run_language(self, conn, language).log("the running index");
    }

    /// Routes one workspace-file match ([`LanguageRouter::workspace_language_matches`])
    /// to `language`'s per-language reindex (`daemon::workspace_reindex`),
    /// spawning that language's supervisor if this is the first file of its
    /// kind - the workspace-routing counterpart to
    /// [`file_changed`](Self::file_changed)'s ordinary `get_or_spawn` call,
    /// with the same "failures are reported and dropped" contract.
    pub(crate) fn workspace_file_changed(&self, conn: &IndexStore, language: &str, changed_file: &str) {
        self.reindex_workspace(conn, language, changed_file, true);
    }

    /// [`workspace_file_changed`](Self::workspace_file_changed), with
    /// `selective` saying whether a `resolution_delta` plugin may be asked
    /// what the edit changed (`daemon::config_reindex`). A `.gitignore` change
    /// passes `false`: it changes which files are indexed, which no
    /// resolution delta describes, so it always reindexes the whole language.
    pub(super) fn reindex_workspace(
        &self,
        conn: &IndexStore,
        language: &str,
        changed_file: &str,
        selective: bool,
    ) {
        match self.get_or_spawn(language) {
            Ok(supervisor) => {
                // A plugin that can say what the edit changed for resolution
                // is asked first; every other one gets the whole-language
                // reindex.
                let reindexed = if selective && supervisor.manifest().capabilities.resolution_delta {
                    crate::daemon::config_reindex::run(self, &supervisor, conn, changed_file)
                } else {
                    crate::daemon::workspace_reindex::run(self, &supervisor, conn, changed_file)
                };
                if let Err(err) = reindexed {
                    crate::log_role!(
                        "failed to reindex the {language} workspace after \
                         {changed_file} changed: {err:#} - {language}'s previous graph keeps \
                         serving, and the reindex runs again on the next daemon start"
                    );
                }
            }
            Err(err) => crate::log_role!(
                "could not start the {language} plugin to reindex its workspace \
                 after {changed_file} changed: {err:#}"
            ),
        }
    }

    /// The message to log for a file no plugin claims, or `None` if this
    /// extension has already been reported.
    ///
    /// Returning the line instead of printing it is what makes "logged once,
    /// not once per file" testable: the `Option` *is* the decision to print,
    /// so a test can assert the decision directly rather than trying to count
    /// lines on a process-wide stderr several tests share.
    ///
    /// Keyed by extension rather than by file, because that is the grain the
    /// message is about - a repo with three hundred `.md` files has one thing
    /// to say about them, and the next unclaimed extension is genuinely new
    /// information. Per registry rather than per process for the same reason
    /// the map above is: one registry is one daemon run, and a `static` would
    /// leak one test's state into the next.
    fn unroutable_notice(&self, file_path: &str) -> Option<String> {
        let extension = extension_of(file_path);
        if !self.unroutable.lock().unwrap().insert(extension.clone().unwrap_or_default()) {
            return None;
        }
        Some(match extension {
            Some(extension) => format!(
                "{prefix}no installed plugin claims \"{extension}\" files (first seen: \
                 {file_path}) - changes to them are not indexed; further \"{extension}\" files \
                 will not be reported again",
                prefix = crate::log::role_prefix()
            ),
            None => format!(
                "{prefix}no installed plugin claims files without an extension (first \
                 seen: {file_path}) - changes to them are not indexed; further extensionless \
                 files will not be reported again",
                prefix = crate::log::role_prefix()
            ),
        })
    }

    /// Where `language`'s plugin pid is recorded - one file per language, so
    /// two supervisors can never overwrite (or, on sleep, delete) each
    /// other's record. Joined against `self.state_dir` - the same directory
    /// `daemon::run` already resolved everything else in - not recomputed
    /// from `self.project_root`; see this type's doc comment on `state_dir`
    /// for why those must not be conflated.
    fn pid_file_for(&self, language: &str) -> PathBuf {
        StateDir::at(&self.state_dir).plugin_pid_file(language)
    }

    /// A snapshot of every supervisor spawned so far - the languages this
    /// daemon has actually needed, not every language discovery found. A
    /// language nothing has touched yet has no process to sleep and no queue
    /// to replay, so [`daemon::lifecycle::supervise`](crate::daemon::lifecycle::supervise)
    /// and the MCP layer's wake/replay path both act on this set rather than
    /// on every discovered manifest.
    ///
    /// Never waits on anything: a language whose spawn is still in flight is
    /// skipped (see [`SupervisorSlot::running`]), and the map lock is held for
    /// the walk over what is already there and nothing else. That is what
    /// makes this - and therefore [`has_pending`](Self::has_pending), which
    /// every MCP tool call asks - safe to call while some other language, or
    /// this same one, is in the middle of a spawn.
    pub fn active_supervisors(&self) -> Vec<Arc<PluginSupervisor>> {
        self.supervisors.lock().unwrap().values().filter_map(SupervisorSlot::running).collect()
    }

    /// Puts every active, idle-enough supervisor to sleep - one call to
    /// [`PluginSupervisor::sleep_if_idle`] per spawned language, run
    /// independently: one language falling asleep (or not) never affects
    /// another's own timer. A language that was never spawned is not in
    /// [`active_supervisors`](Self::active_supervisors) at all, so this never
    /// spawns anything new.
    pub fn sleep_if_idle_all(&self) {
        for supervisor in self.active_supervisors() {
            supervisor.sleep_if_idle();
        }
    }

    /// Samples every active supervisor's plugin process tree against
    /// `[plugin] memoryLimitMb` - one call to
    /// [`PluginSupervisor::check_memory_limit`] per spawned language, on the
    /// same tick [`sleep_if_idle_all`](Self::sleep_if_idle_all) already runs
    /// on (`daemon::lifecycle::supervise` calls both, back to back). Run
    /// independently, exactly like `sleep_if_idle_all`: one language's
    /// process tree being over the limit (or not) never affects another's own
    /// check, and a language that was never spawned is not in
    /// [`active_supervisors`](Self::active_supervisors) at all, so this never
    /// spawns anything new either.
    ///
    /// With `memoryLimitMb` unset for the project, every supervisor's own
    /// `check_memory_limit` returns before sampling anything (see that
    /// method's own doc comment) - so this call costs one `Vec` walk over
    /// already-spawned supervisors and nothing more, which is what keeps "no
    /// key set means no sampling side effects" true even once this is wired
    /// into the daemon's real tick.
    pub fn check_memory_limits_all(&self) {
        for supervisor in self.active_supervisors() {
            supervisor.check_memory_limit();
        }
    }

    /// Whether `language`'s semantic passes are suspended right now - `false`
    /// for a language that was never spawned (nothing has ever sampled its
    /// memory, so it cannot have been suspended) as much as for one that was
    /// spawned and never went over the limit; both read the same way to this
    /// call's callers (`daemon::semantic`, `daemon::workspace_reindex`
    /// indirectly through `PluginSupervisor::semantic_pass`'s own gate - this
    /// method exists for callers that need the answer *without* going through
    /// that method, none of which this task adds, but kept `pub` alongside it
    /// for symmetry with `has_pending`/`active_supervisors` above).
    pub fn is_semantic_suspended(&self, language: &str) -> bool {
        self.supervisors
            .lock()
            .unwrap()
            .get(language)
            .and_then(SupervisorSlot::running)
            .is_some_and(|supervisor| supervisor.is_semantic_suspended())
    }

    /// Stops every active supervisor's plugin regardless of idleness - what
    /// the daemon does on its own way out, applied to every language that
    /// has ever been spawned rather than to one hardcoded supervisor.
    ///
    /// The one caller that waits for a spawn in flight rather than skipping
    /// it, and the reason [`active_supervisors`](Self::active_supervisors) is
    /// not enough here: this runs as the core exits, so a plugin that finishes
    /// spawning a moment after being skipped would be a process nothing ever
    /// deliberately ended, and a `plugin-<language>.pid` file written just
    /// after `daemon::lifecycle::release_state_files` cleared it. Waiting
    /// costs the shutdown path one handshake it was going to have to reap
    /// anyway, and costs no other caller anything - nobody is waiting on a
    /// daemon that is already on its way out.
    ///
    /// One pass, not a loop until the map is quiet: this waits for the spawns
    /// that were in flight when it was called, which is the guarantee it
    /// needs, rather than promising to outlast a thread that keeps starting
    /// new ones.
    pub fn sleep_all_now(&self, reason: &str) {
        let in_flight: Vec<Arc<SpawnInProgress>> = {
            let supervisors = self.supervisors.lock().unwrap();
            supervisors
                .values()
                .filter_map(|slot| match slot {
                    SupervisorSlot::Spawning(marker) => Some(Arc::clone(marker)),
                    SupervisorSlot::Running(_) => None,
                })
                .collect()
        };
        for marker in in_flight {
            // Its failure, if it failed, is already the spawning caller's to
            // report; all this needs is for it to be over.
            let _ = marker.wait();
        }

        for supervisor in self.active_supervisors() {
            supervisor.sleep_now(reason);
        }
    }

    /// Whether any active supervisor has something queued for its next wake -
    /// the registry's analog of [`PluginSupervisor::has_pending`], cheap
    /// enough to ask on every MCP tool call the same way that one already is.
    ///
    /// "Cheap" is a property of the whole path, not just of the atomic each
    /// supervisor answers from: this is the call every MCP handler makes
    /// before it answers anything (`mcp::GMeshMcpServer::replay_queued_changes`),
    /// so the map lookup underneath it must never be able to queue behind a
    /// spawn - see [`active_supervisors`](Self::active_supervisors).
    pub fn has_pending(&self) -> bool {
        self.active_supervisors().iter().any(|supervisor| supervisor.has_pending())
    }

    /// "typescript (2 files), rust (1 file)" - one entry per active
    /// supervisor that actually has something queued, in
    /// [`active_supervisors`](Self::active_supervisors)' order. The replay
    /// progress ticker names this so a caller staring at a silent
    /// call for tens of seconds sees which language woke up and how much it
    /// owes, not just that something is happening.
    ///
    /// Read once, before [`replay_pending`](Self::replay_pending) starts
    /// draining the queue it describes - a ticker that re-asked this on
    /// every tick would watch the count fall to zero mid-replay and call
    /// that news, when it is only the replay's own progress.
    pub fn pending_summary(&self) -> String {
        let entries: Vec<String> = self
            .active_supervisors()
            .iter()
            .filter(|supervisor| supervisor.has_pending())
            .map(|supervisor| {
                let count = supervisor.pending_len();
                let noun = if count == 1 { "file" } else { "files" };
                format!("{} ({count} {noun})", supervisor.language())
            })
            .collect();
        if entries.is_empty() {
            return "none".to_string();
        }
        entries.join(", ")
    }

    /// Replays every active supervisor's queued changes, one language at a
    /// time. Best-effort per language, matching [`file_changed`](Self::file_changed)'s
    /// contract: one language's replay failing (or waking a plugin that
    /// fails to start) is reported and must not stop another language's
    /// replay from running. Returns how many files were replayed in total,
    /// across every language, for a caller that only cares whether anything
    /// happened.
    pub fn replay_pending(&self, conn: &IndexStore) -> usize {
        let mut replayed = 0;
        for supervisor in self.active_supervisors() {
            let replay = supervisor.replay_pending(conn);
            self.run_owed_reindex(conn, &supervisor);
            match replay {
                Ok(count) => replayed += count,
                Err(err) => crate::log_role!(
                    "could not replay the changes queued while the {} plugin \
                     slept: {err:#}",
                    supervisor.language()
                ),
            }
        }
        replayed
    }

    /// Query-time staleness check (see `PluginSupervisor::ensure_fresh`) for
    /// `file_path`, routed to whichever language's plugin claims its
    /// extension.
    ///
    /// The cheap mtime/hash comparison runs first, here, against
    /// `self.project_root` directly - before any supervisor is involved, not
    /// after - so the overwhelmingly common case (nothing changed) never
    /// spawns a plugin it does not need: a language nobody has touched yet
    /// stays unspawned for every fresh file anchoring a query, exactly the
    /// property [`PluginSupervisor::ensure_fresh`] documents for its own
    /// already-live process and that this method would otherwise silently
    /// give up the moment nothing has spawned that language yet - which,
    /// under lazy per-language spawn, is the common startup state, not an
    /// edge case. `get_or_spawn` - and therefore an actual plugin process -
    /// is only reached once the file is confirmed genuinely stale.
    ///
    /// `Ok(None)` - not an error - for a file no discovered plugin claims:
    /// there is no plugin to ask, and therefore nothing this check could ever
    /// have caught for it, the same "skip, do not fail" contract
    /// [`file_changed`](Self::file_changed) already has for an unroutable
    /// file.
    pub fn ensure_fresh(&self, conn: &IndexStore, file_path: &str) -> Result<Option<StalenessOutcome>> {
        self.ensure_fresh_with(conn, file_path, false)
    }

    /// [`ensure_fresh`](Self::ensure_fresh); `defer_semantic` leaves the
    /// reparse's per-file semantic pass to the caller
    /// (`PluginSupervisor::ensure_fresh_structural`).
    pub(super) fn ensure_fresh_with(
        &self,
        conn: &IndexStore,
        file_path: &str,
        defer_semantic: bool,
    ) -> Result<Option<StalenessOutcome>> {
        let Some(language) = self.router.language_for(file_path).map(str::to_string) else {
            return Ok(None);
        };
        // Not in the index at all, so there is nothing to keep fresh.
        if self.is_failed_language(&language) {
            return Ok(None);
        }

        if !conn.with(|conn| staleness::is_stale(conn, &self.project_root, file_path))? {
            return Ok(Some(StalenessOutcome::AlreadyFresh));
        }

        let supervisor = self.get_or_spawn(&language)?;
        let outcome = if defer_semantic {
            supervisor.ensure_fresh_structural(conn, file_path)
        } else {
            supervisor.ensure_fresh(conn, file_path)
        };
        // Rare (see `run_owed_reindex`), and the query waits for it: the
        // graph it reads is otherwise known to be stale.
        self.run_owed_reindex(conn, &supervisor);
        outcome.map(Some)
    }
}

#[cfg(test)]
mod tests;
