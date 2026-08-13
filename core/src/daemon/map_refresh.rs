//! Debounced, source-change-only regeneration of the `AGENTS.md` repo map -
//! the daemon half of `docs/architecture/pushed-context-repo-map.md`'s
//! "Data Flow > Map generation" sequence.
//!
//! Everything in this module exists to serve one constraint, C2: the block
//! this writes lands in the model's *cached prompt prefix*, so any byte that
//! changes re-writes that span at 1.25x instead of re-reading it at 0.1x - a
//! 12.5x penalty per changed token, plus full-price re-processing of
//! everything downstream. A map that regenerated per user turn would spend
//! more on cache churn than the tool-schema tax the whole feature exists to
//! reduce. So the map is regenerated **only when the index actually changed**,
//! **only after a quiet window**, and **never on a request path**.
//!
//! Three separate mechanisms enforce that, and it is worth being explicit
//! about which one does what, because they are easy to mistake for
//! duplicates of each other:
//!
//! 1. **The debounce window** ([`Debouncer`], reused from `watcher::debounce`
//!    rather than re-implemented) decides *when* to even ask. A burst of
//!    edits - a formatter run, a `git checkout` - keeps resetting one timer
//!    and produces exactly one trailing-edge trigger, not one per file.
//! 2. **The generation check** ([`MapRefresher::index_generation`]) decides
//!    whether asking was worth anything. It answers "has anything been
//!    committed to `index.db` since the map was last built" in microseconds,
//!    so a quiet window that followed a change to a file no plugin indexes
//!    (a `.md` edit, say) costs a pragma read rather than a PageRank pass.
//! 3. **`cli::agent_instructions::ensure_repo_map_block`'s own byte-equality
//!    check** is the last line of defence: even a regeneration that did run
//!    writes nothing if the rendered text is identical to what is already
//!    between the markers. This is what ultimately makes the prompt prefix
//!    stable; (1) and (2) are what keep it *cheap*.
//!
//! # Why the generation is `PRAGMA data_version`, not a counter
//!
//! Nothing upstream defines a write generation: `map::select`'s
//! `RepoMap::generation` is threaded through from its caller and
//! `storage::schema` tracks no such counter (`daemon::registry`'s
//! "generation" names the *plugin build* an index was produced by, which is
//! a different question entirely). So this module has to decide what one is.
//!
//! `PRAGMA data_version` is SQLite's own answer to exactly this question: its
//! value, read on a connection that never writes, changes whenever *another*
//! connection commits to the database, and does not change otherwise. The
//! daemon does every one of its writes - `apply_diff`, the import/symbol
//! linking passes, the embedding pipeline, the bulk walk - through the single
//! `Arc<Mutex<Connection>>` in `daemon::run`, and this module holds a private
//! read-only connection of its own, so "another connection committed" is
//! precisely "the index changed".
//!
//! The alternative considered was an in-memory counter bumped by the watcher
//! thread on every change it handled. It was rejected because it counts
//! *events*, not writes: a saved `.md` file, or a save that reparsed to a
//! byte-identical diff, would bump it and force a full rank/select/render
//! pass that could only ever produce the map that is already on disk. The
//! whole point of a staleness marker is to be able to say "nothing happened",
//! and an event counter cannot. Reaching into `storage::write::apply_diff` to
//! bump a real counter would work too, but it changes a hot, shared write
//! path for something the database already tracks for free.
//!
//! There is a sharper version of that argument, and it is the reason an event
//! counter is not merely wasteful but wrong: **writing the block is itself a
//! watched file change.** `AGENTS.md` sits in the project root, is not
//! gitignored, and the watcher reports it like any other file - so every
//! regeneration produces a change event that pings this module right back. A
//! counter of events would see that ping as new work, rebuild, write, and
//! ping itself again, forever. `data_version` ends it on the first hop: no
//! plugin claims `.md`, so nothing was committed, so the generation has not
//! moved, so there is nothing to do.
//!
//! # Why a private connection
//!
//! `rank::compute` takes `&Connection`, so ranking off the daemon's shared
//! handle would mean holding the mutex every MCP tool handler locks - for
//! milliseconds, on a project the size of the design doc's C4 measurements,
//! and longer on a bigger one. That is latency added to an in-flight tool
//! call, which the acceptance criteria forbid outright. A second connection
//! to the same WAL-mode database reads a consistent snapshot without taking
//! that mutex at all, and never blocks the writer either.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use rusqlite::Connection;

