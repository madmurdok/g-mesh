/// The property the whole of GM-242 turns on: a reader that waits for the
/// file to exist can never then read nothing out of it. Written as a loop
/// because a single pass would pass just as well against the old
/// truncate-then-write, which is only observable in the gap.
#[test]
fn a_pid_file_is_never_observable_empty_between_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("daemon.pid");

    for pid in 1..=50u32 {
        write_pid_file(&path, pid);
        assert_eq!(read_pid_file(&path), Some(pid), "rewriting a pid file must never leave it unreadable");
    }
}

/// The rename has to actually happen. A helper that wrote the temporary
/// and failed to move it would satisfy the test above on the first
/// iteration and leave litter behind for ever after.
#[test]
fn writing_a_pid_file_leaves_no_temporary_behind() {
    let dir = tempfile::tempdir().unwrap();
    write_pid_file(&dir.path().join("daemon.pid"), 4321);

    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "daemon.pid")
        .collect();
    assert!(leftovers.is_empty(), "the temporary must be renamed, not left: {leftovers:?}");
}
use super::*;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;

use super::plugin_host::GITIGNORE_REINDEX_GUARD;
use super::watch_loop::{
    watch_and_route_once, Rescans, WatcherClock, DEBOUNCE_WINDOW, WATCHER_QUIET_HINT_AFTER,
};
use crate::indexing_status;
use crate::paths::state_dir::{project_dir, DAEMON_LOCK_FILE, DAEMON_SERVING_FILE};
use crate::storage::index_store::IndexStore;
use crate::storage::schema;
use crate::test_plugin;
use crate::watcher::debounce::Debouncer;
use crate::watcher::ignore_layers::GITIGNORE_FILE_NAME;
use crate::watcher::rescan::RescanScheduler;
use crate::watcher::ProjectWatcher;

/// Forces the exact shape of task 165's race deterministically, instead
/// of relying on a real `kill -9`'s unpredictable teardown delay the way
/// the integration tests that first surfaced it incidentally do.
///
/// `flock` is scoped to the *open file description*, not the process
/// that holds it, so two independent `open()` calls from the very same
/// process contend exactly as two different processes would - which is
/// what lets a second thread stand in for a just-killed predecessor: it
/// takes the lock, holds it for a short, fixed window, then releases it,
/// the same shape as the kernel finishing a killed daemon's fd teardown
/// slightly after the replacement's first attempt. Before the retry loop
/// this exercises, that first attempt alone would see `WouldBlock` and
/// `acquire_singleton_lock` would give up immediately - exactly bug 165.
#[test]
fn a_lock_released_shortly_after_the_first_attempt_is_still_acquired() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DAEMON_LOCK_FILE);

    let holder = File::options().create(true).write(true).truncate(false).open(&path).unwrap();
    holder.lock().expect("failed to take the stand-in lock");

    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let hold_for = SINGLETON_LOCK_RETRY_INTERVAL * 2;
    let releaser = thread::spawn(move || {
        ready_tx.send(()).unwrap();
        thread::sleep(hold_for);
        drop(holder);
    });

    // Waits for the holder thread to have the lock before racing it, so
    // this cannot flake the other way - `acquire_singleton_lock` winning
    // a lock nobody was contending yet.
    ready_rx.recv().unwrap();
    let acquired = acquire_singleton_lock(&StateDir::at(dir.path()))
        .expect("acquire_singleton_lock must not error on contention");
    releaser.join().unwrap();

    assert!(
        acquired.is_some(),
        "a lock released well within the retry budget must still be acquired, not treated as a live incumbent"
    );
}

/// The other half of the acceptance bar, without which the fix above
/// could regress into "the singleton lock no longer excludes anyone":
/// a lock held for the whole retry budget - a genuinely running
/// incumbent, not a predecessor mid-teardown - must still lose.
#[test]
fn a_lock_held_past_the_retry_budget_is_not_acquired() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DAEMON_LOCK_FILE);

    let holder = File::options().create(true).write(true).truncate(false).open(&path).unwrap();
    holder.lock().expect("failed to take the stand-in lock");

    let acquired = acquire_singleton_lock(&StateDir::at(dir.path()))
        .expect("acquire_singleton_lock must not error on contention");

    assert!(
        acquired.is_none(),
        "a lock held by a live incumbent for the whole retry budget must not be acquired"
    );
    drop(holder);
}

/// Takes the daemon lock the way a real daemon does, and hands back both
/// the file (dropping it releases the lock) and the directory it lives in.
/// `flock` is scoped to the open file description rather than to the
/// process, so a lock taken here contends with `acquire_singleton_lock`
/// exactly as another process's would - the same property task 165's
/// tests above already rely on.
fn held_lock(dir: &Path) -> File {
    acquire_singleton_lock(&StateDir::at(dir))
        .expect("taking the lock must not error")
        .expect("nothing else holds this fixture's lock")
}

/// Polls `probe` every 10 ms until `done` accepts its value or 5 s pass, and
/// returns the last value seen, so a failed assertion names the state it
/// gave up on (GM-636).
///
/// Use it, not an immediate probe, after `drop(lock)`. A `flock` belongs to
/// the open file description, and a child spawned by another thread of this
/// process inherits a copy of our lock fd until its exec closes it
/// (`O_CLOEXEC`). Lib tests share one process under `cargo test`, so a drop
/// that lands in that window reads as still held for a few ms.
fn eventually<T>(mut probe: impl FnMut() -> T, done: impl Fn(&T) -> bool) -> T {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let value = probe();
        if done(&value) || std::time::Instant::now() >= deadline {
            return value;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// A project nobody is serving and nobody has locked: a bootstrap may go
/// ahead, and nothing is there to evict.
#[test]
fn an_unheld_lock_reads_as_free() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), false).unwrap(),
        DaemonLock::Free
    );

    // Including once a daemon has held it and let it go - the pid it
    // recorded while serving must not outlive the lock itself, or a
    // recycled pid would read as a wedged incumbent.
    let lock = held_lock(dir.path());
    StateDir::at(dir.path()).record_serving_owner(std::process::id());
    drop(lock);
    let state = eventually(
        || crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), false).unwrap(),
        |s| *s == DaemonLock::Free,
    );
    assert_eq!(state, DaemonLock::Free, "a released lock is free however recently its holder was serving");
}

/// A daemon between taking the lock and binding its socket. Indistinguishable
/// from a wedged one by the lock alone, which is exactly why the daemon
/// records itself as serving separately - and why this must not be
/// evictable.
#[test]
fn a_lock_held_by_a_daemon_that_has_not_begun_serving_reads_as_starting() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = held_lock(dir.path());

    assert_eq!(
        crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), false).unwrap(),
        DaemonLock::Starting,
        "a holder that never published itself as serving is starting up, not wedged"
    );
}

/// Task 184's state, forced deterministically: the lock is held, its
/// holder published itself as serving and is alive, and nothing is
/// listening. That combination - and only that one - is a wedge.
#[test]
fn a_live_holder_that_served_and_stopped_listening_reads_as_wedged() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = held_lock(dir.path());
    StateDir::at(dir.path()).record_serving_owner(std::process::id());

    assert_eq!(
        crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), false).unwrap(),
        DaemonLock::Wedged { pid: std::process::id() },
        "a live holder that was serving and answers nothing is the wedge, and it must be \
         named by pid so `stop` and the shim can act on it"
    );
}

/// The guard that keeps the eviction path from ever taking a session away
/// from someone: a holder that answers is healthy no matter what else is
/// true of it.
#[test]
fn a_holder_that_is_still_answering_is_never_wedged() {
    let dir = tempfile::tempdir().unwrap();
    let _lock = held_lock(dir.path());
    StateDir::at(dir.path()).record_serving_owner(std::process::id());

    assert_eq!(
        crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), true).unwrap(),
        DaemonLock::Serving,
        "a daemon answering on its socket must never be a candidate for eviction"
    );
}

/// The record has to survive one daemon replacing another: a fresh holder
/// starts out as `Starting`, not as the wedged incumbent it took over
/// from.
#[test]
fn a_new_holder_does_not_inherit_its_predecessors_claim_to_be_serving() {
    let dir = tempfile::tempdir().unwrap();
    let first = held_lock(dir.path());
    StateDir::at(dir.path()).record_serving_owner(std::process::id());
    assert_eq!(StateDir::at(dir.path()).serving_owner(), Some(std::process::id()));
    drop(first);

    let _second = held_lock(dir.path());
    assert_eq!(StateDir::at(dir.path()).serving_owner(), None, "taking the lock clears the record");
    assert_eq!(
        crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), false).unwrap(),
        DaemonLock::Starting
    );
}

