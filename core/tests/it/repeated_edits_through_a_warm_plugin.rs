//! GM-293 (2.12.1), carried into 3.0.0 by GM-294: the second edit of a file
//! in one plugin process's lifetime has to reach the index.
//!
//! On 2.12.0 it did not (GM-292), and release-3.0.0 inherited the same bug
//! unchanged. Nothing in the suite noticed. `rusqlite`'s `bundled` feature
//! compiles SQLite with `SQLITE_DEFAULT_FOREIGN_KEYS=1`, so the daemon's
//! connection enforced the `edges -> nodes` foreign keys that every comment in
//! core described as off. The TS plugin reports any change to a symbol - a
//! longer body, a moved range, a new signature - as a delete plus an upsert of
//! the same id, while the edges into it that did not change (the file's
//! `DEFINES`, a caller's `CALLS` from another file) are not re-sent. The
//! plugin here is a toy-language fake: the in-file edits get exactly that
//! answer from its scripted `fileChanged` diffs ([`greet_answers`]); a renamed
//! or deleted symbol is the toy's own delete of a node another file's
//! semantic edge points at. The
//! delete tripped the foreign key, the whole diff rolled back, and
//! `PluginProcess::apply_file_change` then "replayed" the file against a
//! plugin whose cache already held the new text: an empty diff, reported as
//! success. The answer stayed stale, without an error, and the query-time
//! staleness check then stamped that stale graph fresh.
//!
//! The first edit after a plugin starts always worked - the plugin has no
//! cached state, so it sends the whole file as upserts and deletes nothing -
//! and no earlier test edited an existing declaration a second time through
//! the same plugin (the retry loops elsewhere only rewrite a trailing
//! comment, which changes no symbol). Every test here therefore makes an edit
//! *through a warm plugin cache*, and makes it twice.
//!
//! Two layers, deliberately:
//!
//!  - [`PluginProcess`] driven directly over the production connection
//!    (`storage::connection::open`, not an in-memory database with pragmas of
//!    the test's choosing) - deterministic about exactly which request
//!    carries which edit, which is what the cross-file delete/rename case
//!    needs. The semantic gate is left exactly as the daemon leaves it for an
//!    unsuspended language, so the per-file `semanticPass` that follows each
//!    reparse commits through the same connection too.
//!  - The whole stack - shim, daemon, watcher, plugin, MCP - answering
//!    `get_file_outline`, because "the MCP answer is stale" is the symptom a
//!    user actually saw, and the layer where the failure used to be
//!    swallowed.
//!
//! Requires the fake plugin binary, which `cargo build --workspace` builds.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use g_mesh::testkit::daemon::PluginProcess;
use g_mesh::testkit::embedding::EmbeddingPipeline;
use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::storage::connection::{self, project_dir};
use g_mesh::testkit::storage::index_store::IndexStore;
use g_mesh::testkit::storage::schema;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::ServiceExt;
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::process::Command;

use crate::common;

use crate::common::wait_until_indexed;
use crate::common::Lifeline;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");

/// The fake plugin's language.
const LANGUAGE: &str = "fake";

/// A temp project root whose state directory (and anything still running
/// against it) is torn down with it, and the plugin root it is indexed with.
struct Project {
    dir: tempfile::TempDir,
    plugins: common::FakePlugins,
    plugin_dir: PathBuf,
}

impl Project {
    fn new() -> Self {
        let plugins = common::FakePlugins::new();
        let plugin_dir =
            g_mesh::testkit::test_plugin::install_toy_semantic_pass_capable(plugins.root(), LANGUAGE, ".fk");
        Self { dir: tempfile::tempdir().expect("failed to create a temp project root"), plugins, plugin_dir }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, relative: &str, contents: &str) {
        let path = self.root().join(relative);
        fs::create_dir_all(path.parent().unwrap()).expect("failed to create a fixture directory");
        fs::write(&path, contents).expect("failed to write a fixture file");
    }

    fn index_path(&self) -> PathBuf {
        project_dir(self.root()).expect("failed to resolve the state directory").join("index.db")
    }