use crate::cli::agent_instructions;
use crate::config::{MapConfig, MapRefresh};
use crate::daemon::indexing_status::IndexingStatus;
use crate::map::{rank, render, select};
use crate::storage::connection::project_dir;
use crate::watcher::debounce::Debouncer;

/// How long the index has to stay quiet before the map is rebuilt.
///
/// Chosen to sit comfortably above "an editor saving a file and its formatter
/// saving it again" and below "a human noticing the map is stale". A longer
/// window costs freshness only; a shorter one costs redundant PageRank passes
/// during a burst, which is the direction that matters, since C2's whole
/// point is that this work is not free.
const DEFAULT_DEBOUNCE_WINDOW: Duration = Duration::from_millis(2_000);

/// Overrides [`DEFAULT_DEBOUNCE_WINDOW`], in milliseconds. Exists for the
/// integration tests, which assert on a *relation* ("one quiet window after a
/// burst yields exactly one regeneration") that a two-second literal would
/// make them pay for on every commit - the same seam
/// `bulk_index::WALK_DELAY_ENV` and `shim::BOOTSTRAP_TIMEOUT_ENV` already
/// provide for the same reason.
pub const DEBOUNCE_WINDOW_ENV: &str = "G_MESH_MAP_DEBOUNCE_MS";

/// The single key every source change is debounced under.
///
/// `watcher::debounce::Debouncer` keys its timers by path so that unrelated
/// files never coalesce - exactly right for its own job (one reparse per
/// changed file) and exactly wrong for this one. The map is one artifact
/// derived from the whole index, so "ten files changed" has to mean one
/// regeneration, not ten; recording every change under one synthetic key is
/// what turns per-path debouncing into per-project debouncing without
/// forking the mechanism.
const ANY_SOURCE_CHANGE: &str = "<any source change>";

/// Floor on how long the refresher's own loop will wait for the next ping
/// once it is armed. Only ever reached in the last instants of a window;
/// without it, a window that has just about elapsed would spin.
const MIN_TICK: Duration = Duration::from_millis(5);

/// How long to wait for a ping when nothing is pending. Nothing depends on
/// the number - the loop is unconditional and the channel wakes it the
/// instant a change arrives - it only keeps the thread from parking forever
/// on a sender that may have gone away.
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(3600);

/// What one debounce trigger did, for the daemon's log and for the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Regenerated {
    /// The map was rebuilt and the `AGENTS.md` block now differs from what
    /// it held.
    Wrote,
    /// The map was rebuilt and came out byte-identical to the block already
    /// on disk, so nothing was written (see this module's doc, mechanism 3),
    /// or there is no `AGENTS.md` to write into at all.
    AlreadyCurrent,
}

/// Owns everything the debounced regeneration needs: the private read
/// connection, the debounce timer, and the generation the map on disk was
/// last built from.
///
/// Constructed only for a project that has actually asked for an
/// auto-refreshed map - see [`MapRefresher::for_project`].
pub struct MapRefresher {
    /// The project root, i.e. the directory whose `AGENTS.md` holds the
    /// block. Never used to reach the index; that is `conn`'s job.
    project_root: PathBuf,
    /// Private, read-only-by-convention handle on `index.db`. See the module
    /// doc for why this is not the daemon's shared connection.
    conn: Connection,
    /// Token budget from `[map].tokens`.
    tokens: usize,
    /// The one fact that says "do not touch the map right now": the daemon's
    /// existing cold-start signal, the same one every MCP tool handler
    /// consults before it reads the index.
    indexing: IndexingStatus,
    debouncer: Debouncer,
    window: Duration,
    /// When the debounce timer was last reset, or `None` when nothing is
    /// pending. Kept alongside the `Debouncer` (which owns the *decision*)
    /// purely so the loop knows how long it may sleep before that decision
    /// could change - `Debouncer` deliberately exposes no such deadline.
    armed_since: Option<Instant>,
    /// The `PRAGMA data_version` the map currently on disk was built from,
    /// or `None` when this daemon has not built one yet.
    ///
    /// `None` is deliberately "assume stale": the block on disk may have
    /// been written by a previous daemon, by `g-mesh map --write`, or against
    /// an index that has since been reindexed, and none of that is knowable
    /// from here. Costing the first quiet window after startup one
    /// regeneration - which writes nothing unless the text really did change
    /// - is the cheap side of that uncertainty.
    generated_from: Option<i64>,
}