/// A lock file from a build that predates the record reads as `Starting` -
/// nothing is claimed about it, so nothing may be done to it. The safe
/// direction: an old daemon is left alone rather than signalled on a guess.
#[test]
fn a_lock_file_with_no_record_in_it_is_never_treated_as_wedged() {
    let dir = tempfile::tempdir().unwrap();
    // The *lock* file: this holds the lock to make the state read as held,
    // and asserts that a holder with no serving record beside it is
    // starting up rather than wedged.
    let path = dir.path().join(DAEMON_LOCK_FILE);
    let holder = File::options().create(true).write(true).truncate(false).open(&path).unwrap();
    holder.lock().unwrap();

    assert_eq!(StateDir::at(dir.path()).serving_owner(), None);
    assert_eq!(
        crate::control::lock::inspect_daemon_lock_in(&StateDir::at(dir.path()), false).unwrap(),
        DaemonLock::Starting
    );
}

/// The record is what decides whether a live process gets signalled, so a
/// half-written one must never parse. Asserted over the shapes a reader
/// could catch mid-rewrite - and over a stray one, since a lock file is
/// world-readable and this is the one pid the daemon acts on rather than
/// merely reports.
#[test]
fn a_record_without_its_terminating_newline_is_not_a_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(DAEMON_SERVING_FILE);

    for partial in ["", "1", "12", "1234"] {
        fs::write(&path, partial).unwrap();
        assert_eq!(
            StateDir::at(dir.path()).serving_owner(),
            None,
            "{partial:?} is not a finished record and must not name anything to signal"
        );
    }

    fs::write(&path, "1234\n").unwrap();
    assert_eq!(StateDir::at(dir.path()).serving_owner(), Some(1234));
}

/// A registry over `languages`, each installed as a fake plugin
/// (`test_plugin`) claiming one extension named after it (`python` ->
/// `.python-src`), plus the fixture directories backing it - dropping
/// them would delete the plugin/project directories before a test using
/// the registry is done with them. Mirrors `daemon::registry`'s own
/// `registry_over` test fixture, which is private to that module and so
/// not reusable from here directly.
fn registry_over(languages: &[&str]) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    registry_with(|plugins| {
        languages
            .iter()
            .map(|language| {
                let extension = format!(".{language}-src");
                test_plugin::install(plugins, language, &[extension.as_str()])
            })
            .collect()
    })
}

/// [`registry_over`], with the plugin directories written by `install`
/// (given the plugin root) before discovery.
fn registry_with(
    install: impl FnOnce(&Path) -> Vec<PathBuf>,
) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    let project = tempfile::tempdir().expect("failed to create a project root");
    let plugins = tempfile::tempdir().expect("failed to create a plugin root");

    let dirs = install(plugins.path());

    let discovered = crate::plugin_manifest::discover(&[plugins.path().to_path_buf()])
        .expect("the fixtures must discover cleanly");
    let root = project.path().canonicalize().expect("failed to canonicalize the fixture project root");
    let state_dir =
        project_dir(project.path()).expect("failed to resolve the fixture project's state directory");
    fs::create_dir_all(&state_dir).expect("failed to create the fixture state directory");
    let registry = PluginRegistry::new(
        &root,
        state_dir,
        discovered,
        None,
        None,
        Arc::new(crate::embedding::EmbeddingPipeline::disabled()),
    );
    (project, plugins, dirs, registry)
}

/// Runs `watch_and_route_once` a handful of times up front, the same way
/// `watcher::mod`'s own tests drain a fresh watcher before asserting on
/// it - macOS FSEvents can replay startup noise (a creation event for
/// the watched root itself) shortly after the watch begins, and letting
/// that settle first keeps it from being mistaken for the burst under
/// test. `relative_wire_path` already filters root-directory events out
/// before they would ever reach `registry`, so this exists for timing
/// hygiene rather than because noise could itself register as a round
/// trip.
fn drain_startup_noise(
    watcher: &ProjectWatcher,
    debouncer: &mut Debouncer,
    rescans: &mut Rescans,
    root: &Path,
    conn: &IndexStore,
    registry: &PluginRegistry,
) {
    for _ in 0..2 {
        watch_and_route_once(watcher, debouncer, rescans, root, conn, registry);
    }
}

/// How long [`pump_until_round_trips`] waits for the expected round trips
/// before giving up. Far beyond what an idle machine needs (one watcher
/// event, one [`DEBOUNCE_WINDOW`], one plugin spawn and call): it only
/// bounds a failing run, and a passing one returns as soon as the trips are
/// seen. Under heavy load (GM-555: load 360-745) the old fixed three-window
/// pump ended before the plugin had answered.
const ROUND_TRIP_DEADLINE: Duration = Duration::from_secs(60);

/// Debounce window for the burst tests. Deliberately wider than
/// [`DEBOUNCE_WINDOW`]: the debouncer's clock runs on the consumer side, so
/// when FSEvents delivery lags under load the events of one burst reach it
/// further apart than they were written, and a window as small as
/// `DEBOUNCE_WINDOW` can split the burst (GM-607). The tests assert
/// coalescing, not the production window length.
const BURST_TEST_WINDOW: Duration = Duration::from_secs(2);

/// Pumps `watch_and_route_once` until the plugin has logged at least
/// `expected` round trips for *distinct* paths have been logged or
/// [`ROUND_TRIP_DEADLINE`] passes, then keeps pumping for a settle period of
/// `window * 2`, and returns every round trip logged by then (repeats of a
/// path included, so the caller can assert on them). `window` is the
/// debounce window the caller's [`Debouncer`] was built with. `rescans` is
/// the caller's one scheduler for the whole test, as the consumer keeps one
/// for its life: a Rescan for dropped events, recorded here, fires in a
/// later call and reconciles the save instead of being lost.
///
/// The settle period is what lets a caller assert *exactly* `expected`:
/// any path still in the debouncer when the last expected trip was seen
/// becomes ready within one `window`, so an extra trip that
/// coalescing should have absorbed fires, and is logged, inside it.
#[allow(clippy::too_many_arguments)]
fn pump_until_round_trips(
    watcher: &ProjectWatcher,
    debouncer: &mut Debouncer,
    rescans: &mut Rescans,
    root: &Path,
    conn: &IndexStore,
    registry: &PluginRegistry,
    plugin_dir: &Path,
    expected: usize,
    window: Duration,
) -> Vec<String> {
    let deadline = std::time::Instant::now() + ROUND_TRIP_DEADLINE;
    let distinct = |dir: &Path| {
        let mut paths = test_plugin::file_changed_requests(dir);
        paths.sort();
        paths.dedup();
        paths.len()
    };
    while distinct(plugin_dir) < expected && std::time::Instant::now() < deadline {
        watch_and_route_once(watcher, debouncer, rescans, root, conn, registry);
    }
    let settled = std::time::Instant::now() + window * 2;
    while std::time::Instant::now() < settled {
        watch_and_route_once(watcher, debouncer, rescans, root, conn, registry);
    }
    test_plugin::file_changed_requests(plugin_dir)
}

/// A burst of rapid saves to the *same* file costs the plugin one round
/// trip, not one per save: the debouncer coalesces repeats of one path that
/// reach the consumer less than its window apart. Drives
/// `watch_and_route_once` - `run`'s watcher thread's own per-iteration
/// logic - directly, against a real `PluginRegistry` over a fake plugin that
/// logs every `fileChanged` round trip it answers
/// (`test_plugin::file_changed_requests`), so the burst and the assertion
/// are sequenced deterministically.
///
/// Each save's event is injected into a watcher whose OS watch is stopped,
/// in the spelling the OS reports: the claim is the coalescing, and OS
/// delivery (its lag and drops) is not part of it. Delivery is covered end
/// to end by `an_isolated_save_still_reaches_the_plugin_exactly_once`.
#[test]
fn a_burst_of_rapid_saves_to_the_same_file_costs_one_plugin_round_trip_not_one_per_save() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();

    let watcher = ProjectWatcher::injected_only(&root);
    let mut debouncer = Debouncer::new(BURST_TEST_WINDOW);
    let mut rescans = Rescans::new();

    let file = root.join("a.python-src");
    for i in 0..5 {
        fs::write(&file, format!("v{i}")).unwrap();
        watcher.inject_path(&file);
        thread::sleep(Duration::from_millis(20));
        watch_and_route_once(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);
    }

    // Every write so far was well under BURST_TEST_WINDOW apart, so nothing
    // must have settled and fired yet - proof this is actually debounced
    // rather than merely fast.
    assert!(
        test_plugin::file_changed_requests(plugin_dir).is_empty(),
        "a burst still in progress must not have reached the plugin yet"
    );

    let requested = pump_until_round_trips(
        &watcher,
        &mut debouncer,
        &mut rescans,
        &root,
        &conn,
        &registry,
        plugin_dir,
        1,
        BURST_TEST_WINDOW,
    );

    assert_eq!(
        requested.len(),
        1,
        "a burst of 5 rapid saves to the same file must cost exactly one plugin round trip, not one per save"
    );
}

/// The other half of the same claim: debouncing must only coalesce a
/// genuine *burst*, never delay or drop an isolated, non-bursty edit.
#[test]
fn an_isolated_save_still_reaches_the_plugin_exactly_once() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(DEBOUNCE_WINDOW);
    let mut rescans = Rescans::new();
    drain_startup_noise(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);

    fs::write(root.join("a.python-src"), "v0").unwrap();
    let requested = pump_until_round_trips(
        &watcher,
        &mut debouncer,
        &mut rescans,
        &root,
        &conn,
        &registry,
        plugin_dir,
        1,
        DEBOUNCE_WINDOW,
    );

    assert_eq!(requested.len(), 1, "a single isolated save must still reach the plugin, exactly once");
}