    /// Kills the daemon and its plugin, if this project has them - only ever
    /// the processes this test's own state directory names: the daemon's pid
    /// file and the registry's per-language one for the fake plugin.
    fn stop(&self) {
        let pid_files: Vec<PathBuf> = [
            StateDir::of(self.root()).map(|sd| sd.pid_file()),
            StateDir::of(self.root()).map(|sd| sd.plugin_pid_file(LANGUAGE)),
        ]
        .into_iter()
        .flatten()
        .collect();
        for path in pid_files {
            common::kill_pid_file(&path);
        }
        if let Ok(endpoint) =
            StateDir::of(self.root()).and_then(|sd| g_mesh::testkit::control::lock::endpoint(&sd))
        {
            endpoint.clear_stale();
        }
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.stop();
        if let Ok(state) = project_dir(self.root()) {
            let _ = fs::remove_dir_all(&state);
        }
    }
}

/// `(startLine, endLine)` of every node named `name` in `file_path`.
fn ranges_of(conn: &Connection, file_path: &str, name: &str) -> Vec<(i64, i64)> {
    let mut stmt = conn
        .prepare("SELECT startLine, endLine FROM nodes WHERE filePath = ?1 AND name = ?2 ORDER BY startLine")
        .unwrap();
    stmt.query_map([file_path, name], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// Rows in each node-keyed child table whose node is gone. With foreign keys
/// off nothing cascades, so every one of these has to be deleted by hand
/// wherever a node is - and an orphan is inherited by the next node given
/// that id.
fn orphans(conn: &Connection) -> Vec<(&'static str, i64)> {
    ["declarations", "vectors", "placeholder_targets", "containers"]
        .into_iter()
        .map(|table| {
            let count = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE nodeId NOT IN (SELECT id FROM nodes)"),
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            (table, count)
        })
        .filter(|(_, count)| *count > 0)
        .collect()
}

// --- PluginProcess over the production connection --------------------------

const LIB: &str = "lib.fk";

const GREET: &str = "fn greet\n";

/// [`GREET`] grown: `greet`'s own range changes, so the plugin reports it as
/// a delete plus an upsert - while the file's `DEFINES` edge into it, whose id
/// has no position in it, is not re-sent.
const GREET_GROWN: &str = "fn greet\n\n";

/// [`GREET_GROWN`] with three lines above it and a new function after it:
/// every range in the file moves, and something new has to appear.
const GREET_SHIFTED_WITH_FAREWELL: &str = "// one\n// two\n// three\nfn greet\n\nfn farewell\n";

/// The plugin's three answers for `file_path` holding [`GREET`],
/// [`GREET_GROWN`] and [`GREET_SHIFTED_WITH_FAREWELL`] in turn, as a plugin
/// that sends a changed symbol as a delete plus an upsert answers them:
/// `greet` on lines 0-2, then 0-4 (the body grew by two lines), then 3-7
/// beside a new `farewell` on 9-11. Only the first answer carries the file's
/// `DEFINES` edge into `greet`.
fn greet_answers(file_path: &str) -> [String; 3] {
    let file = format!("{file_path}#file");
    let function = |name: &str, start: u32, end: u32| {
        json!({
            "id": format!("{file_path}#fn:{name}"), "kind": "Function", "name": name, "qualifiedName": name,
            "filePath": file_path, "visibility": "public", "language": LANGUAGE,
            "range": { "start": { "line": start, "col": 0 }, "end": { "line": end, "col": 1 } },
        })
    };
    let defines = |name: &str| {
        let to = format!("{file_path}#fn:{name}");
        json!({
            "id": format!("{file} -DEFINES-> {to}"), "fromId": file, "toId": to, "kind": "DEFINES",
            "source": "syntactic", "engine": "fake-parser", "resolved": true,
        })
    };
    let file_node = json!({
        "id": file, "kind": "File", "name": file_path.rsplit('/').next().unwrap(), "qualifiedName": file_path,
        "filePath": file_path, "visibility": "file", "language": LANGUAGE,
        "range": { "start": { "line": 0, "col": 0 }, "end": { "line": 12, "col": 0 } },
    });
    let greet = format!("{file_path}#fn:greet");
    let diff = |upsert_nodes: Value, delete_node_ids: Value, upsert_edges: Value| {
        json!({
            "upsertNodes": upsert_nodes, "deleteNodeIds": delete_node_ids,
            "upsertEdges": upsert_edges, "deleteEdgeIds": [],
        })
        .to_string()
    };
    [
        diff(json!([file_node, function("greet", 0, 2)]), json!([]), json!([defines("greet")])),
        diff(json!([function("greet", 0, 4)]), json!([greet]), json!([])),
        diff(
            json!([function("greet", 3, 7), function("farewell", 9, 11)]),
            json!([greet]),
            json!([defines("farewell")]),
        ),
    ]
}

fn open_production_index(project: &Project) -> IndexStore {
    let conn = connection::open(project.root()).expect("failed to open the project's index");
    schema::apply(&conn).expect("failed to apply the schema");
    IndexStore::new(conn)
}

fn spawn_plugin(project: &Project) -> PluginProcess {
    let manifest = g_mesh::testkit::plugin_manifest::read_manifest(&project.plugin_dir)
        .unwrap_or_else(|err| panic!("the fake plugin's manifest: {err:#}"));
    PluginProcess::spawn(project.root(), &manifest, project.root().join("plugin.pid"))
        .expect("failed to spawn the fake plugin")
}

/// Scripts [`greet_answers`] for `file_path`.
fn script_greet(project: &Project, file_path: &str) {
    let answers = greet_answers(file_path);
    let answers: Vec<&str> = answers.iter().map(String::as_str).collect();
    g_mesh::testkit::test_plugin::set_file_changed_answers(&project.plugin_dir, file_path, &answers);
}

/// One reparse, gated the way `PluginSupervisor::file_changed` gates it for a
/// language whose semantic pass is not suspended (GM-274).
fn apply(plugin: &PluginProcess, conn: &IndexStore, file_path: &str) {
    plugin
        .apply_file_change(conn, file_path, &EmbeddingPipeline::disabled(), false)
        .unwrap_or_else(|err| panic!("applying a change to {file_path} failed: {err:#}"));
}

#[test]
fn a_declaration_edited_twice_through_a_warm_plugin_cache_is_updated_both_times() {
    let project = Project::new();
    project.write(LIB, GREET);
    script_greet(&project, LIB);
    let conn = open_production_index(&project);
    let plugin = spawn_plugin(&project);

    // A cold cache: the whole file arrives as upserts. This always worked.
    apply(&plugin, &conn, LIB);
    let [(start, end)] = ranges_of(&conn.lock().unwrap(), LIB, "greet")[..] else {
        panic!("the first extraction must index exactly one `greet`");
    };

    // Edit 1, through the now-warm cache.
    project.write(LIB, GREET_GROWN);
    apply(&plugin, &conn, LIB);
    assert_eq!(
        ranges_of(&conn.lock().unwrap(), LIB, "greet"),
        vec![(start, end + 2)],
        "a body that grew by two lines must move `greet`'s end - the first edit through a warm \
         plugin is a delete plus an upsert of the same id"
    );

    // Edit 2, through the same warm cache.
    project.write(LIB, GREET_SHIFTED_WITH_FAREWELL);
    apply(&plugin, &conn, LIB);
    let conn = conn.lock().unwrap();
    assert_eq!(
        ranges_of(&conn, LIB, "greet"),
        vec![(start + 3, end + 5)],
        "three lines added above must shift `greet` by three"
    );
    let farewell = ranges_of(&conn, LIB, "farewell");
    assert_eq!(farewell.len(), 1, "the appended function must be indexed: {farewell:?}");
    assert!(farewell[0].0 > end + 5, "`farewell` is written after `greet`: {farewell:?}");
    assert_eq!(orphans(&conn), vec![], "no child row may outlive the nodes these edits deleted");
}

const HELPERS: &str = "helpers.fk";
const HELPERS_ORIGINAL: &str = "fn helper\n\nfn doomed\n";
const HELPERS_RENAMED: &str = "fn renamedHelper\n\nfn doomed\n";
const HELPERS_WITHOUT_DOOMED: &str = "fn renamedHelper\n";

const CALLER: &str = "caller.fk";
const CALLER_SOURCE: &str = "fn run\nuse helpers.fk helper\nuse helpers.fk doomed\n";

/// How many edges from `caller.fk`'s symbols land on a node named `name`.
fn cross_file_edges_into(conn: &Connection, name: &str) -> i64 {
    conn.query_row(
        "SELECT COUNT(*) FROM edges e
           JOIN nodes source ON source.id = e.fromId
           JOIN nodes target ON target.id = e.toId
          WHERE source.filePath = ?1 AND target.filePath = ?2 AND target.name = ?3",
        [CALLER, HELPERS, name],
        |row| row.get(0),
    )
    .unwrap()
}

/// The foreign key's other victim: a symbol that another file points at.
/// Deleting or renaming it deletes a node a surviving cross-file edge still
/// references - which with enforcement on rolled the whole diff back.
///
/// With it off, the edit applies and the caller's edge is left dangling until
/// `caller.fk` is itself reindexed, which is the lazy cross-file semantics
/// `link::imports::link_diff` documents. That edge is not asserted on here:
/// it is a consequence this test tolerates, not a guarantee it pins.
#[test]
fn renaming_then_deleting_a_symbol_another_file_calls_is_applied() {
    let project = Project::new();
    project.write(HELPERS, HELPERS_ORIGINAL);
    project.write(CALLER, CALLER_SOURCE);
    let conn = open_production_index(&project);
    let plugin = spawn_plugin(&project);

    apply(&plugin, &conn, HELPERS);
    apply(&plugin, &conn, CALLER);
    {
        let conn = conn.lock().unwrap();
        assert!(
            cross_file_edges_into(&conn, "helper") > 0 && cross_file_edges_into(&conn, "doomed") > 0,
            "the precondition that makes this a cross-file case: caller.fk's calls must be linked \
             onto helpers.fk's nodes"
        );
    }

    project.write(HELPERS, HELPERS_RENAMED);
    apply(&plugin, &conn, HELPERS);
    {
        let conn = conn.lock().unwrap();
        assert_eq!(ranges_of(&conn, HELPERS, "helper"), vec![], "the old name must be gone");
        assert_eq!(ranges_of(&conn, HELPERS, "renamedHelper").len(), 1, "the new name must be indexed");
    }

    project.write(HELPERS, HELPERS_WITHOUT_DOOMED);
    apply(&plugin, &conn, HELPERS);
    let conn = conn.lock().unwrap();
    assert_eq!(ranges_of(&conn, HELPERS, "doomed"), vec![], "a deleted symbol must leave the index");
    assert_eq!(ranges_of(&conn, HELPERS, "renamedHelper").len(), 1);
    assert_eq!(orphans(&conn), vec![], "no child row may outlive the nodes these edits deleted");
}

// --- The whole stack, answered over MCP ------------------------------------

const OUTLINED: &str = "src/lib.fk";

/// How long an edit gets to show up in an MCP answer. A deadlock guard rather
/// than a timing claim: on a healthy daemon each poll's own staleness check
/// reindexes the file synchronously, so the first poll after a write already
/// answers from it.
const EDIT_DEADLINE: Duration = Duration::from_secs(60);

fn body(result: &CallToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "expected a successful call: {:?}", result.content);
    match &result.content[0] {
        ContentBlock::Text(text) => serde_json::from_str(&text.text).expect("tool result is not JSON"),
        other => panic!("expected text content, got {other:?}"),
    }
}

/// `get_file_outline`'s answer for [`OUTLINED`], as `(name, startLine,
/// endLine)`.
async fn outline(client: &rmcp::service::RunningService<rmcp::RoleClient, ()>) -> Vec<(String, i64, i64)> {
    let result = client
        .call_tool(CallToolRequestParams::new("get_file_outline").with_arguments(
            json!({ "file_path": OUTLINED }).as_object().cloned().expect("arguments literal is an object"),
        ))
        .await
        .expect("tools/call failed");
    body(&result)["results"]
        .as_array()
        .expect("results is not an array")
        .iter()
        .map(|symbol| {
            (
                symbol["name"].as_str().unwrap().to_string(),
                symbol["startLine"].as_i64().unwrap(),
                symbol["endLine"].as_i64().unwrap(),
            )
        })
        .collect()
}

/// Polls [`outline`] until it equals `expected`, failing with the last answer
/// seen - which, for the bug this file is about, is the pre-edit outline.
async fn await_outline(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    what: &str,
    expected: &[(String, i64, i64)],
) {
    let deadline = Instant::now() + EDIT_DEADLINE;
    loop {
        let seen = outline(client).await;
        if seen == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: get_file_outline still answers {seen:?}, expected {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[tokio::test]
async fn get_file_outline_answers_from_a_declaration_edited_twice_under_a_running_daemon() {
    let project = Project::new();
    project.write(OUTLINED, GREET);
    // Stamped an hour ahead: the walk leaves it without a baseline, so the
    // first query below is always its first reparse (and first answer).
    std::fs::File::options()
        .write(true)
        .open(project.root().join(OUTLINED))
        .and_then(|file| file.set_modified(std::time::SystemTime::now() + Duration::from_secs(3600)))
        .expect("failed to stamp the fixture ahead");
    script_greet(&project, OUTLINED);
    let plugins_env = (project.plugins.env().0, project.plugins.env().1.to_path_buf());

    let transport = TokioChildProcess::new(Command::new(BIN).configure(|cmd| {
        cmd.lifeline();
        // `kill_on_drop`, because a shim that outlives the test wedges the
        // whole process on Windows (GM-249 - see `common::kill_and_wait`).
        cmd.kill_on_drop(true)
            .arg("mcp-shim")
            .current_dir(project.root())
            .env(plugins_env.0, &plugins_env.1)
            .env_remove(g_mesh::testkit::shim::PROJECT_DIR_ENV);
    }))
    .expect("failed to spawn the shim");
    let client = ().serve(transport).await.expect("MCP initialization failed");
    wait_until_indexed(project.root());

    // The first query of a file the interactive plugin has never seen is
    // itself a reparse (no `indexed_files` baseline yet), which is what warms
    // the plugin's cache for the two edits below.
    let initial = outline(&client).await;
    let [(ref name, start, end)] = initial[..] else {
        panic!("the cold-start index must outline exactly `greet`: {initial:?}");
    };
    assert_eq!(name, "greet");

    project.write(OUTLINED, GREET_GROWN);
    await_outline(&client, "after the first edit", &[("greet".to_string(), start, end + 2)]).await;

    project.write(OUTLINED, GREET_SHIFTED_WITH_FAREWELL);
    let deadline = Instant::now() + EDIT_DEADLINE;
    let after_second = loop {
        let seen = outline(&client).await;
        if seen.len() == 2 || Instant::now() >= deadline {
            break seen;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(after_second.len(), 2, "after the second edit, `farewell` must be outlined: {after_second:?}");
    assert_eq!(after_second[0], ("greet".to_string(), start + 3, end + 5), "{after_second:?}");
    assert_eq!(after_second[1].0, "farewell", "{after_second:?}");

    // The answer is only as good as the index behind it - and a baseline
    // written over a stale graph would survive a restart, so both have to
    // agree, not just the in-flight answer.
    let index = Connection::open(project.index_path()).expect("failed to open the index");
    assert_eq!(ranges_of(&index, OUTLINED, "greet"), vec![(start + 3, end + 5)]);
    assert_eq!(ranges_of(&index, OUTLINED, "farewell").len(), 1);

    client.cancel().await.expect("failed to shut the client down");
}
