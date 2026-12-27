//! A call through a module or a crate another crate re-exports is a `CALLS`
//! edge (GM-774), built by the real Rust plugin and linked by core.
//!
//! The fixture is a four-crate workspace: `idx` declares
//! `storage::schema::record_failure` (the schema module globs
//! `storage::state`, where the function lives); `wirec` declares
//! `make_edge`; `core1` re-exports both, `pub use idx::{storage};` and
//! `pub use wirec as wire;`, and calls `crate::storage::schema::record_failure()`
//! itself; `user` calls both through `core1`. Each of the three calls must be a
//! resolved edge onto the declaration, in a bulk walk and after the re-exports
//! are removed and put back through the plugin's file-change path.
//!
//! No semantic pass runs, so an edge that resolves is the structural linker's:
//! rust-analyzer cannot repair a missed one here.
//!
//! Controls (each fails the first test): in the Rust plugin, make
//! `Declarer::bind_crate_alias` bind nothing (the `wire` call is no
//! placeholder), make `Declarer::republish_crate` emit nothing (`core1::wire`
//! is no module), or have `container_target` send no `scope_path`; in core, make
//! `Resolver::resolve` skip its `rebase` step.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use g_mesh::testkit::bulk_index;
use g_mesh::testkit::daemon::PluginProcess;
use g_mesh::testkit::embedding::EmbeddingPipeline;
use g_mesh::testkit::plugin_manifest::{read_manifest, DiscoveredPlugins};
use g_mesh::testkit::storage::connection::{open, project_dir};
use g_mesh::testkit::storage::index_store::IndexStore;
use g_mesh::testkit::storage::schema;

const PACKAGE: &str = "[package]\nname = \"NAME\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

const CORE1_LIB: &str = "pub use idx::{storage};\npub use wirec as wire;\npub mod daemon;\n";

fn files() -> Vec<(&'static str, String)> {
    let package = |name: &str| PACKAGE.replace("NAME", name);
    vec![
        ("Cargo.toml", "[workspace]\nmembers = [\"idx\", \"wirec\", \"core1\", \"user\"]\n".to_string()),
        ("idx/Cargo.toml", package("idx")),
        (
            "idx/src/lib.rs",
            "pub mod storage {\n    pub mod schema {\n        pub use super::state::*;\n    }\n    \
             pub mod state {\n        pub fn record_failure() {}\n    }\n}\n"
                .to_string(),
        ),
        ("wirec/Cargo.toml", package("wirec")),
        ("wirec/src/lib.rs", "pub fn make_edge() {}\n".to_string()),
        ("core1/Cargo.toml", package("core1")),
        ("core1/src/lib.rs", CORE1_LIB.to_string()),
        (
            "core1/src/daemon.rs",
            "use crate::storage::schema;\n\npub fn run() {\n    schema::record_failure();\n}\n".to_string(),
        ),
        ("user/Cargo.toml", package("user")),
        (
            "user/src/lib.rs",
            "pub fn go() {\n    core1::wire::make_edge();\n    core1::storage::schema::record_failure();\n}\n"
                .to_string(),
        ),
    ]
}

struct Project {
    dir: tempfile::TempDir,
    pid_dir: tempfile::TempDir,
}

impl Project {
    fn new() -> Self {
        let project = Self { dir: tempfile::tempdir().unwrap(), pid_dir: tempfile::tempdir().unwrap() };
        for (path, text) in files() {
            project.write(path, &text);
        }
        project
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn manifest() -> g_mesh::testkit::plugin_manifest::PluginManifest {
        let plugins = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins");
        read_manifest(&plugins.join("rust")).unwrap_or_else(|err| panic!("rust manifest: {err:#}"))
    }

    fn discovered() -> DiscoveredPlugins {
        DiscoveredPlugins {
            manifests: HashMap::from([("rust".to_string(), Self::manifest())]),
            routing: HashMap::from([(".rs".to_string(), "rust".to_string())]),
        }
    }

    /// Backdates every file so the walk records its baseline (it skips files
    /// modified within its margin).
    fn age(&self) {
        fn walk(dir: &Path, at: SystemTime) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, at);
                } else {
                    std::fs::File::options().write(true).open(&path).unwrap().set_modified(at).unwrap();
                }
            }
        }
        walk(self.root(), SystemTime::UNIX_EPOCH + Duration::from_secs(1_577_836_800));
    }

    fn wipe_state(&self) {
        if let Ok(state) = project_dir(self.root()) {
            let _ = std::fs::remove_dir_all(state);
        }
    }

    /// A full reindex from nothing, with no semantic pass.
    fn walk(&self) -> IndexStore {
        self.wipe_state();
        self.age();
        let conn = open(self.root()).unwrap();
        schema::ensure_current(&conn, "test").unwrap();
        let store = IndexStore::new(conn);
        bulk_index::run(self.root(), &store, &Self::discovered()).expect("bulk walk");
        store
    }

    fn spawn(&self) -> PluginProcess {
        PluginProcess::spawn(self.root(), &Self::manifest(), self.pid_dir.path().join("plugin.pid"))
            .expect("spawn the control process")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.wipe_state();
    }
}