/// Debouncing coalesces repeats of the *same* path; it must not
/// accidentally coalesce two genuinely different files landing in the
/// same burst into one round trip - each still needs its own reparse.
#[test]
fn two_different_files_in_the_same_burst_each_get_their_own_round_trip() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(BURST_TEST_WINDOW);
    let mut rescans = Rescans::new();
    drain_startup_noise(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);

    fs::write(root.join("a.python-src"), "a").unwrap();
    thread::sleep(Duration::from_millis(20));
    watch_and_route_once(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);
    fs::write(root.join("b.python-src"), "b").unwrap();
    let mut requested = pump_until_round_trips(
        &watcher,
        &mut debouncer,
        &mut rescans,
        &root,
        &conn,
        &registry,
        plugin_dir,
        2,
        BURST_TEST_WINDOW,
    );
    requested.sort();
    requested.dedup();
    assert_eq!(
        requested,
        vec!["a.python-src".to_string(), "b.python-src".to_string()],
        "two distinct files in the same burst must each still get their own round trip"
    );
}

/// Number of paths of each kind the batch-order tests below put in one
/// batch. The debouncer drains in `HashMap` order, so with one path per kind
/// an unordered batch would still come out right half the time; with eight
/// of each, an unordered drain happens to put all of one kind ahead of another
/// about once in 12870 runs (1 / C(16, 8)).
const PATHS_PER_KIND: usize = 8;

/// Records `paths` (relative to `root`, in this order) into a debouncer
/// whose window has already elapsed, then runs `watch_and_route_once` once,
/// so every path settles into the same batch and is routed by that one call.
/// The watcher watches an empty directory outside `root`: no filesystem
/// event can add a path to the batch or reorder it, so the debouncer holds
/// exactly the events fed here, in the order fed.
fn route_one_batch(root: &Path, conn: &IndexStore, registry: &PluginRegistry, paths: &[String]) {
    let elsewhere = tempfile::tempdir().unwrap();
    let watcher = ProjectWatcher::new(elsewhere.path().canonicalize().unwrap()).unwrap();
    let mut debouncer = Debouncer::new(Duration::ZERO);
    for path in paths {
        debouncer.record(root.join(path));
    }
    watch_and_route_once(&watcher, &mut debouncer, &mut Rescans::new(), root, conn, registry);
}

fn record_baseline(conn: &IndexStore, file_path: &str) {
    conn.with(|c| crate::storage::write::upsert_indexed_file(c, file_path, 1, "hash")).unwrap();
}

/// The same batch with deletions in it: every deleted path (gone from disk,
/// baseline still recorded) is routed first, then creations, then
/// modifications - fed here in the opposite order.
#[test]
fn a_batch_routes_deletions_then_creations_then_modifications_whatever_the_event_order() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();

    let names = |kind: &str| -> Vec<String> {
        (0..PATHS_PER_KIND).map(|i| format!("{kind}{i}.python-src")).collect()
    };
    let (deleted, created, modified) = (names("deleted"), names("created"), names("modified"));
    for path in &deleted {
        record_baseline(&conn, path);
    }
    for path in &created {
        fs::write(root.join(path), "").unwrap();
    }
    for path in &modified {
        fs::write(root.join(path), "").unwrap();
        record_baseline(&conn, path);
    }

    let reversed: Vec<String> = modified.iter().chain(&created).chain(&deleted).cloned().collect();
    route_one_batch(&root, &conn, &registry, &reversed);

    let requested = test_plugin::file_changed_requests(plugin_dir);
    assert_eq!(
        requested.len(),
        3 * PATHS_PER_KIND,
        "each settled path is routed exactly once: {requested:?}"
    );
    let kinds: Vec<&str> = requested
        .iter()
        .map(|path| {
            if deleted.contains(path) {
                "deleted"
            } else if created.contains(path) {
                "created"
            } else {
                "modified"
            }
        })
        .collect();
    let expected: Vec<&str> = ["deleted", "created", "modified"]
        .iter()
        .flat_map(|kind| std::iter::repeat_n(*kind, PATHS_PER_KIND))
        .collect();
    assert_eq!(kinds, expected, "deletions, then creations, then modifications: {requested:?}");
}

// --- GM-515: a batch's created files are announced before they are routed --
// Numbers name the behaviours in docs/architecture/gm-515-batch-presence.md.

/// [`registry_over`] for `languages`, each plugin declaring `files_created`.
fn declaring_registry(
    languages: &[&str],
) -> (tempfile::TempDir, tempfile::TempDir, Vec<PathBuf>, PluginRegistry) {
    registry_with(|plugins| {
        languages
            .iter()
            .map(|language| {
                let extension = format!(".{language}-src");
                let dir = test_plugin::install(plugins, language, &[extension.as_str()]);
                test_plugin::declare_files_created(&dir);
                dir
            })
            .collect()
    })
}

/// `PATHS_PER_KIND` paths named `<kind><i>.python-src`.
fn python_paths(kind: &str) -> Vec<String> {
    (0..PATHS_PER_KIND).map(|i| format!("{kind}{i}.python-src")).collect()
}

/// The `filesCreated` lines of [`test_plugin::notifications`].
fn files_created_notifications(plugin_dir: &Path) -> Vec<String> {
    test_plugin::notifications(plugin_dir)
        .into_iter()
        .filter(|line| line.starts_with("filesCreated "))
        .collect()
}

/// The paths one `"filesCreated a,b"` notification line names, sorted.
fn announced_paths(line: &str) -> Vec<String> {
    let mut paths: Vec<String> =
        line.trim_start_matches("filesCreated ").split(',').map(str::to_string).collect();
    paths.sort();
    paths
}

/// [`test_plugin::frames`] for `fileChanged`/`filesCreated` only, in send order.
fn routing_frames(plugins_root: &Path) -> Vec<String> {
    test_plugin::frames(plugins_root)
        .into_iter()
        .filter(|frame| frame.ends_with(" fileChanged") || frame.ends_with(" filesCreated"))
        .collect()
}

/// Writes the deleted/created/modified fixture of the batch-order tests:
/// deleted paths have a baseline and no file, created ones a file and no
/// baseline, modified ones both. Returns the three lists.
fn three_kinds(root: &Path, conn: &IndexStore, created: usize) -> (Vec<String>, Vec<String>, Vec<String>) {
    let (deleted, modified) = (python_paths("deleted"), python_paths("modified"));
    let created: Vec<String> = (0..created).map(|i| format!("created{i}.python-src")).collect();
    for path in &deleted {
        record_baseline(conn, path);
    }
    for path in &created {
        fs::write(root.join(path), "").unwrap();
    }
    for path in &modified {
        fs::write(root.join(path), "").unwrap();
        record_baseline(conn, path);
    }
    (deleted, created, modified)
}