impl MapRefresher {
    /// The refresher for `project_root`, or `None` when this project does not
    /// want one.
    ///
    /// `None` on any of:
    ///
    /// - `[map].enabled = false` - the shipping default, per the design doc's
    ///   ship gate. Nothing is ever regenerated.
    /// - `[map].refresh = "manual"` - the user has asked for byte-stable
    ///   prompts across a whole session regardless of edits (C2's escape
    ///   hatch, mirroring Aider's `--map-refresh manual`). Only their own
    ///   `g-mesh map --write` may move the block.
    /// - The index could not be opened. Reported, not fatal: a daemon that
    ///   refused to start because an optional orientation aid could not be
    ///   built would be a strictly worse daemon.
    pub fn for_project(
        project_root: &Path,
        config: &MapConfig,
        indexing: IndexingStatus,
    ) -> Option<Self> {
        if !config.enabled {
            return None;
        }
        if config.refresh != MapRefresh::OnChange {
            return None;
        }

        let db_path = match project_dir(project_root) {
            Ok(dir) => dir.join("index.db"),
            Err(err) => {
                eprintln!(
                    "g-mesh daemon: could not locate the index for repo-map refresh ({err:#}) - \
                     the map will not be auto-regenerated"
                );
                return None;
            }
        };

        match Self::new(project_root, &db_path, config, indexing) {
            Ok(refresher) => {
                // Worth one line at startup: this is the only feature that
                // silently changes what every future session's prompt prefix
                // contains, and "is the map even on for this project" is
                // otherwise only answerable by reading config.toml by hand.
                eprintln!(
                    "g-mesh daemon: repo-map auto-refresh is on ({} tokens, {}ms debounce window)",
                    refresher.tokens,
                    refresher.window.as_millis()
                );
                Some(refresher)
            }
            Err(err) => {
                eprintln!(
                    "g-mesh daemon: could not open the index for repo-map refresh ({err:#}) - \
                     the map will not be auto-regenerated"
                );
                None
            }
        }
    }

    /// [`for_project`](Self::for_project) with the database named explicitly
    /// and the config gates already decided - the seam the unit tests build
    /// against, so they never have to reach into the real
    /// `~/.g-mesh/projects/` to exercise the debounce and staleness logic.
    fn new(
        project_root: &Path,
        db_path: &Path,
        config: &MapConfig,
        indexing: IndexingStatus,
    ) -> Result<Self> {
        // Deliberately *not* `storage::connection::open`: that one resolves
        // its own path from a project root and sets `journal_mode = WAL`,
        // which is a write to the database header this handle has no
        // business making. The mode is a persistent property of the file the
        // daemon's own connection already set; a reader inherits it.
        crate::storage::vectors::register_extension();
        let conn = Connection::open(db_path)
            .with_context(|| format!("failed to open {} for repo-map refresh", db_path.display()))?;

        let window = debounce_window();
        Ok(Self {
            project_root: project_root.to_path_buf(),
            conn,
            tokens: config.tokens,
            indexing,
            debouncer: Debouncer::new(window),
            window,
            armed_since: None,
            generated_from: None,
        })
    }

    /// Records that the index may have just changed, (re)starting the quiet
    /// window. Cheap by construction - one hash-map insert - because it runs
    /// on the caller's thread.
    pub fn record_change(&mut self) {
        self.debouncer.record(PathBuf::from(ANY_SOURCE_CHANGE));
        self.armed_since = Some(Instant::now());
    }

    /// How long the loop may wait for the next change before it has to come
    /// back and ask [`tick`](Self::tick) again.
    ///
    /// Exactly the time left on the window when one is running, so the
    /// trailing edge is not rounded up to some poll interval, and a long
    /// park when nothing is pending.
    pub fn wait_timeout(&self) -> Duration {
        match self.armed_since {
            None => IDLE_POLL_INTERVAL,
            Some(since) => self.window.saturating_sub(since.elapsed()).max(MIN_TICK),
        }
    }

