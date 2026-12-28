//! Files changed while no daemon ran - a worktree switched to another branch,
//! an edit made with g-mesh stopped - are reconciled with the index when the
//! next daemon starts (`PluginRegistry::reconcile_since_index`,
//! docs/design/GM-524-worktree-daemon-lifecycle.md, D4).
//!
//! The whole stack - shim, daemon, a toy-language fake plugin (`.fk`) - over
//! a temp project, started, stopped with `g-mesh stop`, changed on disk, and
//! started again. The daemon's "reconciled N files" log line (one per start) is the
//! completion signal and carries the counts; the index file is then polled for
//! what the graph must show. No tool call touches a changed file after the
//! restart, so nothing but the reconcile can have brought it up to date.
//!
//! A second fake plugin (`.zd`, excluding nothing) is installed beside the
//! `.fk` one (which excludes `dist/` and `node_modules/`) only so that `dist/`
//! is walked at all: a `.fk` file there is then kept out by the per-language
//! filter alone.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::storage::connection::project_dir;
use rmcp::model::CallToolRequestParams;
use rmcp::service::RunningService;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt};
use rusqlite::{Connection, OpenFlags};

use crate::common;

use crate::common::Lifeline;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

/// A hang guard for one start's reconcile and the reindex it triggers, well
/// above a reindex of a handful of files on a loaded machine.
const RECONCILE_DEADLINE: Duration = Duration::from_secs(180);

/// The counts of one start's "reconciled N files" line.
#[derive(Debug, PartialEq, Eq)]
struct Reconciled {
    deleted: usize,
    created: usize,
    reindexed: usize,
}

struct Harness {
    project: tempfile::TempDir,
    /// Outside the project, so nothing written here reaches the walk: one
    /// daemon log per start.
    aux: tempfile::TempDir,
    plugins: common::FakePlugins,
    starts: usize,
}

impl Harness {
    fn new() -> Self {
        let plugins = common::FakePlugins::new();
        // Semantic-pass capable: every start waits for its pass to complete.
        let fake = g_mesh::test_plugin::install_toy_semantic_pass_capable(plugins.root(), "fake", ".fk");
        exclude_dirs(&fake, &["node_modules", "dist"]);
        // Every test deletes `src/deleted.fk` (declaring `goner`) while no
        // daemon runs; the plugin's answer for it is scripted as a plugin
        // answers a gone file, a delete of every row it sent (the toy answers
        // a missing file as an empty one, keeping its `File` node). Written
        // before any start: a changed plugin directory reads as a rebuild.
        let (file, function) = ("src/deleted.fk#file", "src/deleted.fk#fn:goner");
        let gone = serde_json::json!({
            "upsertNodes": [], "deleteNodeIds": [file, function], "upsertEdges": [],
            "deleteEdgeIds": [format!("{file} -DEFINES-> {function}"), format!("{file} -EXPORTS-> {function}")],
        });
        g_mesh::test_plugin::set_file_changed_answers(&fake, "src/deleted.fk", &[&gone.to_string()]);
        // `src/edited.fk` is first asked for by a new process, whose answer is
        // the whole file (`complete`), as a plugin with no baseline for it
        // sends it; the toy's first answer upserts without saying so.
        let (file, function) = ("src/edited.fk#file", "src/edited.fk#fn:newName");
        let node = |id: &str, kind: &str, name: &str| {
            serde_json::json!({
                "id": id, "kind": kind, "name": name, "qualifiedName": name, "filePath": "src/edited.fk",
                "visibility": "public", "language": "fake",
                "range": { "start": { "line": 0, "col": 0 }, "end": { "line": 0, "col": 10 } },
            })
        };
        let edge = |kind: &str| {
            serde_json::json!({
                "id": format!("{file} -{kind}-> {function}"), "fromId": file, "toId": function, "kind": kind,
                "source": "syntactic", "engine": "fake-parser", "resolved": true,
            })
        };
        let edited = serde_json::json!({
            "upsertNodes": [node(file, "File", "edited.fk"), node(function, "Function", "newName")],
            "deleteNodeIds": [], "upsertEdges": [edge("DEFINES"), edge("EXPORTS")], "deleteEdgeIds": [],
            "complete": true,
        });
        g_mesh::test_plugin::set_file_changed_answers(&fake, "src/edited.fk", &[&edited.to_string()]);
        plugins.toy("other", ".zd");
        Self { project: tempfile::tempdir().unwrap(), aux: tempfile::tempdir().unwrap(), plugins, starts: 0 }
    }