/// 1: a plugin declaring `files_created` is told once, after the batch's
/// deletions and before its first creation, naming every created path in the
/// order they are then routed; every path still gets exactly one
/// `fileChanged`. Fed modified -> created -> deleted.
///
/// Control: remove the `registry.announce_created(conn, &order.created)` call in
/// `watch_and_route_once` (no `filesCreated`), or move it before the deleted
/// loop (the plugin is not running yet, so nothing is sent; with it running,
/// the frame lands first).
#[test]
fn a_declaring_plugin_is_told_of_a_batchs_creations_between_its_deletions_and_its_creations() {
    let (project, plugins, dirs, registry) = declaring_registry(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let (deleted, created, modified) = three_kinds(&root, &conn, PATHS_PER_KIND);

    let reversed: Vec<String> = modified.iter().chain(&created).chain(&deleted).cloned().collect();
    route_one_batch(&root, &conn, &registry, &reversed);

    let requested = test_plugin::file_changed_requests(plugin_dir);
    assert_eq!(requested.len(), 3 * PATHS_PER_KIND, "each path is routed exactly once: {requested:?}");
    assert!(requested[..PATHS_PER_KIND].iter().all(|path| deleted.contains(path)), "{requested:?}");
    let routed_created = &requested[PATHS_PER_KIND..2 * PATHS_PER_KIND];
    assert!(routed_created.iter().all(|path| created.contains(path)), "{requested:?}");
    assert!(requested[2 * PATHS_PER_KIND..].iter().all(|path| modified.contains(path)), "{requested:?}");

    assert_eq!(
        files_created_notifications(plugin_dir),
        vec![format!("filesCreated {}", routed_created.join(","))],
        "one notification naming every created path, in routing order"
    );
    let mut expected = vec!["python fileChanged".to_string(); PATHS_PER_KIND];
    expected.push("python filesCreated".to_string());
    expected.extend(vec!["python fileChanged".to_string(); 2 * PATHS_PER_KIND]);
    assert_eq!(routing_frames(plugins.path()), expected, "deletions, the announcement, then the rest");
}

/// 2: a plugin that does not declare `files_created` sees only per-file
/// `fileChanged`, in GM-505's order, for the same batch.
///
/// Control: drop the `files_created` capability gate in
/// `PluginProcess::notify_files_created` -> a `filesCreated` frame appears.
#[test]
fn a_plugin_that_does_not_declare_files_created_is_never_sent_it() {
    let (project, plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let (deleted, created, modified) = three_kinds(&root, &conn, PATHS_PER_KIND);

    let reversed: Vec<String> = modified.iter().chain(&created).chain(&deleted).cloned().collect();
    route_one_batch(&root, &conn, &registry, &reversed);

    assert_eq!(test_plugin::file_changed_requests(plugin_dir).len(), 3 * PATHS_PER_KIND);
    assert_eq!(files_created_notifications(plugin_dir), Vec::<String>::new());
    assert_eq!(
        routing_frames(plugins.path()),
        vec!["python fileChanged".to_string(); 3 * PATHS_PER_KIND],
        "per-file fileChanged only"
    );
}

/// 3: one created file is no importer-and-target pair: nothing is announced,
/// though the plugin is running (spawned by the batch's deletions).
///
/// Control: lower the `file_paths.len() < 2` threshold in
/// `PluginRegistry::announce_created` to `< 1`.
#[test]
fn a_single_created_file_is_not_announced() {
    let (project, _plugins, dirs, registry) = declaring_registry(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let (deleted, created, modified) = three_kinds(&root, &conn, 1);

    let batch: Vec<String> = modified.iter().chain(&created).chain(&deleted).cloned().collect();
    route_one_batch(&root, &conn, &registry, &batch);

    assert!(test_plugin::file_changed_requests(plugin_dir).contains(&created[0]), "the file is still routed");
    assert_eq!(files_created_notifications(plugin_dir), Vec::<String>::new());
}

/// 4: a sleeping plugin is neither woken nor told; its queue replays every
/// created path once, on the wake that reads the disk anyway.
///
/// Control: make `PluginSupervisor::files_created` spawn or wake the process
/// when it has none (or make `announce_created` call `get_or_spawn`) -> a
/// second spawn before the replay, and a `filesCreated`.
#[test]
fn a_sleeping_plugin_is_neither_woken_nor_told_and_replays_each_created_file_once() {
    let (project, _plugins, dirs, registry) = declaring_registry(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let created = python_paths("created");
    for path in &created {
        fs::write(root.join(path), "").unwrap();
    }
    registry.get_or_spawn("python").unwrap().sleep_now("GM-515 test");
    assert_eq!(test_plugin::spawns(plugin_dir).len(), 1);

    route_one_batch(&root, &conn, &registry, &created);

    assert_eq!(test_plugin::spawns(plugin_dir).len(), 1, "the batch neither woke nor spawned the plugin");
    assert_eq!(test_plugin::file_changed_requests(plugin_dir), Vec::<String>::new(), "queued, not sent");

    assert_eq!(registry.replay_pending(&conn), PATHS_PER_KIND);
    let mut replayed = test_plugin::file_changed_requests(plugin_dir);
    replayed.sort();
    let mut expected = created.clone();
    expected.sort();
    assert_eq!(replayed, expected, "each created path is replayed exactly once");
    assert_eq!(files_created_notifications(plugin_dir), Vec::<String>::new(), "and never announced");
}

/// 4b: a language with no supervisor yet is not spawned to be told: its
/// first created file spawns it afterwards, and a fresh process reads the
/// disk the batch already wrote.
///
/// Control: replace the supervisor lookup in `announce_created` with
/// `get_or_spawn` -> a `filesCreated` reaches the new process.
#[test]
fn a_language_not_yet_spawned_is_not_spawned_to_be_told() {
    let (project, _plugins, dirs, registry) = declaring_registry(&["python"]);
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let created = python_paths("created");
    for path in &created {
        fs::write(root.join(path), "").unwrap();
    }

    route_one_batch(&root, &conn, &registry, &created);

    assert_eq!(test_plugin::spawns(plugin_dir).len(), 1, "spawned once, by routing");
    assert_eq!(test_plugin::file_changed_requests(plugin_dir).len(), PATHS_PER_KIND);
    assert_eq!(files_created_notifications(plugin_dir), Vec::<String>::new());
}

/// 5: a workspace file, a file under the language's `exclude_dirs` and an
/// unclaimed file are not announced; a language left with one path after
/// filtering is not told; a failed language is not told.
///
/// Control: remove, in turn, `announce_created`'s
/// `workspace_language_matches` filter (the first line names
/// `setup.python-src`), its `exclude_dirs` filter by using `language_for`
/// instead of `indexing_language` (`vendor/c.python-src`), or its
/// `is_failed_language` filter (a later line appears).
#[test]
fn workspace_excluded_and_failed_language_files_are_not_announced() {
    let (project, _plugins, dirs, registry) = registry_with(|plugins| {
        let dir = test_plugin::install_with_workspace(
            plugins,
            "python",
            &[".python-src"],
            &["setup.python-src"],
            &["vendor"],
        );
        test_plugin::declare_files_created(&dir);
        vec![dir]
    });
    let plugin_dir = &dirs[0];
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    fs::write(root.join("barrier.python-src"), "").unwrap();
    let supervisor = registry.get_or_spawn("python").unwrap();
    // A round trip after each announcement: the plugin reads its stdin in
    // order, so the notification is logged by the time the answer arrives.
    let barrier = || supervisor.file_changed(&conn, "barrier.python-src".to_string());
    let paths = |names: &[&str]| -> Vec<String> { names.iter().map(|name| name.to_string()).collect() };

    registry.announce_created(
        &conn,
        &paths(&["a.python-src", "setup.python-src", "vendor/c.python-src", "notes.txt", "b.python-src"]),
    );
    barrier();
    registry.announce_created(&conn, &paths(&["a.python-src", "setup.python-src", "vendor/c.python-src"]));
    barrier();
    registry.set_failed_languages(["python".to_string()]);
    registry.announce_created(&conn, &paths(&["a.python-src", "b.python-src"]));
    barrier();

    assert_eq!(files_created_notifications(plugin_dir), vec!["filesCreated a.python-src,b.python-src"]);
}

/// 5b: a created file another language declared as a watch path is routed
/// as that language's workspace file, so it is left out of the claiming
/// language's `filesCreated`.
#[test]
fn a_created_declared_watch_path_is_not_announced() {
    let (project, _plugins, dirs, registry) = declaring_registry(&["python", "rust"]);
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    fs::write(root.join("barrier.rust-src"), "").unwrap();
    conn.with(|conn| {
        crate::storage::schema::set_resolution_facts(
            conn,
            "python",
            Some("facts"),
            &["r1.rust-src".to_string()],
        )
    })
    .unwrap();
    let supervisor = registry.get_or_spawn("rust").unwrap();

    registry.announce_created(
        &conn,
        &["r1.rust-src".to_string(), "r2.rust-src".to_string(), "r3.rust-src".to_string()],
    );
    supervisor.file_changed(&conn, "barrier.rust-src".to_string());

    assert_eq!(files_created_notifications(&dirs[1]), vec!["filesCreated r2.rust-src,r3.rust-src"]);
}

/// 6: created files of two languages are announced per language, each with
/// only its own paths, and each plugin receives its announcement before the
/// `fileChanged` of its own creations. The order *across* the two plugins is
/// not asserted: each is a separate process appending to the shared frame log
/// when it reads a fire-and-forget notification, so that order is the
/// scheduler's, not core's.
///
/// Controls: send the whole created list to every running language in
/// `announce_created` -> each line names all four paths; announce after
/// routing the batch's creations -> a plugin's `filesCreated` follows its
/// `fileChanged` frames.
#[test]
fn created_files_of_two_languages_are_announced_per_language() {
    let (project, plugins, dirs, registry) = declaring_registry(&["python", "rust"]);
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let created: Vec<String> =
        ["p1.python-src", "r1.rust-src", "p2.python-src", "r2.rust-src"].map(str::to_string).to_vec();
    for path in &created {
        fs::write(root.join(path), "").unwrap();
    }
    registry.get_or_spawn("rust").unwrap();
    registry.get_or_spawn("python").unwrap();

    route_one_batch(&root, &conn, &registry, &created);

    let python = files_created_notifications(&dirs[0]);
    let rust = files_created_notifications(&dirs[1]);
    assert_eq!(python.len(), 1, "{python:?}");
    assert_eq!(rust.len(), 1, "{rust:?}");
    assert_eq!(announced_paths(&python[0]), vec!["p1.python-src", "p2.python-src"]);
    assert_eq!(announced_paths(&rust[0]), vec!["r1.rust-src", "r2.rust-src"]);
    let frames = routing_frames(plugins.path());
    for language in ["python", "rust"] {
        let own: Vec<&str> = frames
            .iter()
            .filter_map(|frame| frame.strip_prefix(language).and_then(|rest| rest.strip_prefix(' ')))
            .collect();
        assert_eq!(own, vec!["filesCreated", "fileChanged", "fileChanged"], "{language}: {frames:?}");
    }
}

/// A pid that belonged to a process which has since exited.
fn exited_pid() -> u32 {
    let mut child = std::process::Command::new("true").spawn().expect("failed to spawn `true`");
    let pid = child.id();
    child.wait().expect("failed to reap `true`");
    pid
}

/// A rebuild marker counts only while the pid it names is alive and the
/// daemon lock is held; a missing or unreadable marker is no rebuild.
///
/// Control: drop the `is_alive`/`daemon_lock_held` check in
/// `rebuild_in_progress_in`: the marker reads as a rebuild after its lock is
/// released.
#[test]
fn a_rebuild_marker_counts_only_while_its_pid_lives_and_the_daemon_lock_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let marker = StateDir::at(dir.path()).rebuild_marker_file();
    assert_eq!(rebuild_in_progress_in(&StateDir::at(dir.path())).unwrap(), None, "no marker");

    StateDir::at(dir.path()).write_rebuild_marker("init").unwrap();
    let lock = held_lock(dir.path());
    let rebuild =
        rebuild_in_progress_in(&StateDir::at(dir.path())).unwrap().expect("a live marker under a held lock");
    assert_eq!((rebuild.pid, rebuild.command.as_str()), (std::process::id(), "init"));

    drop(lock);
    let rebuild = eventually(|| rebuild_in_progress_in(&StateDir::at(dir.path())).unwrap(), |r| r.is_none());
    assert_eq!(rebuild, None, "the lock was released");

    let _lock = held_lock(dir.path());
    std::fs::write(&marker, format!("{}\n0\nreindex\n", exited_pid())).unwrap();
    assert_eq!(rebuild_in_progress_in(&StateDir::at(dir.path())).unwrap(), None, "the pid is dead");

    std::fs::write(&marker, "not a pid\n").unwrap();
    assert_eq!(rebuild_in_progress_in(&StateDir::at(dir.path())).unwrap(), None, "an unreadable marker");
}

/// A live marker under a daemon lock that cannot be opened is no rebuild:
/// the lock reads as free, so the shim may bootstrap.
///
/// Control: probe with `OnUnreadable::Held` in `rebuild_in_progress_in`: the
/// marker reads as a rebuild.
#[cfg(unix)]
#[test]
fn a_live_rebuild_marker_under_an_unopenable_daemon_lock_is_no_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = StateDir::at(dir.path());
    state_dir.write_rebuild_marker("reindex").unwrap();
    if !crate::paths::state_dir::make_daemon_lock_unopenable(&state_dir) {
        return;
    }
    assert_eq!(rebuild_in_progress_in(&state_dir).unwrap(), None);
}

/// A state directory reports the plugin pid files, suspension markers,
/// progress snapshot, phase and serving owner its files hold.
#[test]
fn a_state_dir_reports_what_its_files_hold() {
    let dir = tempfile::tempdir().unwrap();
    let sd = StateDir::at(dir.path());
    std::fs::write(sd.plugin_pid_file("rust"), "1\n").unwrap();
    std::fs::write(sd.plugin_suspended_marker("go"), "crashed\n").unwrap();
    assert_eq!(sd.plugin_pid_files().len(), 1);
    assert_eq!(sd.suspended_markers(), vec![("go".to_string(), "crashed".to_string())]);

    let snapshot = indexing_status::ProgressSnapshot { pid: 7, phase: "walk".into(), ..Default::default() };
    std::fs::write(sd.progress_file(), serde_json::to_string(&snapshot).unwrap()).unwrap();
    assert_eq!(indexing_status::read_progress(&sd), Some(snapshot));

    std::fs::write(sd.phase_file(), "walk\n").unwrap();
    assert_eq!(sd.read_phase().as_deref(), Some("walk"));

    sd.record_serving_owner(4321);
    assert_eq!(sd.serving_owner(), Some(4321));
}

// --- GM-616: a Rescan reconciles the subtree whose events the OS dropped ---
// Numbers name the behaviours in docs/design/GM-616-fsevents-rescan.md §6.
//
// These tests drive `watch_and_route_once` over a real watcher whose
// debouncer window is an hour: every ordinary event the edits below cause is
// recorded and never settles, exactly as if the OS had dropped it. Only an
// injected Rescan (`ProjectWatcher::inject_rescan`) can reach the index.

/// Longer than any test runs, so no path event ever settles and routes.
const SWALLOWING_WINDOW: Duration = Duration::from_secs(3600);

/// A scheduler with no settle time and no gap, so a recorded Rescan is due
/// on the same `watch_and_route_once` iteration.
fn immediate_rescans() -> Rescans {
    Rescans::with_scheduler(RescanScheduler::with_timings(
        Duration::ZERO,
        crate::watcher::rescan::RESCAN_MAX_DELAY,
        0,
    ))
}

/// A file-backed index in `project`'s state directory (a language reindex
/// swaps it by its path) whose project walk has completed
/// (`meta.bulkIndexedAt` set), as the reconcile requires.
fn walked_index(project: &Path) -> IndexStore {
    let conn = crate::storage::connection::open(project).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    schema::ensure_current(&conn, &crate::plugin_manifest::fingerprint::fixture_indexer_version()).unwrap();
    let updated = conn.execute("UPDATE meta SET bulkIndexedAt = CURRENT_TIMESTAMP WHERE id = 1", []).unwrap();
    assert_eq!(updated, 1, "the fixture index must have its meta row");
    IndexStore::new(conn)
}

/// Writes `file_path` under `root` and records it as indexed at its current
/// mtime: fresh, so a reconcile leaves it alone until it changes.
fn indexed_file(root: &Path, conn: &IndexStore, file_path: &str) {
    let path = root.join(file_path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "v0").unwrap();
    let mtime = crate::fsutil::mtime_millis(&fs::metadata(&path).unwrap()).unwrap();
    conn.with(|c| crate::storage::write::upsert_indexed_file(c, file_path, mtime, "indexed")).unwrap();
}

/// Rewrites `file_path` with a later mtime than its indexed one.
fn edit(root: &Path, file_path: &str) {
    let path = root.join(file_path);
    let before = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "v1").unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(before + Duration::from_secs(2))
        .unwrap();
}

fn is_stale(conn: &IndexStore, root: &Path, file_path: &str) -> bool {
    conn.with(|c| crate::ingest::staleness::is_stale(c, root, file_path)).unwrap()
}

/// Runs `watch_and_route_once` until `done` holds after an iteration, or
/// [`ROUND_TRIP_DEADLINE`] passes; returns whether `done` held. A Rescan run
/// completes inside the iteration that starts it, so `done` sees its whole
/// effect.
fn pump_until(
    watcher: &ProjectWatcher,
    debouncer: &mut Debouncer,
    rescans: &mut Rescans,
    root: &Path,
    conn: &IndexStore,
    registry: &PluginRegistry,
    done: impl Fn() -> bool,
) -> bool {
    let deadline = std::time::Instant::now() + ROUND_TRIP_DEADLINE;
    while std::time::Instant::now() < deadline {
        watch_and_route_once(watcher, debouncer, rescans, root, conn, registry);
        if done() {
            return true;
        }
    }
    false
}

fn requested(plugin_dir: &Path, file_path: &str) -> bool {
    test_plugin::file_changed_requests(plugin_dir).iter().any(|path| path == file_path)
}

/// Behaviour 4, the core fix: an edit whose events were dropped is reindexed
/// once a root Rescan arrives; an untouched file is not.
#[test]
fn an_edit_whose_events_were_dropped_is_reindexed_after_a_root_rescan() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let root = project.path().canonicalize().unwrap();
    let conn = walked_index(project.path());
    indexed_file(&root, &conn, "a.python-src");
    indexed_file(&root, &conn, "untouched.python-src");

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(SWALLOWING_WINDOW);
    let mut rescans = immediate_rescans();
    edit(&root, "a.python-src");
    for _ in 0..3 {
        watch_and_route_once(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);
    }
    assert!(test_plugin::file_changed_requests(plugin_dir).is_empty(), "the edit's own events are swallowed");
    assert!(is_stale(&conn, &root, "a.python-src"), "the index holds the edited file's old version");

    watcher.inject_rescan(&root);
    let reindexed = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        requested(plugin_dir, "a.python-src")
    });

    assert!(reindexed, "a root rescan must reindex the edit whose events were dropped");
    assert_eq!(
        test_plugin::file_changed_requests(plugin_dir),
        vec!["a.python-src".to_string()],
        "only the changed file is reparsed"
    );
    assert!(!is_stale(&conn, &root, "a.python-src"), "the index now holds the file as it is on disk");
}