    /// The trailing edge: regenerates if - and only if - the debounce window
    /// has actually elapsed, the index is not still being built, and
    /// something has been committed to it since the last regeneration.
    ///
    /// Returns `None` for every one of those "not now" answers, which the
    /// caller treats identically; the distinction only matters to the tests
    /// and to the log lines below.
    pub fn tick(&mut self) -> Option<Regenerated> {
        if self.debouncer.drain_ready().is_empty() {
            // Either nothing is pending, or the window is still running and
            // a later tick will pick it up. Note `armed_since` deliberately
            // stays as it is here - clearing it would park the loop for
            // `IDLE_POLL_INTERVAL` with a live timer still pending.
            return None;
        }
        self.armed_since = None;

        // Nothing is queued for later, on purpose. The design doc's Failure
        // Modes table says a half-built index leaves the stale block exactly
        // as it is, and the next real change is what picks it back up: a
        // regeneration deferred until the walk ends would fire against an
        // index nothing had touched since, i.e. would rewrite the prefix for
        // no new information - the exact expense C2 forbids.
        if self.indexing.is_indexing() {
            return None;
        }

        // Read *before* the ranking pass, never after. A write that lands
        // between this read and the pass makes the map fresher than the
        // generation recorded for it, so the next tick sees a different
        // `data_version` and rebuilds; the other order would record a
        // generation the map does not actually reflect and could skip that
        // rebuild. Erring toward one redundant pass beats erring toward a
        // permanently stale block.
        let generation = match self.index_generation() {
            Ok(generation) => generation,
            Err(err) => {
                eprintln!("g-mesh daemon: could not read the index's write generation ({err:#})");
                return None;
            }
        };
        if self.generated_from == Some(generation) {
            return None;
        }

        match self.regenerate(generation) {
            Ok(outcome) => {
                self.generated_from = Some(generation);
                match outcome {
                    Regenerated::Wrote => eprintln!(
                        "g-mesh daemon: repo map regenerated - AGENTS.md block updated"
                    ),
                    Regenerated::AlreadyCurrent => eprintln!(
                        "g-mesh daemon: repo map regenerated - AGENTS.md block already current"
                    ),
                }
                Some(outcome)
            }
            Err(err) => {
                // Not recorded as generated: a failed pass leaves the map
                // owed, so the next change tries again rather than treating
                // this generation as done.
                eprintln!(
                    "g-mesh daemon: failed to regenerate the repo map ({err:#}) - \
                     the AGENTS.md block keeps whatever it already held"
                );
                None
            }
        }
    }

    /// rank -> select -> render -> write, the whole of the design doc's
    /// generation sequence, on this thread and off every request path.
    fn regenerate(&self, generation: i64) -> Result<Regenerated> {
        let graph = rank::compute(&self.conn).context("failed to rank the index for the repo map")?;
        let map = select::select(&graph, self.tokens, generation as u64);
        let text = render::render_text(&map, self.total_files_indexed()?);
        let wrote = agent_instructions::ensure_repo_map_block(&self.project_root, &text)
            .context("failed to write the repo-map block into AGENTS.md")?;
        Ok(if wrote { Regenerated::Wrote } else { Regenerated::AlreadyCurrent })
    }

    /// The index's current write generation - see the module doc on why this
    /// is `PRAGMA data_version` and not a counter of our own.
    ///
    /// Reading it is a pragma against an already-open connection: no table
    /// scan, no lock the daemon's writer would notice.
    fn index_generation(&self) -> Result<i64> {
        self.conn
            .pragma_query_value(None, "data_version", |row| row.get(0))
            .context("failed to read PRAGMA data_version")
    }

    /// How many files the index covers, for the map's header - the design
    /// doc's Failure Modes table calls for it so that a multi-language
    /// project with one plugin makes its own coverage gap visible.
    fn total_files_indexed(&self) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM nodes WHERE kind = 'File'", [], |row| row.get(0))
            .context("failed to count the indexed files")?;
        Ok(count.max(0) as usize)
    }
}

/// [`DEFAULT_DEBOUNCE_WINDOW`], unless [`DEBOUNCE_WINDOW_ENV`] names another.
fn debounce_window() -> Duration {
    std::env::var(DEBOUNCE_WINDOW_ENV)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_DEBOUNCE_WINDOW)
}