type Call = (String, String, bool);

/// `(caller, target, resolved)` of every Rust `CALLS` edge, each end spelled
/// `<file>:<qualifiedName>` (a qualified name does not carry its crate).
fn calls(store: IndexStore) -> BTreeSet<Call> {
    let conn = store.into_inner().unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT f.filePath || ':' || f.qualifiedName, t.filePath || ':' || t.qualifiedName, e.resolved FROM edges e \
             JOIN nodes f ON f.id = e.fromId JOIN nodes t ON t.id = e.toId \
             WHERE e.kind = 'CALLS' AND f.language = 'rust'",
        )
        .unwrap();
    stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn resolved(calls: &BTreeSet<Call>, from: &str, to: &str) -> bool {
    calls.iter().any(|(f, t, r)| *r && f == from && t == to)
}

const LINKED: [(&str, &str); 3] = [
    ("core1/src/daemon.rs:daemon::run", "idx/src/lib.rs:storage::state::record_failure"),
    ("user/src/lib.rs:go", "wirec/src/lib.rs:make_edge"),
    ("user/src/lib.rs:go", "idx/src/lib.rs:storage::state::record_failure"),
];

fn assert_all_linked(calls: &BTreeSet<Call>) {
    for (from, to) in LINKED {
        assert!(resolved(calls, from, to), "{from} -> {to} is not a resolved CALLS edge in {calls:#?}");
    }
}

/// Both reproductions of the task end to end, in a bulk walk: the call
/// through `pub use idx::{storage};` and a glob, and the call through `pub
/// use wirec as wire;`, from the re-exporting crate and from another one.
#[test]
fn a_call_through_a_cross_crate_reexport_is_a_resolved_calls_edge() {
    let project = Project::new();
    assert_all_linked(&calls(project.walk()));
}

/// Applies each text of `lib` as `core1/src/lib.rs` through the plugin's
/// file-change path, then returns the edges of that store beside the edges of
/// a full walk of the same final tree.
fn edit_core1(lib: &[&str]) -> (BTreeSet<Call>, BTreeSet<Call>) {
    edit("core1/src/lib.rs", lib)
}

/// [`edit_core1`] for any file of the fixture.
fn edit(file: &str, texts: &[&str]) -> (BTreeSet<Call>, BTreeSet<Call>) {
    let project = Project::new();
    let store = project.walk();
    let plugin = project.spawn();
    let embedding = EmbeddingPipeline::disabled();
    // The control process has no baseline for a file the walk indexed.
    plugin.apply_file_change(&store, file, &embedding, true).unwrap();
    for text in texts {
        project.write(file, text);
        plugin.apply_file_change(&store, file, &embedding, true).unwrap();
    }
    plugin.shutdown(Duration::from_secs(5)).unwrap();
    let incremental = calls(store);
    (incremental, calls(project.walk()))
}

/// Removing the re-exports through the plugin's file-change path leaves the
/// edges a full walk of that tree builds: every call unresolved.
///
/// Control: in core, drop trigger 8 (`alias_scopes_changed`) from `link_diff`
/// - the calls stay resolved after the removal.
#[test]
fn removing_the_reexports_matches_a_full_walk() {
    let (incremental, full) = edit_core1(&["pub mod daemon;\n"]);
    assert_eq!(incremental, full);
    for (from, to) in LINKED {
        assert!(
            !resolved(&full, from, to),
            "{from} -> {to} must be unresolved without the re-export: {full:#?}"
        );
    }
}

/// Putting them back relinks the calls, as a full walk does.
///
/// Control: as the previous test.
#[test]
fn restoring_the_reexports_matches_a_full_walk() {
    let (incremental, full) = edit_core1(&["pub mod daemon;\n", CORE1_LIB]);
    assert_eq!(incremental, full);
    assert_all_linked(&incremental);
}

/// Removing the declaration the calls reach, then adding it back, through the
/// plugin's file-change path matches a full walk: the calls go unresolved
/// and relink although no re-export row changed, so the placeholders waiting
/// at the alias scopes are found only from the container that gained the
/// declaration.
///
/// Control: in core, drop trigger 9 (`alias_images`) from `link_diff` - the
/// calls through `core1::storage::schema` stay unresolved after the restore.
#[test]
fn restoring_a_declaration_behind_the_reexports_matches_a_full_walk() {
    let idx_lib = files().into_iter().find(|(path, _)| *path == "idx/src/lib.rs").unwrap().1;
    let without = idx_lib.replace("pub fn record_failure() {}", "");
    let (removed, full) = edit("idx/src/lib.rs", &[&without]);
    assert_eq!(removed, full);
    for (from, to) in [LINKED[0], LINKED[2]] {
        assert!(
            !resolved(&full, from, to),
            "{from} -> {to} must be unresolved without the function: {full:#?}"
        );
    }

    let (restored, full) = edit("idx/src/lib.rs", &[&without, &idx_lib]);
    assert_eq!(restored, full);
    assert_all_linked(&restored);
}
