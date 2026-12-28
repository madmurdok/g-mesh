//! A module's presence changing after the project model loaded moves what an
//! importer extracted afterwards resolves to, with no reload: core reports a
//! created or deleted file through `file_presence_changed` (on `filesCreated`
//! and on the file's own change), and the extractor answers "is `pkg.mod` one
//! of ours" from the model it keeps current
//! (docs/adr/0023-project-model-tracks-file-presence.md,
//! docs/adr/0026-batch-created-files-notification.md).
//!
//! An import of one of ours is a `resolved_module` placeholder scoped at that
//! module's container; an import of anything else is an `external_module`
//! node.

use std::path::Path;

use g_mesh_plugin_python::extractor::PythonExtractor;
use g_mesh_plugin_python::project::ProjectContext;
use g_mesh_plugin_sdk::wire::{EdgeKind, TargetScope};
use g_mesh_plugin_sdk::{Extractor, RelPath};

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, text).unwrap();
}

/// A model loaded over `seed.py` and whatever `files` hold.
fn loaded(root: &Path, files: &[(&str, &str)]) -> ProjectContext {
    write(root, "seed.py", "SEED = 1\n");
    for (path, text) in files {
        write(root, path, text);
    }
    PythonExtractor.load_project(root).expect("load never fails on a project tree")
}

/// `(nativeKind, name, placeholder scope)` of every `IMPORTS` target of
/// `path`, extracted under `project`.
fn imports(root: &Path, project: &ProjectContext, path: &str) -> Vec<(String, String, Option<TargetScope>)> {
    let source = std::fs::read_to_string(root.join(path)).unwrap();
    let graph = PythonExtractor.extract(project, &RelPath::new(path), &source);
    graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Imports)
        .map(|edge| {
            let target =
                graph.nodes.iter().find(|node| node.id == edge.to_id).expect("an edge stays in its file");
            (
                target.native_kind.clone().unwrap_or_default(),
                target.name.clone(),
                target.target.as_ref().map(|target| target.scope.clone()),
            )
        })
        .collect()
}

fn ours(module: &str) -> (String, String, Option<TargetScope>) {
    let leaf = module.rsplit('.').next().unwrap();
    ("resolved_module".to_string(), leaf.to_string(), Some(TargetScope::Container(module.to_string())))
}

fn external(module: &str) -> (String, String, Option<TargetScope>) {
    ("external_module".to_string(), module.to_string(), None)
}

/// Control: `PythonExtractor::file_presence_changed` doing nothing (or
/// deleted, back to the SDK default): `pkg.new` is an `external_module`.
#[test]
fn a_module_created_after_the_load_resolves_for_an_importer_extracted_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = loaded(dir.path(), &[]);

    write(dir.path(), "pkg/new.py", "def new():\n    return 1\n");
    PythonExtractor.file_presence_changed(&mut project, &RelPath::new("pkg/new.py"), true);
    write(dir.path(), "main.py", "import pkg.new\n");

    assert_eq!(
        imports(dir.path(), &project, "main.py"),
        vec![ours("pkg.new")],
        "one of ours, with no reload"
    );
}

/// Control: `ProjectContext::remove` not calling `unregister_container` (or
/// the extractor's `file_presence_changed` doing nothing): `pkg.old` is still
/// one of ours.
#[test]
fn a_module_deleted_after_the_load_stops_resolving_for_an_importer_extracted_afterwards() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = loaded(
        dir.path(),
        &[("pkg/old.py", "def old():\n    return 1\n"), ("before.py", "import pkg.old\n")],
    );
    assert_eq!(
        imports(dir.path(), &project, "before.py"),
        vec![ours("pkg.old")],
        "the loaded module resolves first"
    );

    std::fs::remove_file(dir.path().join("pkg/old.py")).unwrap();
    PythonExtractor.file_presence_changed(&mut project, &RelPath::new("pkg/old.py"), false);
    write(dir.path(), "after.py", "import pkg.old\n");

    assert_eq!(imports(dir.path(), &project, "after.py"), vec![external("pkg.old")], "no longer one of ours");
}

/// An importer created in one batch with its module, extracted before the
/// module: core announces every created path of the batch (`filesCreated`,
/// which the manifest opts into) before it routes any, so the importer's
/// first extraction already resolves.
///
/// Controls: `files_created = false` in `plugins/python/plugin.toml`; the
/// extractor's `file_presence_changed` doing nothing.
#[test]
fn an_importer_created_with_its_module_and_extracted_first_resolves_the_import() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/plugin.toml")).unwrap();
    let plugin = g_mesh_manifest::parse(&manifest).unwrap().plugin.unwrap();
    assert_eq!(plugin.capabilities.files_created, Some(true), "core announces created files only on opt-in");

    let dir = tempfile::tempdir().unwrap();
    let mut project = loaded(dir.path(), &[]);
    write(dir.path(), "pkg/new.py", "def new():\n    return 1\n");
    write(dir.path(), "main.py", "import pkg.new\n");
    for created in ["main.py", "pkg/new.py"] {
        PythonExtractor.file_presence_changed(&mut project, &RelPath::new(created), true);
    }

    assert_eq!(
        imports(dir.path(), &project, "main.py"),
        vec![ours("pkg.new")],
        "linked on main.py's first extraction"
    );
}