/// Behaviour 5: a file deleted and one created with no event reaching the
/// daemon are retired and indexed by a root Rescan.
#[test]
fn a_deletion_and_a_creation_whose_events_were_dropped_are_reconciled_by_a_rescan() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let root = project.path().canonicalize().unwrap();
    let conn = walked_index(project.path());
    indexed_file(&root, &conn, "gone.python-src");
    indexed_file(&root, &conn, "kept.python-src");

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(SWALLOWING_WINDOW);
    let mut rescans = immediate_rescans();
    fs::remove_file(root.join("gone.python-src")).unwrap();
    fs::write(root.join("new.python-src"), "v0").unwrap();

    watcher.inject_rescan(&root);
    let reconciled = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        requested(plugin_dir, "gone.python-src") && requested(plugin_dir, "new.python-src")
    });

    assert!(
        reconciled,
        "the deletion and the creation must both be routed: {:?}",
        test_plugin::file_changed_requests(plugin_dir)
    );
    assert!(!requested(plugin_dir, "kept.python-src"), "an untouched file is not reparsed");
    let baseline = |file_path: &str| {
        conn.with(|c| crate::ingest::staleness::has_indexed_baseline(c, file_path)).unwrap()
    };
    assert!(!baseline("gone.python-src"), "the deleted file is retired from the index");
    assert!(baseline("new.python-src"), "the created file is indexed");
}

