//! Acceptance for ADR 0025 (B13 in
//! `docs/architecture/gm-349-sdk-walk-symlinks.md`, section 7): a real
//! `g-mesh init` over a project whose generated sources live in a gitignored
//! `gen/`, reached only through the link `src/gen -> ../gen`, indexes the
//! generated file under `src/gen/...` and nothing under `gen/...`.
//!
//! One real SDK-walk plugin end to end: the TypeScript plugin built in this
//! profile (`cargo build --workspace`), the only plugin the daemon discovers
//! (`common::real_plugin_root`). The walk rules themselves are pinned per
//! walk implementation: the SDK's in `plugins/sdk/src/walk.rs`'s tests, the
//! Go plugin's in `plugins/go/walk_test.go`.
//!
//! Control: `follow_links(false)` in the SDK's `walker`
//! (`plugins/sdk/src/walk.rs`) -> the generated row is missing.

#![cfg(unix)]

use std::path::Path;
use std::process::{Command, Output};

use g_mesh::testkit::bulk_index::ABSENT_COUNT_OFF_ENV;
use g_mesh::testkit::paths::state_dir::StateDir;
use g_mesh::testkit::storage::connection::project_dir;
use rusqlite::Connection;

use crate::common;

const BIN: &str = env!("CARGO_BIN_EXE_g-mesh");
const NO_MODEL_DIR: &str = "/nonexistent-g-mesh-test-model-dir";

/// The generated files, one per language the plugin root holds, each
/// declaring one symbol.
const GENERATED: [(&str, &str, &str, &str); 1] = [(
    "typescript",
    "gen_ts.ts",
    "generated_typescript_symbol",
    "export function generated_typescript_symbol(): number {\n  return 1;\n}\n",
)];

struct Project {
    dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self { dir: tempfile::tempdir().expect("failed to create a temp project root") };
        let mut files = vec![
            (
                "src/plain.ts".to_string(),
                "export function plain_typescript_symbol(): number {\n  return 1;\n}\n",
            ),
            // Anchored: a bare `gen/` would ignore the link `src/gen` too.
            (".gitignore".to_string(), "/gen/\n"),
        ];
        for (_, file, _, text) in GENERATED {
            files.push((format!("gen/{file}"), text));
        }
        for (rel, contents) in files {
            let path = project.root().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).expect("failed to create a fixture directory");
            std::fs::write(path, contents).expect("failed to write a fixture file");
        }
        std::os::unix::fs::symlink("../gen", project.root().join("src/gen")).expect("failed to link src/gen");
        project
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn init(&self, plugins: &Path) -> Output {
        Command::new(BIN)
            .arg("init")
            .current_dir(self.root())
            .env("G_MESH_PLUGIN_ROOTS_OVERRIDE", plugins)
            .env(g_mesh::testkit::embedding::model::MODEL_DIR_ENV, NO_MODEL_DIR)
            .env_remove(ABSENT_COUNT_OFF_ENV)
            .output()
            .expect("failed to run `g-mesh init`")
    }

    /// The `filePath` of every node named `name` in `language`, sorted.
    fn paths_of(&self, language: &str, name: &str) -> Vec<String> {
        let path = project_dir(self.root()).expect("failed to resolve the state directory").join("index.db");
        let conn = Connection::open(path).expect("failed to open the index");
        let mut statement = conn
            .prepare("SELECT filePath FROM nodes WHERE language = ?1 AND name = ?2 ORDER BY filePath")
            .expect("failed to prepare");
        let rows = statement
            .query_map([language, name], |row| row.get::<_, String>(0))
            .expect("failed to query")
            .collect::<Result<Vec<_>, _>>()
            .expect("failed to read a row");
        rows
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if let Ok(path) = StateDir::of(self.root()).map(|sd| sd.pid_file()) {
            common::kill_pid_file(&path);
        }
        if let Ok(endpoint) =
            StateDir::of(self.root()).and_then(|sd| g_mesh::testkit::control::lock::endpoint(&sd))
        {
            endpoint.clear_stale();
        }
        if let Ok(state) = project_dir(self.root()) {
            let _ = std::fs::remove_dir_all(&state);
        }
    }
}

/// B13: the generated file in the gitignored `gen/` is indexed under the
/// link's spelling `src/gen/...`, once, and the plain file beside it still is.
#[test]
fn init_indexes_a_gitignored_target_reached_through_a_link_under_the_link_spelling() {
    let project = Project::new();
    let plugins = common::real_plugin_root(&["typescript"]);

    let output = project.init(plugins.path());

    assert!(
        output.status.success(),
        "init: status {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(project.paths_of("typescript", "plain_typescript_symbol"), vec!["src/plain.ts"]);
    for (language, file, symbol, _) in GENERATED {
        assert_eq!(
            project.paths_of(language, symbol),
            vec![format!("src/gen/{file}")],
            "{language}: indexed once, under the link's spelling"
        );
    }
}
