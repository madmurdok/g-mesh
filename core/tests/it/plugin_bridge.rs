//! End-to-end coverage for the daemon<->plugin wiring: starting the real
//! `g-mesh daemon` binary must spawn the real JS/TS plugin (not a stub),
//! complete its handshake, and - when a fixture file changes under the
//! watched project root - route that change to the plugin and commit its
//! diff response to the project's SQLite index.
//!
//! Requires the TypeScript plugin binary, which `cargo build --workspace`
//! builds. The daemon discovers that plugin and no other
//! (`common::real_plugin_root`).

use std::fs;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::storage::connection::project_dir;
use rusqlite::Connection;

use crate::common;

use crate::common::Lifeline;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

struct Project {
    dir: tempfile::TempDir,
    plugins: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("failed to create a temp project root"),
            plugins: common::real_plugin_root(&["typescript"]),
        }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn plugins(&self) -> &Path {
        self.plugins.path()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if let Ok(state) = project_dir(self.root()) {
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

fn spawn_daemon(project: &Project) -> Child {
    Command::new(BIN)
        .lifeline()
        .arg("daemon")
        .arg("--project-root")
        .arg(project.root())
        .env(g_mesh::testkit::plugin_manifest::PLUGIN_ROOTS_OVERRIDE_ENV, project.plugins())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn the daemon")
}

/// GM-301: see `common::wait_for`'s doc comment for why this delegates
/// instead of polling against a file-local timeout constant. The old 20s
/// (versus `daemon_core.rs`'s 10s) was generous for paying for a Node process
/// start and a real tree-sitter parse on top of SQLite/socket setup - now
/// folded into the one shared, load-adaptive budget every file in this family
/// uses.
fn wait_for(what: &str, ready: impl FnMut() -> bool) {
    common::wait_for(what, common::startup_timeout(), ready);
}

/// How many nodes the index holds under a given name. `Ok(0)` for a database
/// that is not there yet or has no schema, because both are ordinary states
/// while a daemon is still starting.
fn nodes_named(db_path: &Path, name: &str) -> i64 {
    let Ok(conn) = Connection::open(db_path) else {
        return 0;
    };
    conn.query_row("SELECT COUNT(*) FROM nodes WHERE name = ?1", [name], |row| row.get(0)).unwrap_or(0)
}

/// An edit made after the cold-start walk has committed but before the daemon
/// reaches the watcher used to have no observer at all: it was dropped, and
/// stayed dropped until something touched the file again. Narrow - cold start
/// only - and still wide enough that one test caught it five times in a day on
/// a loaded runner, and wide enough to lose a real edit (GM-250).
///
/// Deterministic rather than lucky: `WALK_HOLD_FILE_ENV` holds the walk open
/// at exactly that point, since the hold sits after enumeration and linking
/// and immediately before `bulk_index::run` returns. Waiting for the walk's
/// own fixture to appear in the index proves enumeration is over, so the write
/// below lands inside the window every time rather than on a slow machine.
#[test]
fn an_edit_made_while_the_cold_start_walk_is_finishing_is_not_lost() {
    let project = Project::new();
    fs::write(project.root().join("seed.ts"), "export function seeded(): void {}\n")
        .expect("failed to write the seed file");

    let hold = project.root().join(".g-mesh-hold-the-walk");
    fs::write(&hold, b"").expect("failed to plant the walk-hold file");

    let mut daemon = Command::new(BIN)
        .lifeline()
        .arg("daemon")
        .arg("--project-root")
        .arg(project.root())
        .env(g_mesh::testkit::bulk_index::WALK_HOLD_FILE_ENV, &hold)
        .env(g_mesh::testkit::plugin_manifest::PLUGIN_ROOTS_OVERRIDE_ENV, project.plugins())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn the daemon");

    let db_path = project_dir(project.root()).unwrap().join("index.db");
    // GM-395 slice 2: the daemon walks - and registers its watcher - only once a tool call asks.
    common::trigger_activation(project.root());
    wait_for("the cold-start walk to commit its own fixture", || nodes_named(&db_path, "seeded") > 0);

    // Inside the window: the walk is finished but still held, so the daemon
    // has not reached anything downstream of it.
    fs::write(project.root().join("late.ts"), "export function late_arrival(): void {}\n")
        .expect("failed to write the late file");

    fs::remove_file(&hold).expect("failed to release the walk");

    wait_for("the edit made during the walk to reach the index", || {
        nodes_named(&db_path, "late_arrival") > 0
    });

    let _ = daemon.kill();
    let _ = daemon.wait();
}

#[test]
fn file_change_is_routed_through_the_real_js_ts_plugin_and_applied_to_storage() {
    let project = Project::new();
    let mut daemon = spawn_daemon(&project);

    // The daemon spawns and handshakes with the plugin *before* it writes
    // its pid file (see daemon::run) - if the plugin failed to start or its
    // handshake didn't check out, the daemon would have already exited with
    // an error and this pid file would never appear, so waiting on it also
    // proves the plugin came up cleanly.
    let pid_file = StateDir::of(project.root()).map(|sd| sd.pid_file()).unwrap();
    wait_for("the daemon (and its JS/TS plugin) to start", || pid_file.exists());
    // GM-395 slice 2: the daemon walks - and registers its watcher - only once a tool call asks.
    common::trigger_activation(project.root());

    let fixture = project.root().join("fixture.ts");
    fs::write(&fixture, "export function add(a: number, b: number): number {\n  return a + b;\n}\n")
        .expect("failed to write the fixture file");

    let db_path = project_dir(project.root()).unwrap().join("index.db");
    wait_for("the plugin's file-change diff to be committed to the SQLite index", || {
        let Ok(conn) = Connection::open(&db_path) else {
            return false;
        };
        conn.query_row("SELECT COUNT(*) FROM nodes WHERE name = 'add'", [], |row| row.get::<_, i64>(0))
            .map(|count| count > 0)
            .unwrap_or(false)
    });

    let conn = Connection::open(&db_path).unwrap();
    let (kind, file_path): (String, String) = conn
        .query_row("SELECT kind, filePath FROM nodes WHERE name = 'add'", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(kind, "Function", "the real tree-sitter extraction must classify `add` as a Function node");
    assert_eq!(
        file_path, "fixture.ts",
        "the node's filePath must be the project-relative path, not absolute"
    );

    let _ = daemon.kill();
    let _ = daemon.wait();
}

/// The other half of `symbol_links`'s
/// `two_reexport_branches_offering_one_name_leave_the_edge_unresolved`, with
/// nothing faked in between: a real barrel whose two `export *` branches both
/// offer `mutate`, a real plugin, a real `tsserver`, and the upgraded edge
/// read back out of the real index.
///
/// The structural pass cannot answer this one - all a name-matching walk sees
/// is two equally good candidates - so an edge whose `source` is `semantic`
/// (engine `ts-compiler`) and resolved here can only have come from the
/// checker, over the wire, through `apply_semantic_pass`.
#[test]
fn an_ambiguous_reexport_is_resolved_by_the_plugin_semantic_pass() {
    let project = Project::new();
    let mut daemon = spawn_daemon(&project);

    let pid_file = StateDir::of(project.root()).map(|sd| sd.pid_file()).unwrap();
    wait_for("the daemon (and its JS/TS plugin) to start", || pid_file.exists());
    // GM-395 slice 2: the daemon walks - and registers its watcher - only once a tool call asks.
    common::trigger_activation(project.root());

    let db_path = project_dir(project.root()).unwrap().join("index.db");
    let count = |sql: &str| -> i64 {
        Connection::open(&db_path).and_then(|conn| conn.query_row(sql, [], |row| row.get(0))).unwrap_or(0)
    };

    // The whole fixture is re-written until the index answers, rather than
    // written once. The watcher is registered a moment *after* the cold-start
    // walk and pass, and nothing marks the instant it starts, so a write can
    // land in that gap - where it is not missed-and-retried but missed
    // outright, leaving the test waiting on an event that is never coming (the
    // same race `semantic_pass_trigger.rs` documents). Re-writing costs
    // nothing once the watcher is up: unchanged content reparses to an empty
    // diff, and the first round that gets through ends the loop.
    //
    // The deadline is longer than the shared one: this wait also pays for a
    // `tsserver` child's startup and its first project load, which the
    // structural path never touches.
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut edits = 0;
    loop {
        edits += 1;
        fs::write(project.root().join("tsconfig.json"), "{ \"compilerOptions\": { \"strict\": true } }\n")
            .unwrap();
        fs::write(project.root().join("a.ts"), "export function mutate(): \"a\" {\n  return \"a\";\n}\n")
            .unwrap();
        fs::write(project.root().join("b.ts"), "export function mutate(): \"b\" {\n  return \"b\";\n}\n")
            .unwrap();
        fs::write(project.root().join("index.ts"), "export * from \"./a\";\nexport * from \"./b\";\n")
            .unwrap();
        // The importer last, and with a changing tail so every round is a real
        // edit: an unchanged `caller.ts` is a reparse the plugin short-circuits.
        fs::write(
            project.root().join("caller.ts"),
            format!(
                "import {{ mutate }} from \"./index\";\n\n\
                 export function run(): void {{\n  mutate();\n}}\n\
                 // edit {edits}\n"
            ),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(250));

        if count("SELECT COUNT(*) FROM edges WHERE kind = 'CALLS' AND source = 'semantic' AND resolved = 1")
            > 0
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the semantic pass did not resolve the call through the ambiguous barrel after {edits} edit(s)"
        );
    }

    let conn = Connection::open(&db_path).unwrap();
    // Both branches really are in the index, so the edge above was chosen
    // between two candidates rather than defaulted to the only one there was.
    let branches: i64 = conn
        .query_row("SELECT COUNT(*) FROM nodes WHERE name = 'mutate' AND kind = 'Function'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(branches, 2, "both `export *` branches must be indexed for this to be ambiguous at all");
    let target: String = conn
        .query_row(
            "SELECT n.filePath FROM edges e JOIN nodes n ON n.id = e.toId \
             WHERE e.kind = 'CALLS' AND e.source = 'semantic'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    // `export * from "./a"` is written first, and that is the branch the
    // compiler hands a consumer - the second one is a TS2308 ambiguity against
    // the barrel, not against the import.
    assert_eq!(target, "a.ts", "the call must land on the branch TypeScript itself resolves to");

    let _ = daemon.kill();
    let _ = daemon.wait();
}