/// Behaviour 6: a Rescan of a subtree reconciles only that subtree; an edit
/// outside it stays stale until a root Rescan.
#[test]
fn a_subtree_rescan_reconciles_only_that_subtree() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let root = project.path().canonicalize().unwrap();
    let conn = walked_index(project.path());
    indexed_file(&root, &conn, "sub/inside.python-src");
    indexed_file(&root, &conn, "outside.python-src");

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(SWALLOWING_WINDOW);
    let mut rescans = immediate_rescans();
    edit(&root, "sub/inside.python-src");
    edit(&root, "outside.python-src");

    watcher.inject_rescan(root.join("sub"));
    let inside = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        requested(plugin_dir, "sub/inside.python-src")
    });
    assert!(inside, "the rescanned subtree's edit is reindexed");
    assert!(
        !requested(plugin_dir, "outside.python-src"),
        "an edit outside the rescanned subtree is not reconciled by its run"
    );
    assert!(is_stale(&conn, &root, "outside.python-src"), "and stays stale");

    watcher.inject_rescan(&root);
    let outside = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        requested(plugin_dir, "outside.python-src")
    });
    assert!(outside, "a root rescan then reconciles it");
}

/// Behaviour 9: a `.gitignore` edit whose events were dropped, then a
/// Rescan: the newly ignored file leaves the index, through
/// `gitignore_changed`'s reindex of its language.
#[test]
fn a_gitignore_edit_whose_events_were_dropped_is_rechecked_by_a_rescan() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let root = project.path().canonicalize().unwrap();
    let conn = walked_index(project.path());
    for file_path in ["src/a.python-src", "generated/x.python-src"] {
        indexed_file(&root, &conn, file_path);
        conn.with(|c| {
            c.execute(
                "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, language)
                 VALUES (?1, 'File', ?2, ?2, ?2, 1, 0, 1, 0, 'python')",
                rusqlite::params![format!("{file_path}:{file_path}"), file_path],
            )
        })
        .unwrap();
    }

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(SWALLOWING_WINDOW);
    let mut rescans = immediate_rescans();
    fs::write(root.join(GITIGNORE_FILE_NAME), "generated/\n").unwrap();
    // The previous reconcile started before this edit.
    let edited = fs::metadata(root.join(GITIGNORE_FILE_NAME)).unwrap().modified().unwrap();
    rescans.gitignores_since = edited.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64 - 1;
    let file_node = |file_path: &str| {
        conn.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM nodes WHERE kind = 'File' AND filePath = ?1",
                [file_path],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap()
            > 0
    };
    assert!(file_node("generated/x.python-src"));

    watcher.inject_rescan(&root);
    let rechecked = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        !test_plugin::spawns(plugin_dir).is_empty()
    });

    assert!(rechecked, "the rescan's .gitignore recheck must reindex python, which lost a file");
    assert!(!file_node("generated/x.python-src"), "the newly ignored file has left the index");
}

/// Behaviour 9, the same-second case: a `.gitignore` whose mtime is the whole
/// second the Rescans watermark was taken in (written after the previous
/// reconcile read it) is still rechecked, because the watermark is one second
/// before that.
#[test]
fn a_gitignore_written_in_the_watermark_second_is_rechecked_by_a_rescan() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let root = project.path().canonicalize().unwrap();
    let conn = walked_index(project.path());
    for file_path in ["src/a.python-src", "generated/x.python-src"] {
        indexed_file(&root, &conn, file_path);
        conn.with(|c| {
            c.execute(
                "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, language)
                 VALUES (?1, 'File', ?2, ?2, ?2, 1, 0, 1, 0, 'python')",
                rusqlite::params![format!("{file_path}:{file_path}"), file_path],
            )
        })
        .unwrap();
    }

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(SWALLOWING_WINDOW);
    // The watermark comes from `Rescans::new`'s own clock read; retry until
    // that read and ours fall in one second, so the second is known.
    let now_secs = || SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let (mut rescans, watermark_second) = loop {
        let before = now_secs();
        let rescans = immediate_rescans();
        if now_secs() == before {
            break (rescans, before);
        }
    };
    let gitignore = root.join(GITIGNORE_FILE_NAME);
    fs::write(&gitignore, "generated/\n").unwrap();
    fs::File::options()
        .write(true)
        .open(&gitignore)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(watermark_second))
        .unwrap();
    let file_node = |file_path: &str| {
        conn.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM nodes WHERE kind = 'File' AND filePath = ?1",
                [file_path],
                |row| row.get::<_, i64>(0),
            )
        })
        .unwrap()
            > 0
    };
    assert!(file_node("generated/x.python-src"));

    watcher.inject_rescan(&root);
    let rechecked = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        !test_plugin::spawns(plugin_dir).is_empty()
    });

    assert!(rechecked, "a .gitignore from the watermark's own second must reach gitignore_changed");
    assert!(!file_node("generated/x.python-src"), "the newly ignored file has left the index");
}

/// After a `.gitignore` edit un-ignores more files than the guard, Rescans
/// index none of them: the Rescan whose watermark predates the edit runs the
/// gate, which defers them, and its reconcile skips them; a later Rescan
/// whose watermark is past the edit (no gate) skips them too, and still
/// indexes a file created after the edit.
///
/// Control: filter the deferred files only in a `Starved` reconcile - the
/// first Rescan indexes them; or filter every created file of a language
/// with deferred files - `src/new.python-src` is never indexed.
#[test]
fn rescans_after_an_over_guard_unignore_index_none_of_the_unignored_files() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let plugin_dir = &dirs[0];
    let root = project.path().canonicalize().unwrap();
    let conn = walked_index(project.path());
    indexed_file(&root, &conn, "src/a.python-src");
    let generated = root.join("generated");
    fs::create_dir_all(&generated).unwrap();
    for index in 0..=GITIGNORE_REINDEX_GUARD {
        fs::File::create(generated.join(format!("f{index}.python-src"))).unwrap();
    }
    fs::write(root.join(GITIGNORE_FILE_NAME), "").unwrap();
    let edited = fs::metadata(root.join(GITIGNORE_FILE_NAME))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let watcher = ProjectWatcher::new(&root).unwrap();
    let mut debouncer = Debouncer::new(SWALLOWING_WINDOW);
    let mut rescans = immediate_rescans();
    // The previous reconcile started before the un-ignore: this Rescan runs
    // the gate. The edited file marks the Rescan's reconcile as done.
    rescans.gitignores_since = edited - 1;
    edit(&root, "src/a.python-src");
    watcher.inject_rescan(&root);
    let reconciled = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        requested(plugin_dir, "src/a.python-src")
    });
    assert!(reconciled, "the rescan must reindex the edited file");
    assert_eq!(
        test_plugin::file_changed_requests(plugin_dir),
        vec!["src/a.python-src".to_string()],
        "no un-ignored file is indexed by the rescan that ran the gate"
    );

    // Past the edit: this Rescan does not run the gate.
    rescans.gitignores_since = edited;
    fs::write(root.join("src/new.python-src"), "v0").unwrap();
    watcher.inject_rescan(&root);
    let reconciled = pump_until(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry, || {
        requested(plugin_dir, "src/new.python-src")
    });
    assert!(reconciled, "a file created after the un-ignore is indexed");
    assert_eq!(
        test_plugin::file_changed_requests(plugin_dir),
        vec!["src/a.python-src".to_string(), "src/new.python-src".to_string()],
        "no un-ignored file is indexed by a later rescan either"
    );
    let baseline = |file_path: &str| {
        conn.with(|c| crate::ingest::staleness::has_indexed_baseline(c, file_path)).unwrap()
    };
    assert!(!baseline("generated/f0.python-src"));
}

// --- GM-725: the watcher clock behind a by-name answer's quiet note ---

/// A fresh clock reports no quiet, however late it is asked: no consumer
/// listens yet.
#[test]
fn a_clock_no_consumer_started_reports_no_quiet() {
    let clock = WatcherClock::new();
    let late = std::time::Instant::now() + Duration::from_secs(3600);
    assert_eq!(clock.quiet_for_at(late), None);
    assert_eq!(clock.quiet_worth_saying_at(late), None);
}