/// The refresher's own thread: park on `changes`, arm the debounce timer for
/// each ping, and rebuild once the window goes quiet.
///
/// A thread of its own, rather than a branch inside `daemon::run`'s watcher
/// loop, for one reason: a ranking pass is milliseconds of work on the C4
/// index and more on a larger one, and the watcher loop is what turns a saved
/// file into a committed reparse. Sharing a thread would make every
/// regeneration a delay on the *next* edit's indexing - not a request-path
/// latency, but a freshness cost paid by whatever query came after it, for
/// an artifact that is explicitly allowed to be stale. Pinging a channel, by
/// contrast, costs the watcher a `send` it never waits on.
///
/// Returns when the sender is dropped, which only happens if the watcher
/// thread goes away - i.e. never, short of daemon shutdown.
pub fn run(mut refresher: MapRefresher, changes: Receiver<()>) {
    loop {
        match changes.recv_timeout(refresher.wait_timeout()) {
            Ok(()) => refresher.record_change(),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        // Runs after a ping as well as after a timeout: a ping that arrives
        // one window after the previous one is both the end of that window
        // and the start of a new one, and only `tick` can tell.
        refresher.tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema;
    use crate::storage::write::{apply_diff, Diff, EdgeRecord, NodeRecord};
    use std::sync::mpsc;

    /// Short enough that the suite does not notice, long enough that a
    /// three-write burst lands well inside one window on a loaded machine.
    const TEST_WINDOW: Duration = Duration::from_millis(150);

    /// A project root with an `AGENTS.md` (the block is only ever refreshed
    /// in place - `ensure_repo_map_block` never creates the file) and an
    /// `index.db` holding a graph big enough for `rank::compute` to produce
    /// something.
    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join("AGENTS.md"), "# Project\n\nhand-written\n").unwrap();

            // WAL is a persistent property of the file, so setting it once
            // here is enough for every connection this fixture opens later -
            // the same thing `storage::connection::open` does for the daemon.
            let writer = Connection::open(dir.path().join("index.db")).unwrap();
            writer.pragma_update(None, "journal_mode", "WAL").unwrap();
            schema::apply(&writer).unwrap();
            drop(writer);

            let fixture = Self { dir };
            fixture.write_graph("src/a.ts", "alpha");
            fixture
        }

        fn root(&self) -> &Path {
            self.dir.path()
        }

        fn db_path(&self) -> PathBuf {
            self.dir.path().join("index.db")
        }

        /// Commits a file, one exported function in it, and a reference to
        /// that function from a second file - the smallest shape
        /// `rank::compute` can redistribute any rank over.
        fn write_graph(&self, file_path: &str, symbol: &str) {
            let mut conn = Connection::open(self.db_path()).unwrap();
            // Written through the *daemon's* handle rather than a fresh one
            // would be more faithful, but `apply_diff` needs `&mut`; what
            // matters for `data_version` is only that it is not the
            // refresher's connection.
            let file_node = {
                let mut node =
                    NodeRecord::new(file_path, "File", file_path, file_path, file_path, "typescript");
                node.exported = true;
                node
            };
            let symbol_node = {
                let mut node = NodeRecord::new(
                    format!("{file_path}#{symbol}"),
                    "Function",
                    symbol,
                    format!("{file_path}::{symbol}"),
                    file_path,
                    "typescript",
                );
                node.exported = true;
                node.signature = Some(format!("{symbol}(): void"));
                node
            };
            let caller_file = format!("{file_path}.caller.ts");
            let caller_node = NodeRecord::new(
                &caller_file,
                "File",
                &caller_file,
                &caller_file,
                &caller_file,
                "typescript",
            );
            let caller_symbol = NodeRecord::new(
                format!("{caller_file}#uses"),
                "Function",
                "uses",
                format!("{caller_file}::uses"),
                &caller_file,
                "typescript",
            );
            let call = EdgeRecord::new(
                format!("{file_path}#call"),
                format!("{caller_file}#uses"),
                format!("{file_path}#{symbol}"),
                "CALLS",
                "ts-compiler",
                true,
            );
            apply_diff(
                &mut conn,
                &Diff {
                    upsert_nodes: vec![file_node, symbol_node, caller_node, caller_symbol],
                    upsert_edges: vec![call],
                    ..Default::default()
                },
            )
            .unwrap();
        }

        fn refresher(&self, config: MapConfig, indexing: IndexingStatus) -> MapRefresher {
            let mut refresher =
                MapRefresher::new(self.root(), &self.db_path(), &config, indexing).unwrap();
            refresher.debouncer = Debouncer::new(TEST_WINDOW);
            refresher.window = TEST_WINDOW;
            refresher
        }

        fn agents_md(&self) -> String {
            std::fs::read_to_string(self.dir.path().join("AGENTS.md")).unwrap()
        }
    }

    fn on_change() -> MapConfig {
        MapConfig { enabled: true, tokens: 1000, refresh: MapRefresh::OnChange }
    }

    /// The premise the whole staleness mechanism rests on: a connection that
    /// never writes sees `data_version` move when someone else commits, and
    /// hold still when nobody does. Asserted here rather than assumed,
    /// because every "no regeneration" guarantee below is downstream of it.
    #[test]
    fn data_version_moves_only_when_another_connection_commits() {
        let fixture = Fixture::new();
        let reader = Connection::open(fixture.db_path()).unwrap();
        let generation = |conn: &Connection| -> i64 {
            conn.pragma_query_value(None, "data_version", |row| row.get(0)).unwrap()
        };

        let before = generation(&reader);
        assert_eq!(before, generation(&reader), "reading twice with nothing in between cannot move it");

        fixture.write_graph("src/b.ts", "beta");
        let after = generation(&reader);
        assert_ne!(before, after, "a commit on another connection must be visible as a new generation");

        // And a read-only workload - which is every MCP tool handler - must
        // not look like a change.
        let _: i64 = reader.query_row("SELECT COUNT(*) FROM nodes", [], |row| row.get(0)).unwrap();
        assert_eq!(after, generation(&reader), "reads must not bump the generation");
    }

    #[test]
    fn a_disabled_map_is_never_refreshed() {
        let fixture = Fixture::new();
        let config = MapConfig { enabled: false, ..on_change() };
        assert!(
            MapRefresher::for_project(fixture.root(), &config, IndexingStatus::ready()).is_none(),
            "[map].enabled = false must not even build a refresher"
        );
    }

    #[test]
    fn manual_refresh_is_never_auto_regenerated() {
        let fixture = Fixture::new();
        let config = MapConfig { refresh: MapRefresh::Manual, ..on_change() };
        assert!(
            MapRefresher::for_project(fixture.root(), &config, IndexingStatus::ready()).is_none(),
            "[map].refresh = \"manual\" leaves the block to the user's own `g-mesh map --write`"
        );
    }

    /// Acceptance criterion: an edit followed by the quiet window elapsing
    /// regenerates exactly once.
    #[test]
    fn one_change_then_a_quiet_window_regenerates_once() {
        let fixture = Fixture::new();
        let mut refresher = fixture.refresher(on_change(), IndexingStatus::ready());

        fixture.write_graph("src/b.ts", "beta");
        refresher.record_change();
        assert_eq!(refresher.tick(), None, "the window has not elapsed yet");

        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), Some(Regenerated::Wrote));
        assert!(fixture.agents_md().contains("## Repo map (g-mesh"));
        assert!(
            fixture.agents_md().contains("hand-written"),
            "the block is marker-scoped; hand-written content survives"
        );

        // The trailing edge fires once per burst, not once per drain.
        assert_eq!(refresher.tick(), None, "an already-drained window must not fire again");
    }

    /// Acceptance criterion: a burst inside one window is one regeneration,
    /// not one per edit.
    #[test]
    fn a_burst_of_changes_inside_one_window_regenerates_once() {
        let fixture = Fixture::new();
        let mut refresher = fixture.refresher(on_change(), IndexingStatus::ready());

        for (i, symbol) in ["beta", "gamma", "delta"].iter().enumerate() {
            fixture.write_graph(&format!("src/burst{i}.ts"), symbol);
            refresher.record_change();
            // Well inside the window, so each one resets the timer rather
            // than firing its own trigger.
            std::thread::sleep(TEST_WINDOW / 5);
            assert_eq!(refresher.tick(), None, "a burst must not fire mid-window");
        }

        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), Some(Regenerated::Wrote), "the whole burst yields one rebuild");
        assert_eq!(refresher.tick(), None, "and only one");
    }

    /// Acceptance criterion: the same edit-then-quiet sequence with nothing
    /// actually committed behind it is a no-op - no rebuild, and the
    /// staleness marker does not move.
    #[test]
    fn a_quiet_window_with_no_real_index_change_is_a_no_op() {
        let fixture = Fixture::new();
        let mut refresher = fixture.refresher(on_change(), IndexingStatus::ready());

        fixture.write_graph("src/b.ts", "beta");
        refresher.record_change();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), Some(Regenerated::Wrote));
        let generation_after_first = refresher.generated_from;
        let map_after_first = fixture.agents_md();

        // The same sequence, but nothing was committed to the index in
        // between - a saved file no plugin claims (`.md`, `.txt`) looks
        // exactly like this from here.
        refresher.record_change();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), None, "no commit since the last map means nothing to rebuild");
        assert_eq!(
            refresher.generated_from, generation_after_first,
            "the staleness marker must not move when the index did not"
        );
        assert_eq!(fixture.agents_md(), map_after_first, "and AGENTS.md must not be rewritten");
    }

    /// Acceptance criterion: nothing is regenerated while the cold-start walk
    /// is still running - and nothing is queued up for when it ends either.
    #[test]
    fn nothing_is_regenerated_or_queued_while_the_index_is_still_building() {
        let fixture = Fixture::new();
        let indexing = IndexingStatus::indexing();
        let mut refresher = fixture.refresher(on_change(), indexing.clone());
        let untouched = fixture.agents_md();

        fixture.write_graph("src/b.ts", "beta");
        refresher.record_change();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), None, "a half-built index must leave the block alone");
        assert_eq!(fixture.agents_md(), untouched);

        // The walk finishes. Nothing was queued, so the map stays as it is
        // until something actually changes again...
        indexing.mark_ready();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), None, "the skipped window must not have been queued up");
        assert_eq!(fixture.agents_md(), untouched);

        // ...and the next real change picks it up, exactly as the design
        // doc's Failure Modes table describes.
        fixture.write_graph("src/c.ts", "gamma");
        refresher.record_change();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), Some(Regenerated::Wrote));
        assert!(fixture.agents_md().contains("## Repo map (g-mesh"));
    }

    /// A regeneration that produces the very text already between the
    /// markers writes nothing - the last line of defence behind C2's
    /// prefix stability, independent of the generation check above it.
    #[test]
    fn an_unchanged_render_leaves_the_block_byte_identical() {
        let fixture = Fixture::new();
        let mut refresher = fixture.refresher(on_change(), IndexingStatus::ready());

        fixture.write_graph("src/b.ts", "beta");
        refresher.record_change();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(refresher.tick(), Some(Regenerated::Wrote));
        let first = fixture.agents_md();

        // A commit that changes the database without changing anything the
        // map renders: re-upserting the identical rows moves `data_version`,
        // so the generation check passes it through to a real rebuild.
        fixture.write_graph("src/b.ts", "beta");
        refresher.record_change();
        std::thread::sleep(TEST_WINDOW * 2);
        assert_eq!(
            refresher.tick(),
            Some(Regenerated::AlreadyCurrent),
            "the pass ran, and found it had nothing new to say"
        );
        assert_eq!(fixture.agents_md(), first, "so the prompt prefix does not move");
    }

    /// The loop `daemon::run` spawns, exercised end to end on a channel:
    /// three pings inside one window, one rebuild.
    #[test]
    fn the_refresh_loop_coalesces_a_burst_into_one_rebuild() {
        let fixture = Fixture::new();
        let refresher = fixture.refresher(on_change(), IndexingStatus::ready());
        let (tx, rx) = mpsc::channel();

        let handle = std::thread::spawn(move || run(refresher, rx));

        fixture.write_graph("src/b.ts", "beta");
        for _ in 0..3 {
            tx.send(()).unwrap();
            std::thread::sleep(TEST_WINDOW / 5);
        }
        std::thread::sleep(TEST_WINDOW * 3);

        assert!(
            fixture.agents_md().contains("## Repo map (g-mesh"),
            "the loop must have rebuilt once the pings stopped"
        );

        drop(tx);
        handle.join().unwrap();
    }
}
