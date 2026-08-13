//! Acceptance test for the daemon's debounced repo-map regeneration: a real
//! daemon, a real watcher, a real plugin reparse, and a real `AGENTS.md` on
//! disk.
//!
//! What the unit tests in `daemon::map_refresh` cannot cover, and this file
//! exists for, is the wiring: that a file *actually saved on disk* reaches
//! the refresher at all, that it does so only after the reparse it caused has
//! been committed, and that the config gates are read from the project's real
//! `config.toml` rather than from a struct a test built by hand.
//!
//! # What is asserted, and how
//!
//! Regenerations are counted off the daemon's own stderr rather than off
//! `AGENTS.md`'s mtime, because the two are deliberately not the same event:
//! a regeneration that renders text identical to what is already between the
//! markers writes nothing (that is the whole prefix-stability point of
//! constraint C2). Counting the log line therefore distinguishes "the ranking
//! pass ran and had nothing new to say" from "the ranking pass never ran",
//! which is exactly the distinction the acceptance criteria turn on.
//!
//! # Why the debounce window is set from the environment
//!
//! The criteria are *relations* - "one quiet window after a burst yields one
//! regeneration" - not statements about two seconds. `G_MESH_MAP_DEBOUNCE_MS`
//! shortens the window so the suite pays a few seconds instead of a few tens
//! of them, the same seam `bulk_index::WALK_DELAY_ENV` and
//! `shim::BOOTSTRAP_TIMEOUT_ENV` already provide for the same reason.
//!
//! # The one criterion that has no test here
//!
//! "No regeneration while the index is still building" is unreachable through
//! a real daemon: `daemon::run` registers the watcher *after* its cold-start
//! walk returns, so no change event - and therefore no debounce trigger - can
//! exist while `IndexingStatus::is_indexing()` is true. The guard is real and
//! load-bearing (nothing else stops a future reordering, or a re-armed
//! status, from rebuilding the map off a half-built graph), so it is asserted
//! where it can be: `daemon::map_refresh`'s
//! `nothing_is_regenerated_or_queued_while_the_index_is_still_building`,
//! which also pins the "and it is not queued up for later" half.
//!
//! Requires `plugins/typescript/dist/` to be up to date; `core/build.rs` runs
//! `npm run build` there whenever this crate is built.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use g_mesh::storage::connection::project_dir;

mod common;
use common::wait_until_indexed;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

/// Long enough that three warm incremental reparses (each a plugin round trip
/// over an already-running process) comfortably fit inside one window, short
/// enough that waiting out several windows costs the suite a few seconds. The
/// cold first reparse - which also spawns the plugin - is deliberately kept
/// out of every burst for this reason; see [`warm_up`].
const DEBOUNCE_MS: u64 = 1_500;
const DEBOUNCE: Duration = Duration::from_millis(DEBOUNCE_MS);

/// Deadline for "the daemon should have done this by now" waits. A deadlock
/// guard, not a timing assertion.
const TIMEOUT: Duration = Duration::from_secs(30);

/// The stderr line `daemon::map_refresh` emits once per ranking pass,
/// whatever that pass concluded.
const REGENERATED: &str = "repo map regenerated";

/// The header `map::render::render_text` always emits.
const MAP_HEADER: &str = "## Repo map (g-mesh";

/// `daemon::run`'s "the watch is up" line - see [`Project::spawn_daemon`] for
/// why every test here has to wait for it rather than for the index alone.
const WATCHING: &str = "watching";

const FILES: [(&str, &str); 3] = [
    (
        "src/index.ts",
        "import { connect } from \"./db/connection.js\";\n\nexport function start(): number {\n  return connect();\n}\n",
    ),
    ("src/db/connection.ts", "export function connect(): number {\n  return 1;\n}\n"),
    ("src/util.ts", "export function noop(): void {}\n"),
];

struct Project {
    dir: tempfile::TempDir,
    daemon: Option<Child>,
    stderr_path: PathBuf,
}