/// After an event the quiet grows one for one with time, and is worth
/// saying from exactly `WATCHER_QUIET_HINT_AFTER` on, not before.
///
/// Control: in `quiet_worth_saying_at`, compare with `>` instead of `>=` -
/// the quiet at exactly the threshold is dropped and the boundary assertion
/// fails.
#[test]
fn the_quiet_grows_with_time_and_is_worth_saying_from_the_threshold() {
    let clock = WatcherClock::new();
    let before = std::time::Instant::now();
    clock.heard();

    let at = |secs: u64| before + Duration::from_secs(secs);
    let ten = clock.quiet_for_at(at(10)).expect("an event was heard");
    let twenty = clock.quiet_for_at(at(20)).expect("an event was heard");
    assert_eq!(twenty - ten, Duration::from_secs(10), "the quiet grows one for one with time");
    assert!(ten >= Duration::from_secs(10) - Duration::from_millis(1), "{ten:?}");

    let last = at(10) - ten;
    assert_eq!(clock.quiet_worth_saying_at(last + WATCHER_QUIET_HINT_AFTER), Some(WATCHER_QUIET_HINT_AFTER));
    assert_eq!(clock.quiet_worth_saying_at(last + WATCHER_QUIET_HINT_AFTER - Duration::from_millis(1)), None);
    assert_eq!(clock.quiet_worth_saying_at(at(4)), None, "4 s after the event is recent");
    assert_eq!(WATCHER_QUIET_HINT_AFTER, Duration::from_secs(5), "the threshold the spec names");
}

/// A later event resets the quiet.
///
/// Control: make `heard` store only when no event was recorded yet
/// (`compare_exchange(0, ..)`) - the second event leaves the quiet as it was.
#[test]
fn a_later_event_resets_the_quiet() {
    let clock = WatcherClock::new();
    clock.heard();
    let probe = std::time::Instant::now() + Duration::from_secs(60);
    let first = clock.quiet_for_at(probe).unwrap();
    thread::sleep(Duration::from_millis(50));
    clock.heard();
    let second = clock.quiet_for_at(probe).unwrap();
    assert!(first >= second + Duration::from_millis(40), "first {first:?}, second {second:?}");
}

/// A watcher over a fresh empty directory, its setup noise drained by
/// receiving until nothing arrives for a second; the signal record cleared.
/// `next_change` is called directly, so no registry's clock sees the noise.
fn quiet_watcher(root: &Path) -> ProjectWatcher {
    let watcher = ProjectWatcher::new(root).unwrap();
    while watcher.next_change(Duration::from_secs(1)).is_some() {}
    watcher.take_signal_seen();
    watcher
}