    fn root(&self) -> &Path {
        self.project.path()
    }

    fn log(&self, start: usize) -> PathBuf {
        self.aux.path().join(format!("daemon-{start}.log"))
    }

    /// Writes `relative`. Before the first start its mtime is set an hour
    /// back: the walk records no baseline for a file modified just before it
    /// (it cannot tell such a file from one still being written), and a real
    /// project's files are older than its walk.
    fn write(&self, relative: &str, contents: &str) {
        let path = self.root().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        if self.starts == 0 {
            let an_hour_ago = SystemTime::now() - Duration::from_secs(3600);
            fs::File::options().write(true).open(&path).unwrap().set_modified(an_hour_ago).unwrap();
        }
    }

    /// Starts a daemon through a shim, logging to a file of this start's own,
    /// and waits until the index is complete and answering.
    async fn start(&mut self) -> RunningService<RoleClient, ()> {
        let client = self.connect().await;
        let root = self.root().to_path_buf();
        tokio::task::spawn_blocking(move || common::wait_until_indexed(&root)).await.unwrap();
        // A start whose predecessor stopped before its semantic pass finished
        // retries that pass before the reconcile runs; every start here waits
        // for it, so the next start owes nothing but the reconcile.
        self.await_index("the semantic pass to complete", Index::semantic_pass_completed).await;
        client
    }

    /// Starts a daemon through a shim, logging to a file of this start's own,
    /// and returns once the session is up - with no tool call, and without
    /// `common::wait_until_indexed`, which sends one whenever its first read
    /// of the walk marker fails.
    async fn connect(&mut self) -> RunningService<RoleClient, ()> {
        self.starts += 1;
        let root = self.root().to_path_buf();
        let log = self.log(self.starts);
        let (plugins_key, plugins) = (self.plugins.env().0, self.plugins.env().1.to_path_buf());
        let transport = TokioChildProcess::new(tokio::process::Command::new(BIN).configure(|cmd| {
            cmd.lifeline();
            cmd.kill_on_drop(true)
                .arg("mcp-shim")
                .current_dir(&root)
                .env_remove(g_mesh::testkit::shim::PROJECT_DIR_ENV)
                .env(g_mesh::testkit::shim::DAEMON_LOG_ENV, &log)
                .env(plugins_key, &plugins)
                .env(g_mesh::testkit::embedding::model::MODEL_DIR_ENV, "/nonexistent-g-mesh-test-model-dir");
        }))
        .expect("failed to spawn the shim");
        ().serve(transport).await.expect("the shim must reach the daemon")
    }

    /// Clears `meta.semanticPassAt` with no daemon running: the state a daemon
    /// stopped after its walk but before its semantic pass completed leaves
    /// behind (`bulkIndexedAt` set, `semanticPassAt` unset).
    fn forget_semantic_pass(&self) {
        let path = project_dir(self.root()).unwrap().join("index.db");
        let conn = Connection::open(path).unwrap();
        conn.execute("UPDATE meta SET semanticPassAt = NULL WHERE id = 1", []).unwrap();
        assert!(!g_mesh::testkit::storage::schema::semantic_pass_completed(&conn).unwrap());
    }

    /// This start's daemon log so far.
    fn log_text(&self) -> String {
        fs::read_to_string(self.log(self.starts)).unwrap_or_default()
    }

    /// Ends the session, then the daemon and its plugins, the way a user
    /// would; `stop` returns once they are gone.
    async fn stop(&self, client: RunningService<RoleClient, ()>) {
        client.cancel().await.expect("failed to shut the client down");
        let output = Command::new(BIN).arg("stop").current_dir(self.root()).output().unwrap();
        assert!(output.status.success(), "`g-mesh stop` failed: {}", String::from_utf8_lossy(&output.stderr));
    }