impl Project {
    /// A seeded project whose `config.toml` is written *before* any daemon
    /// exists, so the daemon reads it at startup exactly as a real user's
    /// would be read.
    fn new(map_config: &str) -> Self {
        let dir = tempfile::tempdir().expect("failed to create a temp project root");
        for (path, contents) in FILES {
            let full = dir.path().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(&full, contents).unwrap();
        }
        // `ensure_repo_map_block` only ever refreshes a block in place and
        // never creates `AGENTS.md` itself (`g-mesh init --agent` owns that),
        // so a project without one is a project with no map - which is a
        // documented behaviour, not this test's subject.
        std::fs::write(dir.path().join("AGENTS.md"), "# Project\n\nhand-written guidance\n").unwrap();

        let state = project_dir(dir.path()).expect("failed to resolve the state directory");
        std::fs::create_dir_all(&state).unwrap();
        std::fs::write(state.join("config.toml"), map_config).unwrap();

        let stderr_path = state.join("daemon-stderr.log");
        Self { dir, daemon: None, stderr_path }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn spawn_daemon(&mut self) {
        let stderr = std::fs::File::create(&self.stderr_path).unwrap();
        let child = Command::new(BIN)
            .arg("daemon")
            .arg("--project-root")
            .arg(self.root())
            .env("G_MESH_MAP_DEBOUNCE_MS", DEBOUNCE_MS.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .expect("failed to spawn the daemon");
        self.daemon = Some(child);
        wait_until_indexed(self.root());
        // `bulkIndexedAt` - which is all `wait_until_indexed` knows about -
        // is written well before the watcher exists: `daemon::run` marks the
        // walk done, then runs a whole-project semantic pass, and only then
        // registers the watch. A file saved in that gap produces no event at
        // all, because nothing is watching yet, and no amount of later
        // waiting can recover it. So every test here waits for the watcher
        // itself before it edits anything.
        self.wait_for("the daemon's watcher to be registered", || {
            self.stderr().contains(WATCHING)
        });
        // FSEvents attaches asynchronously behind `watch()`; a short settle
        // costs the suite nothing and keeps the very first edit from racing
        // the stream coming up.
        thread::sleep(Duration::from_millis(250));
    }

    fn stderr(&self) -> String {
        std::fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    fn edit(&self, relative_path: &str, contents: &str) {
        std::fs::write(self.root().join(relative_path), contents).unwrap();
    }

    fn agents_md(&self) -> String {
        std::fs::read_to_string(self.root().join("AGENTS.md")).unwrap()
    }

    /// How many ranking passes the daemon has run since it started.
    fn regenerations(&self) -> usize {
        self.stderr().lines().filter(|line| line.contains(REGENERATED)).count()
    }

    /// The first edit after a cold start also spawns the plugin and warms its
    /// type checker, which can take seconds - far longer than the debounce
    /// window. Getting that out of the way before any burst is what lets a
    /// burst actually *be* a burst, rather than three edits whose reparses
    /// happen to straddle several windows.
    ///
    /// Doubles as the acceptance criterion for a single change: one edit, one
    /// quiet window, exactly one regeneration.
    fn warm_up(&self) {
        self.edit("src/util.ts", "export function noop(): void {}\nexport const warm = 1;\n");
        self.wait_for("the first regeneration", || self.regenerations() >= 1);
        // Let the window pass again so nothing from the warm-up is still in
        // flight when the caller starts counting.
        thread::sleep(DEBOUNCE * 2);
    }

    /// Waits for `ready`, and on timeout fails with the daemon's own stderr
    /// attached - the difference between "the map never regenerated" and
    /// "the map failed to regenerate, and said why" is the whole diagnosis,
    /// and it is otherwise thrown away with the temp state directory.
    fn wait_for(&self, what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if ready() {
                return;
            }
            thread::sleep(Duration::from_millis(25));
        }
        panic!("timed out waiting for {what}\n--- daemon stderr ---\n{}", self.stderr());
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if let Some(child) = self.daemon.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(state) = project_dir(self.root()) {
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

/// The headline criterion, end to end: an edit, then a quiet window, then
/// exactly one regeneration - and the block lands in `AGENTS.md` without
/// disturbing what was already in the file.
#[test]
fn an_edit_followed_by_a_quiet_window_regenerates_the_map_exactly_once() {
    let mut project = Project::new("[map]\nenabled = true\n");
    project.spawn_daemon();

    // Counted rather than asserted to be zero: macOS FSEvents is entitled to
    // deliver a little startup noise for the directory the watcher just
    // attached to (`ProjectWatcher`'s own tests drain exactly that), and
    // whether it does is not what this test is about. What is asserted is the
    // criterion itself - that *this* edit costs exactly one ranking pass.
    let before = project.regenerations();
    project.edit("src/util.ts", "export function noop(): void {}\nexport const warm = 1;\n");

    project.wait_for("the repo-map block to appear in AGENTS.md", || {
        project.agents_md().contains(MAP_HEADER)
    });
    thread::sleep(DEBOUNCE * 2);
    assert_eq!(
        project.regenerations() - before,
        1,
        "one edit, one quiet window, one ranking pass"
    );

    let agents_md = project.agents_md();
    assert!(agents_md.contains("hand-written guidance"), "the block is marker-scoped");
    assert!(
        agents_md.contains("<!-- g-mesh:repo-map:begin -->"),
        "the block must be marker-delimited so it can be replaced in place"
    );
}

/// A burst of edits inside one window is one regeneration, not one per file -
/// the criterion C2 cares most about, since the alternative is a prompt
/// prefix that churns once per keystroke-flush.
#[test]
fn a_burst_of_edits_inside_one_window_regenerates_the_map_once() {
    let mut project = Project::new("[map]\nenabled = true\n");
    project.spawn_daemon();
    project.warm_up();

    let before = project.regenerations();
    project.edit("src/util.ts", "export function noop(): void {}\nexport const a = 1;\n");
    project.edit("src/db/connection.ts", "export function connect(): number {\n  return 2;\n}\n");
    project.edit(
        "src/index.ts",
        "import { connect } from \"./db/connection.js\";\n\nexport function start(): number {\n  return connect() + 1;\n}\n",
    );

    project.wait_for("the burst's regeneration", || project.regenerations() > before);
    thread::sleep(DEBOUNCE * 3);
    assert_eq!(
        project.regenerations() - before,
        1,
        "three edits inside one debounce window must coalesce into a single ranking pass"
    );
}

/// The other half of the same criterion: repeating the sequence with nothing
/// actually committed to the index behind it changes neither the staleness
/// marker nor the file.
///
/// A saved `.md` file is the honest way to express "a change event with no
/// index write": the watcher reports it, the registry finds no plugin that
/// claims the extension, and nothing reaches `apply_diff`. It is also exactly
/// what writing `AGENTS.md` itself looks like from the watcher's side, which
/// is why this case is not hypothetical - without it, every regeneration
/// would trigger the next one.
#[test]
fn a_quiet_window_with_no_index_write_behind_it_is_a_no_op() {
    let mut project = Project::new("[map]\nenabled = true\n");
    project.spawn_daemon();
    project.warm_up();

    let before = project.regenerations();
    let agents_md_before = project.agents_md();

    project.edit("NOTES.md", "nothing here is indexed\n");
    thread::sleep(DEBOUNCE * 3);

    assert_eq!(
        project.regenerations(),
        before,
        "a change event with no index write behind it must not cost a ranking pass"
    );
    assert_eq!(
        project.agents_md(),
        agents_md_before,
        "and must not rewrite the block - the prompt prefix has to stay byte-stable"
    );
}

/// `[map].enabled = false` is the shipping default. Nothing regenerates, and
/// no block is ever written.
#[test]
fn a_disabled_map_is_never_regenerated_by_the_daemon() {
    let mut project = Project::new("[map]\nenabled = false\n");
    project.spawn_daemon();

    project.edit("src/util.ts", "export function noop(): void {}\nexport const a = 1;\n");
    thread::sleep(DEBOUNCE * 3);

    assert_eq!(project.regenerations(), 0);
    assert!(!project.agents_md().contains(MAP_HEADER));
}

/// `[map].refresh = "manual"` is C2's escape hatch: the user has asked for a
/// byte-stable prompt across the whole session regardless of edits, so only
/// their own `g-mesh map --write` may move the block.
#[test]
fn manual_refresh_is_never_auto_regenerated_by_the_daemon() {
    let mut project = Project::new("[map]\nenabled = true\nrefresh = \"manual\"\n");
    project.spawn_daemon();

    project.edit("src/util.ts", "export function noop(): void {}\nexport const a = 1;\n");
    thread::sleep(DEBOUNCE * 3);

    assert_eq!(project.regenerations(), 0);
    assert!(!project.agents_md().contains(MAP_HEADER));
}