/// The consumer stamps the clock for every signal the watcher receives,
/// one it drops as ignored included, and never when none arrives.
///
/// Controls: in `watch_and_route_once`, stamp only on `Some(change)` - the
/// ignored path leaves the clock silent and the second assertion fails; or
/// stamp on every iteration - the first assertion fails.
#[test]
fn an_ignored_path_stamps_the_watcher_clock() {
    let (project, _plugins, _dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let watcher = quiet_watcher(&root);
    let mut debouncer = Debouncer::new(DEBOUNCE_WINDOW);
    let now = || std::time::Instant::now();

    watch_and_route_once(&watcher, &mut debouncer, &mut Rescans::new(), &root, &conn, &registry);
    assert_eq!(registry.watcher_clock().quiet_for_at(now()), None, "no signal, no stamp");

    let ignored = root.join(".git/objects/ab/cdef");
    assert!(watcher.is_ignored(&ignored), "the fixture path must be ignored");
    watcher.inject_path(&ignored);
    watch_and_route_once(&watcher, &mut debouncer, &mut Rescans::new(), &root, &conn, &registry);
    let quiet = registry.watcher_clock().quiet_for_at(now()).expect("an ignored path stamps the clock");
    assert!(quiet < Duration::from_secs(5), "stamped just now: {quiet:?}");
}

/// A Rescan stamps the clock too.
#[test]
fn a_rescan_stamps_the_watcher_clock() {
    let (project, _plugins, _dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let watcher = quiet_watcher(&root);
    let mut debouncer = Debouncer::new(DEBOUNCE_WINDOW);

    watcher.inject_rescan(&root);
    watch_and_route_once(&watcher, &mut debouncer, &mut Rescans::new(), &root, &conn, &registry);
    assert!(registry.watcher_clock().quiet_for_at(std::time::Instant::now()).is_some());
}

/// The quiet counts from the consumer's start: before it the clock reports
/// none; once the consumer has started it reports one, with no event.
///
/// Control: drop the `heard()` before the loop in `spawn_watch_consumer` -
/// the clock stays silent and the wait times out.
#[test]
fn the_quiet_counts_from_the_consumer_start() {
    let (project, _plugins, _dirs, registry) = registry_over(&["python"]);
    let registry = Arc::new(registry);
    let root = project.path().canonicalize().unwrap();
    let watcher = quiet_watcher(&root);
    assert_eq!(registry.watcher_clock().quiet_for_at(std::time::Instant::now()), None);

    super::watch_loop::spawn_watch_consumer(
        watcher,
        Arc::new(test_plugin::empty_index()),
        Arc::clone(&registry),
        root,
        super::watch_loop::ConsumerStart::AfterWalk,
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while registry.watcher_clock().quiet_for_at(std::time::Instant::now()).is_none() {
        assert!(std::time::Instant::now() < deadline, "the consumer never started the clock");
        thread::sleep(Duration::from_millis(10));
    }
}

// --- GM-727: the starvation watchdog sweeps the disk when the stream is silent ---
// B-numbers name the behaviours in docs/design/GM-727-starvation-watchdog.md §7.
//
// These tests drive `watch_and_route_once` over a watcher that receives
// nothing from the OS (`ProjectWatcher::injected_only`), with a fake canary
// and a clock the test advances between iterations: starvation is an input,
// not something the OS is pushed into.

/// A clock that stands still until the test advances it.
#[derive(Clone)]
struct FakeClock {
    base: std::time::Instant,
    elapsed_ms: Arc<std::sync::atomic::AtomicU64>,
}

impl FakeClock {
    fn new() -> Self {
        Self { base: std::time::Instant::now(), elapsed_ms: Arc::default() }
    }

    fn now(&self) -> std::time::Instant {
        self.base + Duration::from_millis(self.elapsed_ms.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn advance(&self, by: Duration) {
        self.elapsed_ms.fetch_add(by.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }
}

/// A canary that is heard after every probe (`heard`) or never; it counts
/// the probes written.
#[derive(Clone, Default)]
struct FakeCanary {
    heard: bool,
    probes: Arc<std::sync::atomic::AtomicUsize>,
    pending: Arc<std::sync::atomic::AtomicBool>,
}

impl crate::watcher::starvation::Canary for FakeCanary {
    fn probe(&self) -> std::io::Result<()> {
        self.probes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if self.heard {
            self.pending.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    fn take_heard(&self) -> bool {
        self.pending.swap(false, std::sync::atomic::Ordering::Relaxed)
    }
}

impl FakeCanary {
    fn probes(&self) -> usize {
        self.probes.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// One python project, its walked index and a silent watcher, consumed by
/// `watch_and_route_once` with the canary-gated watchdog on a fake clock.
struct Starving {
    _project: tempfile::TempDir,
    _plugins: tempfile::TempDir,
    plugin_dir: PathBuf,
    registry: PluginRegistry,
    root: PathBuf,
    conn: IndexStore,
    watcher: ProjectWatcher,
    debouncer: Debouncer,
    rescans: Rescans,
    clock: FakeClock,
    canary: FakeCanary,
}

impl Starving {
    /// `files` indexed and fresh; the canary heard after each probe or never.
    /// While `inject` is set, every read of the watchdog's clock queues an
    /// ignored path on the watcher's channel: a signal that arrives inside
    /// an iteration, after `next_change` returned.
    fn new(files: &[&str], heard: bool, inject: Option<Arc<std::sync::atomic::AtomicBool>>) -> Self {
        let (project, plugins, dirs, registry) = registry_over(&["python"]);
        let root = project.path().canonicalize().unwrap();
        let conn = walked_index(project.path());
        for file_path in files {
            indexed_file(&root, &conn, file_path);
        }
        let watcher = ProjectWatcher::injected_only(&root);
        let clock = FakeClock::new();
        let canary = FakeCanary { heard, ..FakeCanary::default() };
        let read_clock: super::watch_loop::Clock = {
            let clock = clock.clone();
            let tx = watcher.test_sender();
            let ignored = root.join(".git/objects/ab/cdef");
            Box::new(move || {
                if inject.as_ref().is_some_and(|inject| inject.load(std::sync::atomic::Ordering::Relaxed)) {
                    let _ = tx.send(crate::watcher::WatchSignal::Path(ignored.clone()));
                }
                clock.now()
            })
        };
        let rescans = Rescans::with_watchdog_clock(
            crate::watcher::starvation::StarvationWatchdog::new(),
            Some(Box::new(canary.clone())),
            read_clock,
        );
        Self {
            _project: project,
            _plugins: plugins,
            plugin_dir: dirs[0].clone(),
            registry,
            root,
            conn,
            watcher,
            // No path event ever settles: only a sweep can reach the index.
            debouncer: Debouncer::new(SWALLOWING_WINDOW),
            rescans,
            clock,
            canary,
        }
    }

    /// Advances the clock by `secs`, then runs one iteration.
    fn step(&mut self, secs: u64) {
        self.clock.advance(Duration::from_secs(secs));
        watch_and_route_once(
            &self.watcher,
            &mut self.debouncer,
            &mut self.rescans,
            &self.root,
            &self.conn,
            &self.registry,
        );
    }

    /// One iteration at the current time, then `count` more `secs` apart.
    fn run(&mut self, count: usize, secs: u64) {
        self.step(0);
        for _ in 0..count {
            self.step(secs);
        }
    }

    fn requested(&self, file_path: &str) -> bool {
        requested(&self.plugin_dir, file_path)
    }

    fn requests(&self) -> Vec<String> {
        test_plugin::file_changed_requests(&self.plugin_dir)
    }

    fn has_baseline(&self, file_path: &str) -> bool {
        self.conn.with(|c| crate::ingest::staleness::has_indexed_baseline(c, file_path)).unwrap()
    }

    fn ignored_path(&self) -> PathBuf {
        let ignored = self.root.join(".git/objects/ab/cdef");
        assert!(self.watcher.is_ignored(&ignored), "the fixture path must be ignored");
        ignored
    }
}

/// B1: the stream starved (no signal, the canary never heard) for 20 s: an
/// edit made with no event reaching the daemon is reindexed by a sweep, and
/// only that file reaches the plugin.
///
/// Control: drop the `watch_for_starvation` call in `watch_and_route_once` -
/// the edit is never reindexed.
#[test]
fn a_starved_stream_is_swept_and_only_the_edited_file_is_reindexed() {
    let mut starving = Starving::new(&["a.python-src", "untouched.python-src"], false, None);
    edit(&starving.root, "a.python-src");

    starving.run(20, 1);

    assert_eq!(starving.requests(), vec!["a.python-src".to_string()], "only the edited file is reparsed");
    assert!(!is_stale(&starving.conn, &starving.root, "a.python-src"), "the index holds the file as on disk");
    assert!(starving.canary.probes() >= 1, "the sweep came after an unheard probe");
}

/// B2: a quiet but healthy stream (the canary heard after every probe) is
/// never swept, however long it stays quiet: an edit made with no event is
/// not reindexed. A probe was written.
///
/// Control: in `decide_at`, ignore `canary_heard` - the probe goes overdue
/// and a sweep reindexes the edit.
#[test]
fn a_quiet_stream_that_hears_its_canary_is_never_swept() {
    let mut starving = Starving::new(&["a.python-src"], true, None);
    edit(&starving.root, "a.python-src");

    starving.run(30, 2);

    assert!(starving.canary.probes() >= 1, "a probe was written once the stream was quiet");
    assert!(starving.requests().is_empty(), "no sweep: {:?}", starving.requests());
    assert!(is_stale(&starving.conn, &starving.root, "a.python-src"));
}

/// B3, the guarantee: while the stream delivers signals (an ignored path
/// every 2 s) nothing is probed or swept, though the canary is never heard,
/// for 60 s.
///
/// Control: drop the `quiet < quiet_before_probe` return in `decide_at` -
/// probes are written while signals arrive.
#[test]
fn no_probe_and_no_sweep_while_the_stream_delivers_signals() {
    let mut starving = Starving::new(&["a.python-src"], false, None);
    edit(&starving.root, "a.python-src");
    let ignored = starving.ignored_path();

    starving.step(0);
    for _ in 0..30 {
        starving.watcher.inject_path(&ignored);
        starving.step(2);
    }

    assert_eq!(starving.canary.probes(), 0, "no probe while signals arrive");
    assert!(starving.requests().is_empty(), "no sweep while signals arrive: {:?}", starving.requests());
    assert!(is_stale(&starving.conn, &starving.root, "a.python-src"));
}

/// No sweep while a signal is queued: one that arrives inside the
/// iteration in which a sweep is due (after `next_change` returned) counts
/// as a delivering stream. Once the stream is quiet again, the sweep comes.
///
/// Control: drop the `has_pending_signal` check in `watch_for_starvation` -
/// the iteration at 10 s sweeps and reindexes the edit.
#[test]
fn no_sweep_while_a_signal_waits_in_the_channel() {
    let inject = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut starving = Starving::new(&["a.python-src"], false, Some(Arc::clone(&inject)));
    edit(&starving.root, "a.python-src");

    starving.step(0);
    starving.step(5);
    assert_eq!(starving.canary.probes(), 1, "the probe whose deadline is 10 s");
    inject.store(true, std::sync::atomic::Ordering::Relaxed);
    starving.step(5);
    inject.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(starving.requests().is_empty(), "a sweep with a signal queued: {:?}", starving.requests());

    starving.run(20, 1);
    assert!(starving.requested("a.python-src"), "the sweep comes once the stream is quiet again");
}

/// B5: a file deleted and one created while the stream starves are retired
/// and indexed by a sweep; an untouched file is not reparsed.
///
/// Control: skip the walk's `created` files for `ReconcileScope::Starved`
/// in `reconcile_counted` - the created file is never indexed.
#[test]
fn a_file_created_and_one_deleted_while_starved_are_reconciled_by_a_sweep() {
    let mut starving = Starving::new(&["gone.python-src", "kept.python-src"], false, None);
    fs::remove_file(starving.root.join("gone.python-src")).unwrap();
    fs::write(starving.root.join("new.python-src"), "v0").unwrap();

    starving.run(20, 1);

    assert!(starving.requested("gone.python-src"), "the deletion is routed: {:?}", starving.requests());
    assert!(starving.requested("new.python-src"), "the creation is routed: {:?}", starving.requests());
    assert!(!starving.requested("kept.python-src"), "an untouched file is not reparsed");
    assert!(!starving.has_baseline("gone.python-src"), "the deleted file is retired from the index");
    assert!(starving.has_baseline("new.python-src"), "the created file is indexed");
}

/// A canary probe never reaches the consumer as a signal: the OS callback's
/// routing (`forward_or_hear`) only marks the canary heard, so no signal the
/// watcher receives names a canary path, the watcher clock (the MCP calls'
/// quiet hint) is never stamped by a probe, and nothing is routed. A mixed
/// event's project path still stamps the clock, so the clock assertion is
/// live.
///
/// The probe's event is fed through `forward_or_hear` into a watcher whose
/// OS watch is stopped: the claim is the filtering and the clock, and OS
/// delivery is not part of it. Delivery of a real probe is covered by the
/// watcher's `a_real_canary_probe_is_heard_and_never_delivered_as_a_change`.
///
/// Control: in `forward_or_hear`, set `heard` but forward the event
/// unfiltered - the probe's path is among the signals received.
#[test]
fn a_canary_probe_never_stamps_the_watcher_clock() {
    let (project, _plugins, dirs, registry) = registry_over(&["python"]);
    let conn = test_plugin::empty_index();
    let root = project.path().canonicalize().unwrap();
    let state = tempfile::tempdir().unwrap();
    let canary_dir = state.path().canonicalize().unwrap();
    let heard = std::sync::atomic::AtomicBool::new(false);
    let watcher = ProjectWatcher::injected_only(&root);
    let tx = watcher.test_sender();
    let mut debouncer = Debouncer::new(DEBOUNCE_WINDOW);
    let mut rescans = Rescans::new();
    let probe = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
        .add_path(canary_dir.join("probe"));

    crate::watcher::forward_or_hear(probe, &root, Some((&canary_dir, &heard)), &tx);
    for _ in 0..3 {
        watch_and_route_once(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);
    }

    assert!(heard.load(std::sync::atomic::Ordering::Relaxed), "the probe must be heard");
    let seen = watcher.take_seen_signals();
    assert!(seen.is_empty(), "a canary event reached the consumer as a signal: {seen:?}");
    assert_eq!(
        registry.watcher_clock().quiet_for_at(std::time::Instant::now()),
        None,
        "a canary probe must not stamp the watcher clock"
    );
    assert!(test_plugin::file_changed_requests(&dirs[0]).is_empty(), "nothing is routed");

    let mixed = notify::Event::new(notify::EventKind::Create(notify::event::CreateKind::File))
        .add_path(canary_dir.join("probe"))
        .add_path(root.join("notes.txt"));
    crate::watcher::forward_or_hear(mixed, &root, Some((&canary_dir, &heard)), &tx);
    watch_and_route_once(&watcher, &mut debouncer, &mut rescans, &root, &conn, &registry);
    assert!(
        registry.watcher_clock().quiet_for_at(std::time::Instant::now()).is_some(),
        "a project path in the same event stamps the clock"
    );
}