    /// This start's "reconciled" line, parsed, waiting up to
    /// [`RECONCILE_DEADLINE`] for it.
    async fn reconciled(&self) -> Reconciled {
        let log = self.log(self.starts);
        let deadline = Instant::now() + RECONCILE_DEADLINE;
        loop {
            let text = fs::read_to_string(&log).unwrap_or_default();
            if let Some(line) = text.lines().find(|line| line.contains("files with the disk in")) {
                return parse_reconciled(line);
            }
            assert!(
                Instant::now() < deadline,
                "no reconcile line within {RECONCILE_DEADLINE:?}; daemon log:\n{text}",
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Polls the index file until `ready` holds for it.
    async fn await_index(&self, what: &str, mut ready: impl FnMut(&Index) -> bool) {
        let deadline = Instant::now() + RECONCILE_DEADLINE;
        loop {
            if let Some(index) = Index::open(self.root()) {
                if ready(&index) {
                    return;
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out after {RECONCILE_DEADLINE:?} waiting for {what}; daemon log:\n{}",
                fs::read_to_string(self.log(self.starts)).unwrap_or_default()
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Ok(state) = project_dir(self.root()) {
            for (_, path) in StateDir::at(&state).plugin_pid_files() {
                common::kill_pid_file(&path);
            }
            common::kill_pid_file(&StateDir::at(&state).pid_file());
            let _ = fs::remove_dir_all(&state);
        }
    }
}

/// `... reconciled N files with the disk in M ms: D deleted, C created, R reindexed`.
fn parse_reconciled(line: &str) -> Reconciled {
    let counts = line.rsplit_once(": ").map(|(_, counts)| counts).unwrap_or_else(|| panic!("{line}"));
    let count = |label: &str| -> usize {
        counts
            .split(", ")
            .find_map(|part| part.strip_suffix(label))
            .and_then(|number| number.trim().parse().ok())
            .unwrap_or_else(|| panic!("no `{label}` count in: {line}"))
    };
    Reconciled { deleted: count(" deleted"), created: count(" created"), reindexed: count(" reindexed") }
}

/// A read-only view of the daemon's index file.
struct Index(Connection);

impl Index {
    fn open(root: &Path) -> Option<Self> {
        let path = project_dir(root).ok()?.join("index.db");
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok().map(Self)
    }

    fn semantic_pass_completed(&self) -> bool {
        g_mesh::testkit::storage::schema::semantic_pass_completed(&self.0).unwrap_or(false)
    }

    /// Paths of every `File` node. A failed read (a swap in flight) reads as
    /// empty, and the poll retries.
    fn files(&self) -> Vec<String> {
        self.strings("SELECT filePath FROM nodes WHERE kind = 'File' ORDER BY 1", [])
    }

    /// Files declaring a function named `name`.
    fn defined_in(&self, name: &str) -> Vec<String> {
        self.strings("SELECT filePath FROM nodes WHERE name = ?1 AND kind = 'Function' ORDER BY 1", [name])
    }

    fn baseline_mtime_millis(&self, file_path: &str) -> Option<i64> {
        self.0
            .query_row("SELECT mtimeMillis FROM indexed_files WHERE filePath = ?1", [file_path], |row| {
                row.get(0)
            })
            .ok()
    }

    fn strings<P: rusqlite::Params>(&self, sql: &str, params: P) -> Vec<String> {
        let Ok(mut statement) = self.0.prepare(sql) else { return Vec::new() };
        statement
            .query_map(params, |row| row.get::<_, String>(0))
            .and_then(|rows| rows.collect::<Result<Vec<_>, _>>())
            .unwrap_or_default()
    }
}

fn function(name: &str) -> String {
    format!("fn {name}\n")
}

/// Adds `[plugin.workspace] exclude_dirs` to a fake plugin's manifest.
fn exclude_dirs(plugin_dir: &Path, dirs: &[&str]) {
    let manifest = plugin_dir.join("plugin.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    assert!(!text.contains("[plugin.workspace]"), "the toy manifest has no workspace table yet");
    let dirs = dirs.iter().map(|dir| format!("\"{dir}\"")).collect::<Vec<_>>().join(", ");
    fs::write(&manifest, format!("{text}\n[plugin.workspace]\nexclude_dirs = [{dirs}]\n")).unwrap();
}

fn mtime_millis(path: &Path) -> i64 {
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    modified.duration_since(UNIX_EPOCH).unwrap().as_millis() as i64
}

/// A file edited, one deleted, one created and one only touched while no
/// daemon ran: the next start reindexes the edited and created ones, drops
/// the deleted one, refreshes the touched one's baseline without reindexing
/// it, and leaves alone what is excluded (`dist/`, `node_modules/`). The start
/// after that has nothing left to do.
///
/// Controls (one per behaviour; see the slice's control list):
/// - skip `reconcile_since_index` in `spawn_watch_consumer`: no line, the
///   edit is not seen;
/// - drop the deleted loop: `0 deleted`, `goner` stays;
/// - drop the created chain (`announce_created` and `ensure_fresh` of
///   created files): `createdThing` never appears;
/// - drop the `indexing_language` filter on the walk: `2 created`
///   (`dist/excluded.fk` counted);
/// - route known files with `route_settled_path` instead of `ensure_fresh`:
///   the touched file's baseline keeps its old mtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changes_made_while_no_daemon_ran_are_reconciled_at_the_next_start() {
    let mut harness = Harness::new();
    harness.write("src/edited.fk", &function("oldName"));
    harness.write("src/deleted.fk", &function("goner"));
    harness.write("src/touched.fk", &function("touched"));
    let client = harness.start().await;
    harness
        .await_index("the first walk's graph", |index| {
            index.defined_in("oldName") == ["src/edited.fk"]
                && index.defined_in("goner") == ["src/deleted.fk"]
        })
        .await;
    harness.stop(client).await;

    harness.write("src/edited.fk", &function("newName"));
    fs::remove_file(harness.root().join("src/deleted.fk")).unwrap();
    harness.write("src/created.fk", &function("createdThing"));
    harness.write("dist/excluded.fk", &function("excludedThing"));
    harness.write("node_modules/pkg/index.fk", &function("nodeThing"));
    let touched = harness.root().join("src/touched.fk");
    let later = SystemTime::now() + Duration::from_secs(5);
    fs::File::options().write(true).open(&touched).unwrap().set_modified(later).unwrap();
    let touched_mtime = mtime_millis(&touched);

    let client = harness.start().await;
    assert_eq!(harness.reconciled().await, Reconciled { deleted: 1, created: 1, reindexed: 2 });
    harness
        .await_index("the offline changes in the graph", |index| {
            index.defined_in("newName") == ["src/edited.fk"]
                && index.defined_in("oldName").is_empty()
                && index.defined_in("goner").is_empty()
                && !index.files().contains(&"src/deleted.fk".to_string())
                && index.defined_in("createdThing") == ["src/created.fk"]
                && index
                    .baseline_mtime_millis("src/touched.fk")
                    .is_some_and(|at| (at - touched_mtime).abs() <= 1)
        })
        .await;
    let index = Index::open(harness.root()).unwrap();
    assert!(index.defined_in("excludedThing").is_empty(), "dist/ is excluded for the .fk language");
    assert!(index.defined_in("nodeThing").is_empty(), "node_modules/ is excluded");
    assert_eq!(index.defined_in("touched"), ["src/touched.fk"], "a touched file keeps its graph");
    drop(index);
    harness.stop(client).await;

    let client = harness.start().await;
    assert_eq!(
        harness.reconciled().await,
        Reconciled { deleted: 0, created: 0, reindexed: 0 },
        "the reconciled start wrote the baselines, so the next one has nothing to do"
    );
    harness.stop(client).await;
}

/// A start with nothing changed since the last one - the first after a
/// cold walk - reindexes nothing: the walk's baselines are what the reconcile
/// compares against.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unchanged_start_reindexes_nothing() {
    let mut harness = Harness::new();
    harness.write("src/a.fk", &function("alpha"));
    harness.write("src/b.fk", &function("beta"));
    let client = harness.start().await;
    harness.await_index("the first walk's graph", |index| index.defined_in("beta") == ["src/b.fk"]).await;
    harness.stop(client).await;

    let client = harness.start().await;
    assert_eq!(harness.reconciled().await, Reconciled { deleted: 0, created: 0, reindexed: 0 });
    harness.stop(client).await;
}

/// A walked project whose daemon stopped before its semantic pass completed
/// stays lazy at the next start (a session that never calls g-mesh
/// spends no CPU) - no retry, no watcher consumer, no reconcile - until the
/// first tool call that needs the index. That call's activation then retries
/// the pass, starts the consumer and, with it, reconciles what changed while
/// no daemon ran; edits made after it reach the index through the watcher.
///
/// The owed pass is produced by clearing `meta.semanticPassAt` while no
/// daemon runs, not by stopping a daemon mid-pass: that is the exact state an
/// interrupted pass leaves (`daemon::run`'s `needs_semantic_pass_retry`), and
/// a stop timed against a sub-second pass would race it.
///
/// The lazy half holds by construction, not by timing: the consumer is handed
/// to the activation thread (`pending_watcher`), which blocks on its trigger
/// channel, and the only sender is `IndexingStatus::request_activation`, whose
/// only production caller is `GMeshMcpServer::prepare`. A window with no tool
/// call can therefore only be too short to catch an eager regression, never
/// fail spuriously.
///
/// Control: in `ActivationCtx::activate` (daemon/activation.rs), call
/// `spawn_watch_consumer` with `reconcile` = `false` instead of `reconcile`:
/// no "reconciled" line after the call, the offline edit is never seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_that_owes_its_semantic_pass_reconciles_at_the_first_tool_call() {
    let mut harness = Harness::new();
    harness.write("src/stable.fk", &function("stable"));
    harness.write("src/edited.fk", &function("oldName"));
    harness.write("src/deleted.fk", &function("goner"));
    let client = harness.start().await;
    harness
        .await_index("the first walk's graph", |index| {
            index.defined_in("oldName") == ["src/edited.fk"]
                && index.defined_in("goner") == ["src/deleted.fk"]
        })
        .await;
    harness.stop(client).await;

    harness.forget_semantic_pass();
    harness.write("src/edited.fk", &function("newName"));
    fs::remove_file(harness.root().join("src/deleted.fk")).unwrap();
    harness.write("src/created.fk", &function("createdThing"));

    let client = harness.connect().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let log = harness.log_text();
    assert!(!log.contains("files with the disk in"), "reconciled before any tool call; daemon log:\n{log}");
    let index = Index::open(harness.root()).unwrap();
    assert!(!index.semantic_pass_completed(), "the owed pass ran before any tool call");
    assert_eq!(index.defined_in("oldName"), ["src/edited.fk"], "the index changed before any tool call");
    drop(index);

    // On a file no offline change touched, so only the reconcile can bring
    // the others up to date.
    let call =
        client.call_tool(CallToolRequestParams::new("get_file_outline").with_arguments(
            serde_json::json!({ "file_path": "src/stable.fk" }).as_object().cloned().unwrap(),
        ));
    tokio::time::timeout(RECONCILE_DEADLINE, call)
        .await
        .unwrap_or_else(|_| panic!("the first tool call hung; daemon log:\n{}", harness.log_text()))
        .expect("tools/call must return a result");

    assert_eq!(harness.reconciled().await, Reconciled { deleted: 1, created: 1, reindexed: 2 });
    harness
        .await_index("the offline changes in the graph", |index| {
            index.defined_in("newName") == ["src/edited.fk"]
                && index.defined_in("oldName").is_empty()
                && index.defined_in("goner").is_empty()
                && index.defined_in("createdThing") == ["src/created.fk"]
        })
        .await;
    harness.await_index("the owed semantic pass to complete", Index::semantic_pass_completed).await;

    harness.write("src/live.fk", &function("liveThing"));
    harness
        .await_index("a file created after the first call (the watcher consumer)", |index| {
            index.defined_in("liveThing") == ["src/live.fk"]
        })
        .await;
    harness.stop(client).await;
}
