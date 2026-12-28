//! Acceptance test for task 96: an index left behind by an older generation
//! of the indexer must be thrown away and rebuilt, not served.
//!
//! The bug had no failing layer. Extraction, linking and traversal were each
//! correct on the code as it stood; what was wrong was the *data*, produced
//! months of commits earlier and kept forever because nothing about the DDL
//! had changed since. The only way to see it is to do what a real project
//! does - index once, keep the state directory, come back later with a build
//! whose output would differ - so that is what this drives, over the real
//! shim, daemon, fake plugin and bulk index.

use std::path::{Path, PathBuf};

use g_mesh::testkit::daemon;
use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::storage::connection::project_dir;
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

/// The language of the fake plugin the project discovers.
const FAKE_LANGUAGE: &str = "fake";

/// One file importing another - the smallest graph whose `Incoming` walk is
/// non-empty, and the exact shape that came back empty off the stale index.
const FILES: [(&str, &str); 2] =
    [("src/index.fk", "import src/db/connection.fk\nfn start\n"), ("src/db/connection.fk", "fn connect\n")];

struct Project {
    dir: tempfile::TempDir,
    plugins: common::FakePlugins,
}

impl Project {
    /// Each fixture file is backdated an hour, as a real project's files are
    /// older than its walk. The walk records no staleness baseline for a file
    /// modified within `WALK_BASELINE_MTIME_MARGIN` of its start, and a
    /// restarted daemon's offline-change reconcile reindexes every file
    /// without one, which would put the stripped import edges back and race
    /// the query made right after the restart.
    fn new() -> Self {
        let plugins = common::FakePlugins::new();
        g_mesh::testkit::test_plugin::install_toy_semantic_pass_capable(plugins.root(), FAKE_LANGUAGE, ".fk");
        let project =
            Self { dir: tempfile::tempdir().expect("failed to create a temp project root"), plugins };
        let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        for (rel, contents) in FILES {
            let path = project.root().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).expect("failed to create a fixture directory");
            std::fs::write(&path, contents).expect("failed to write a fixture file");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_modified(an_hour_ago))
                .expect("failed to backdate a fixture file's mtime");
        }
        project
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn index_path(&self) -> PathBuf {
        project_dir(self.root()).expect("failed to resolve the state directory").join("index.db")
    }

    /// Stops the daemon and its plugin the way a reboot or an `-9` would,
    /// leaving the index exactly as it is on disk - which is the state the
    /// next start has to make a judgement about. Waits for each process to
    /// actually die (see `common::kill_and_wait`) so a restart spawned right
    /// after this returns cannot race a not-yet-dead process for
    /// `daemon.lock`.
    fn stop(&self) {
        for path in [
            StateDir::of(self.root()).map(|sd| sd.pid_file()),
            StateDir::of(self.root()).map(|sd| sd.plugin_pid_file(FAKE_LANGUAGE)),
        ] {
            let Ok(path) = path else { continue };
            if let Some(pid) = daemon::read_pid_file(&path) {
                // Stopped twice over on the last phase (here, then again from
                // `Drop`), so "no such process" is the expected second answer
                // and not worth printing into the test output.
                common::kill_and_wait(pid);
            }
        }
        // The socket file outlives the process it belonged to; leaving it
        // would only prove that the shim handles a stale one, which is not
        // this test's subject.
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
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

fn body(result: &CallToolResult) -> Value {
    assert_ne!(result.is_error, Some(true), "expected a successful call: {:?}", result.content);
    match &result.content[0] {
        ContentBlock::Text(text) => serde_json::from_str(&text.text).expect("tool result is not JSON"),
        other => panic!("expected text content, got {other:?}"),
    }
}

/// Runs one `get_dependencies` call against a freshly started shim, then shuts
/// the whole stack down again - so that each phase of the test observes a
/// daemon that had to make its own decision about the index on disk.
async fn importers_of(project: &Project, file_path: &str) -> Vec<String> {
    importers_of_after(project, file_path, false).await
}

/// [`importers_of`], but the answer is the one given after the restarted
/// daemon's background offline-change reconcile has logged that it finished,
/// and the reconcile must have reindexed nothing. A reconcile that wrongly
/// reindexes unchanged files puts the stripped edges back, but only once it
/// gets to them; answering before it finishes would pass whatever it does later.
async fn importers_of_reconciled(project: &Project, file_path: &str) -> Vec<String> {
    importers_of_after(project, file_path, true).await
}

async fn importers_of_after(project: &Project, file_path: &str, wait_for_reconcile: bool) -> Vec<String> {
    // Lines already in the (appended-to) daemon log belong to earlier daemons.
    // The log is named on the shim explicitly: an inherited
    // `G_MESH_DAEMON_LOG` (CI sets one for the whole run) would otherwise send
    // the daemon's stderr somewhere this function never reads.
    let log = project_dir(project.root()).expect("failed to resolve the state directory").join("daemon.log");
    let seen = reconcile_lines(&log).len();

    let transport = TokioChildProcess::new(Command::new(BIN).configure(|cmd| {
        cmd.lifeline();
        // `kill_on_drop`, because a shim that outlives the test wedges the
        // whole process on Windows (GM-249 - see `common::kill_and_wait`).
        cmd.kill_on_drop(true)
            .arg("mcp-shim")
            .current_dir(project.root())
            .env_remove(g_mesh::testkit::shim::PROJECT_DIR_ENV)
            .env(project.plugins.env().0, project.plugins.env().1)
            .env(g_mesh::testkit::shim::DAEMON_LOG_ENV, &log);
    }))
    .expect("failed to spawn the shim");
    let client = ().serve(transport).await.expect("MCP initialization failed");
    // Waited for *after* the connection is up, which is what makes it correct
    // across the invalidating restarts this file stages: the replacement
    // daemon wipes the index - completion marker and all - before it binds,
    // so a marker still readable here could only be the new walk's own.
    wait_until_indexed(project.root());

    let mut walk = query_importers(&client, file_path).await;
    if wait_for_reconcile {
        // The query above is also what activates the daemon, which the
        // reconcile may be waiting for. The fixture is a handful of files, so
        // the wait is short: with the two index waits it stays under nextest's
        // slow-timeout (.config/nextest.toml), and a hang is this panic.
        common::wait_for(
            "the restarted daemon to finish reconciling",
            std::time::Duration::from_secs(20),
            || reconcile_lines(&log).len() > seen,
        );
        let line = reconcile_lines(&log).swap_remove(seen);
        assert!(
            line.ends_with(", 0 reindexed"),
            "the restarted daemon reindexed files the index already had: {line}"
        );
        walk = query_importers(&client, file_path).await;
    }

    client.cancel().await.expect("failed to shut the client down");
    project.stop();
    walk
}

/// Complete (newline-terminated) reconcile summary lines in `log`, oldest
/// first; a half-written last line is not one.
fn reconcile_lines(log: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let complete = &text[..text.rfind('\n').map_or(0, |i| i + 1)];
    complete.lines().filter(|l| l.contains("files with the disk in")).map(str::to_string).collect()
}

async fn query_importers(
    client: &rmcp::service::RunningService<rmcp::RoleClient, ()>,
    file_path: &str,
) -> Vec<String> {
    let result = client
        .call_tool(
            CallToolRequestParams::new("get_dependencies").with_arguments(
                json!({ "file_path": file_path, "direction": "Incoming" })
                    .as_object()
                    .cloned()
                    .expect("arguments literal is an object"),
            ),
        )
        .await
        .expect("tools/call failed");
    let walk = body(&result);

    let mut paths: Vec<String> = walk["results"]
        .as_array()
        .expect("results is not an array")
        .iter()
        .filter_map(|row| row["filePath"].as_str().map(str::to_string))
        .collect();
    paths.sort();
    paths
}

/// The graph a previous generation of the indexer would have left: the file is
/// still there and still has its symbols, so every symptom is "this query has
/// no answer" rather than "this file is unknown". Deleting the import edges is
/// the cheapest faithful stand-in for the real case, where the plugin of the
/// day resolved no module specifier at all and so never produced them.
fn strip_import_edges(index: &Path) {
    let conn = Connection::open(index).expect("failed to open the project index");
    let removed =
        conn.execute("DELETE FROM edges WHERE kind = 'IMPORTS'", []).expect("failed to strip edges");
    assert!(removed > 0, "the fixture must have had import edges to strip");
}

fn set_indexer_version(index: &Path, version: &str) {
    let conn = Connection::open(index).expect("failed to open the project index");
    let updated = conn
        .execute("UPDATE meta SET indexer_version = ?1 WHERE id = 1", rusqlite::params![version])
        .expect("failed to restamp the index");
    assert_eq!(updated, 1, "the index must carry exactly one meta row to restamp");
}

#[tokio::test]
async fn an_index_an_older_indexer_built_is_rebuilt_instead_of_answered_from() {
    let project = Project::new();

    assert_eq!(
        importers_of(&project, "src/db/connection.fk").await,
        vec!["src/index.fk".to_string()],
        "the cold-start index must answer this before anything is done to it"
    );

    // What the daemon comes back to: a complete, current-schema, fully walked
    // index whose graph is what an older pipeline produced.
    strip_import_edges(&project.index_path());
    set_indexer_version(&project.index_path(), "0");

    assert_eq!(
        importers_of(&project, "src/db/connection.fk").await,
        vec!["src/index.fk".to_string()],
        "an index from an older indexer must be rebuilt from source, not trusted"
    );
}

/// The control that makes the test above about the version stamp and nothing
/// else. Same doctored graph, same restart - but stamped as this generation's
/// work, so the daemon has no reason to doubt it and (correctly) does not
/// re-walk a project whose files have not changed. If this ever starts
/// passing by returning the importer, the test above has stopped proving
/// anything: something else is rebuilding the index.
#[tokio::test]
async fn an_index_this_indexer_built_is_taken_at_its_word_across_a_restart() {
    let project = Project::new();

    assert_eq!(importers_of(&project, "src/db/connection.fk").await, vec!["src/index.fk".to_string()]);

    strip_import_edges(&project.index_path());

    assert!(
        importers_of_reconciled(&project, "src/db/connection.fk").await.is_empty(),
        "an index stamped with the current generation is not re-walked while its files are unchanged"
    );
}
