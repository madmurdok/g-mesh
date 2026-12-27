//! A Python project served by a daemon whose `PATH` holds no pyright: the
//! semantic pass cannot start, and `find_callers` on a method reached only
//! through variable receivers says so in its answer - `provenance.reason`
//! names pyright and its remedy, and the hint says the tier is unavailable
//! rather than to ask again later. Over the real `g-mesh` binary, the real
//! Python plugin and its conformance fixture project
//! (`plugins/python/conformance/project`, `pkg.store.Store.read`).

use std::path::{Path, PathBuf};
use std::time::Instant;

use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::storage::connection::project_dir;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::ServiceExt;
use serde_json::json;
use tokio::process::Command;

use crate::common;

use crate::common::Lifeline;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");
const NO_MODEL_DIR: &str = "/nonexistent-g-mesh-test-model-dir";

/// The executables whose presence in a `PATH` directory gives the Python
/// plugin a pyright.
const PYRIGHT_NAMES: [&str; 2] = ["pyright", "pyright-langserver"];

/// The current `PATH` without any directory holding a pyright executable,
/// in any of the spellings a platform resolves.
fn path_without_pyright() -> String {
    let path = std::env::var("PATH").unwrap_or_default();
    let kept: Vec<PathBuf> = std::env::split_paths(&path).filter(|dir| !holds_pyright(dir)).collect();
    std::env::join_paths(kept).expect("the filtered PATH must still join").to_string_lossy().into_owned()
}

fn holds_pyright(dir: &Path) -> bool {
    PYRIGHT_NAMES.iter().any(|name| {
        ["", ".cmd", ".exe", ".ps1"].iter().any(|extension| dir.join(format!("{name}{extension}")).exists())
    })
}

/// Copies the directory tree `from` into `to`.
fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("failed to create a fixture directory");
    for entry in std::fs::read_dir(from).expect("the fixture directory is readable") {
        let entry = entry.expect("a fixture directory entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("a fixture entry's type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("failed to copy a fixture file");
        }
    }
}

/// Kills whatever daemon and plugins serve `dir` and removes its state.
fn clean_up(dir: &Path) {
    let Ok(state) = project_dir(dir) else { return };
    if let Ok(pid_file) = StateDir::of(dir).map(|sd| sd.pid_file()) {
        common::kill_pid_file(&pid_file);
    }
    for (_, plugin_pid) in StateDir::at(&state).plugin_pid_files() {
        common::kill_pid_file(&plugin_pid);
    }
    if let Ok(endpoint) = StateDir::of(dir).and_then(|sd| g_mesh::testkit::control::lock::endpoint(&sd)) {
        endpoint.clear_stale();
    }
    let _ = std::fs::remove_dir_all(state);
}

/// A copy of the Python conformance project and a plugin root holding only
/// the checked-in Python manifest.
struct Project {
    dir: tempfile::TempDir,
    plugins: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/python");
        let project = Self {
            dir: tempfile::tempdir().expect("failed to create a temp project root"),
            plugins: tempfile::tempdir().expect("failed to create a plugin root"),
        };
        copy_tree(&repo.join("conformance/project"), project.root());
        let manifest_dir = project.plugins.path().join("python");
        std::fs::create_dir_all(&manifest_dir).expect("failed to create the python plugin directory");
        std::fs::copy(repo.join("plugin.toml"), manifest_dir.join("plugin.toml"))
            .expect("failed to copy the real Python manifest");
        project
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        clean_up(self.root());
    }
}

fn shim(project: &Project, path: &str) -> TokioChildProcess {
    let dir = project.root().to_path_buf();
    let plugins = project.plugins.path().to_path_buf();
    let path = path.to_string();
    TokioChildProcess::new(Command::new(BIN).configure(|cmd| {
        cmd.lifeline();
        // Inherited by the daemon the shim bootstraps, and by its plugins.
        cmd.kill_on_drop(true)
            .arg("mcp-shim")
            .current_dir(&dir)
            .env_remove(g_mesh::testkit::shim::PROJECT_DIR_ENV)
            .env("PATH", &path)
            .env(g_mesh::testkit::plugin_manifest::PLUGIN_ROOTS_OVERRIDE_ENV, &plugins)
            .env(g_mesh::testkit::embedding::model::MODEL_DIR_ENV, NO_MODEL_DIR);
    }))
    .expect("failed to spawn the shim")
}

async fn callers_of_store_read(client: &RunningService<RoleClient, ()>) -> CallToolResult {
    let arguments = json!({ "symbol_name": "Store.read" }).as_object().cloned().unwrap();
    client
        .call_tool(CallToolRequestParams::new("find_callers").with_arguments(arguments))
        .await
        .unwrap_or_else(|err| panic!("find_callers must return a result, not a protocol failure: {err}"))
}

/// The answer's JSON body, when it is a successful one.
fn body(result: &CallToolResult) -> Option<serde_json::Value> {
    if result.is_error == Some(true) {
        return None;
    }
    let text = result.content.iter().filter_map(|block| block.as_text()).next_back()?;
    serde_json::from_str(&text.text).ok()
}

fn hint_of(body: &serde_json::Value) -> &str {
    body["hint"].as_str().unwrap_or_default()
}

/// Control: in `provenance::resolve`, skip the `semantic_pass_error` read -
/// the block stays `"reason":"running"` and the wait below times out.
#[tokio::test]
async fn without_pyright_find_callers_says_the_semantic_tier_is_unavailable() {
    let path = path_without_pyright();
    assert!(
        !std::env::split_paths(&path).any(|dir| holds_pyright(&dir)),
        "the filtered PATH still holds a pyright: {path}"
    );
    let project = Project::new();
    let client = ().serve(shim(&project, &path)).await.expect("the shim must reach the daemon");

    let deadline = Instant::now() + common::startup_timeout();
    let mut seen = Vec::new();
    let failed = loop {
        let result = callers_of_store_read(&client).await;
        if let Some(body) = body(&result) {
            if body["provenance"]["reason"].as_str().is_some_and(|reason| reason != "running") {
                break body;
            }
            seen.push(body);
        }
        assert!(
            Instant::now() < deadline,
            "no failed provenance within the startup timeout; answers: {seen:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    };

    assert_eq!(failed["results"], json!([]), "{failed}");
    assert_eq!(failed["provenance"]["language"], "python", "{failed}");
    assert_eq!(failed["provenance"]["semanticTier"], "absent", "{failed}");
    let reason = failed["provenance"]["reason"].as_str().unwrap();
    assert!(reason.contains("pyright"), "{reason}");
    assert!(reason.contains("npm install -g pyright"), "the remedy survives the cut: {reason}");
    let hint = hint_of(&failed);
    assert!(hint.contains("not available") && hint.contains("grep"), "{failed}");
    assert!(!hint.contains("Ask again later"), "{failed}");
    assert!(hint.contains("Empty here does not mean none"), "{failed}");

    let again = body(&callers_of_store_read(&client).await).expect("a second answer");
    assert_eq!(again["provenance"], failed["provenance"], "{again}");
    let hint = hint_of(&again);
    assert!(!hint.contains("not available"), "sent once per session: {again}");
    assert!(hint.contains("Empty here does not mean none"), "every empty page: {again}");

    client.cancel().await.expect("failed to shut the client down");
}
