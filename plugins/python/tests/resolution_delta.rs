//! What a `pyproject.toml` save changes for resolution: the plugin's
//! resolution facts (the bulk walk's trailer), the delta between them and the
//! reloaded model, and which files and importers that delta selects,
//! evaluated with the wire's own `PathScope::contains` and `Matcher::matches`
//! over the imports the extractor emits
//! (docs/architecture/gm-509-selective-config-reindex.md, section 3.6).

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use g_mesh_plugin_python::extractor::PythonExtractor;
use g_mesh_plugin_python::project::facts::PyFacts;
use g_mesh_plugin_python::project::ProjectContext;
use g_mesh_plugin_sdk::wire::{EdgeKind, ImportMatch, ResolutionDelta, TargetScope, TargetScopeKind};
use g_mesh_plugin_sdk::{Extractor, FileGraph, RelPath};

const ONE_ROOT: &str = "[project]\nname = \"x\"\nversion = \"1.0.0\"\ndependencies = [\"requests\"]\n\n\
                        [tool.poetry]\npackages = [{ include = \"pkg\", from = \"src\" }]\n";
const TWO_ROOTS: &str = "[project]\nname = \"x\"\nversion = \"1.0.0\"\ndependencies = [\"requests\"]\n\n\
                         [tool.poetry]\npackages = [{ include = \"pkg\", from = \"src\" }, \
                         { include = \"pkg2\", from = \"other\" }]\n";

/// Every `.py` file: `other/pkg2` is outside every root until [`TWO_ROOTS`];
/// `a.py` imports `pkg2.util`, `b.py` one of ours, `c.py` the standard
/// library, the `n*.py` modules nothing.
const FILES: &[(&str, &str)] = &[
    ("src/pkg/__init__.py", ""),
    ("src/pkg/core.py", ""),
    ("src/pkg/a.py", "import pkg2.util\n"),
    ("src/pkg/b.py", "from pkg import core\n"),
    ("src/pkg/c.py", "import os\n"),
    ("other/pkg2/__init__.py", ""),
    ("other/pkg2/util.py", ""),
    ("src/pkg/n1.py", ""),
    ("src/pkg/n2.py", ""),
    ("src/pkg/n3.py", ""),
];

fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("a temp project root");
    write(dir.path(), "pyproject.toml", ONE_ROOT);
    for (path, text) in FILES {
        write(dir.path(), path, text);
    }
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let full = root.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, text).unwrap();
}

fn load(root: &Path) -> ProjectContext {
    PythonExtractor.load_project(root).expect("load never fails on a project tree")
}

fn extract(root: &Path, project: &ProjectContext, path: &str) -> FileGraph {
    let source = std::fs::read_to_string(root.join(path)).unwrap();
    PythonExtractor.extract(project, &RelPath::new(path), &source)
}

/// The `resolutionFacts` trailer of a bulk walk of `root`, after checking it
/// is the walk's last line and its only one.
fn bulk_facts(root: &Path) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_g-mesh-plugin-python"))
        .arg("--bulk-index")
        .arg(root)
        .output()
        .expect("the plugin binary runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<serde_json::Value> =
        stdout.lines().map(|line| serde_json::from_str(line).expect("every line is JSON")).collect();
    let (last, rest) = lines.split_last().expect("the walk wrote lines");
    assert!(rest.iter().all(|line| line.get("resolutionFacts").is_none()), "the trailer is written once");
    last["resolutionFacts"]
        .as_str()
        .unwrap_or_else(|| panic!("the last line is the trailer: {last}"))
        .to_string()
}

/// One import: the importer, its specifier, the target node's `nativeKind`
/// and name, and the scope of the placeholder it points at (none for an
/// `external_module`).
type Import = (String, Option<String>, String, String, Option<TargetScope>);

fn imports(graph: &FileGraph, importer: &str) -> Vec<Import> {
    graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Imports)
        .map(|edge| {
            let target =
                graph.nodes.iter().find(|node| node.id == edge.to_id).expect("an edge stays in its file");
            (
                importer.to_string(),
                edge.specifier.clone(),
                target.native_kind.clone().unwrap_or_default(),
                target.name.clone(),
                target.target.as_ref().map(|target| target.scope.clone()),
            )
        })
        .collect()
}

/// The files `delta` selects, among [`FILES`] and the importers of `stored`.
/// A target selector is matched against the placeholder's scope, which is
/// what an import is stored as pointing at while it is unlinked.
fn selected(delta: &ResolutionDelta, stored: &[Import]) -> BTreeSet<String> {
    let ResolutionDelta::Affected { files, imports: selectors } = delta else { return BTreeSet::new() };
    let mut chosen: BTreeSet<String> = FILES
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| files.iter().any(|scope| scope.contains(path)))
        .map(String::from)
        .collect();
    for (importer, specifier, _, _, scope) in stored {
        let hit = selectors.iter().any(|selector| {
            selector.importers.contains(importer)
                && match (&selector.by, scope) {
                    (ImportMatch::Specifier(matcher), _) => {
                        specifier.as_deref().is_some_and(|s| matcher.matches(s))
                    }
                    (
                        ImportMatch::Target { scope_kind: TargetScopeKind::Container, matcher },
                        Some(TargetScope::Container(key)),
                    ) => matcher.matches(key),
                    (
                        ImportMatch::Target { scope_kind: TargetScopeKind::File, matcher },
                        Some(TargetScope::File(path)),
                    ) => matcher.matches(path),
                    _ => false,
                }
        });
        if hit {
            chosen.insert(importer.clone());
        }
    }
    chosen
}

/// The bulk walk ends with the facts of the model it walked.
///
/// Control: return `None` from `PythonExtractor::resolution_facts`.
#[test]
fn the_bulk_walk_ends_with_the_resolution_facts() {
    let dir = project();
    let facts = bulk_facts(dir.path());
    assert_eq!(
        PyFacts::decode(&facts),
        Some(PyFacts::of(&load(dir.path()))),
        "the facts of the walked model"
    );
}

/// Adding the `other` root selects the two files it re-keys and
/// `src/pkg/a.py`, whose `import pkg2.util` named nothing of ours before; not
/// the other importers. Extracted again, that importer points at the module
/// under the new root instead of an external one.
///
/// Control: make `facts::delta` answer `Affected` with its file scopes and no
/// import selectors: `a.py` is not selected.
#[test]
fn an_added_root_selects_its_files_and_the_importers_it_resolves() {
    let dir = project();
    let facts = bulk_facts(dir.path());
    let before = load(dir.path());
    let stored: Vec<Import> =
        FILES.iter().flat_map(|(path, _)| imports(&extract(dir.path(), &before, path), path)).collect();
    let a_before = imports(&extract(dir.path(), &before, "src/pkg/a.py"), "src/pkg/a.py");
    assert_eq!(a_before.len(), 1, "{a_before:?}");
    assert_eq!(
        (a_before[0].2.as_str(), a_before[0].3.as_str()),
        ("external_module", "pkg2.util"),
        "{a_before:?}"
    );

    write(dir.path(), "pyproject.toml", TWO_ROOTS);
    let after = load(dir.path());
    let delta = PythonExtractor.resolution_delta(&facts, &after);
    assert_eq!(
        selected(&delta, &stored),
        BTreeSet::from(["other/pkg2/__init__.py", "other/pkg2/util.py", "src/pkg/a.py"].map(String::from)),
        "{delta:?}"
    );

    let a_after = imports(&extract(dir.path(), &after, "src/pkg/a.py"), "src/pkg/a.py");
    assert!(
        a_after.iter().any(|import| import.4 == Some(TargetScope::Container("pkg2.util".to_string()))),
        "the importer reaches the module under the new root: {a_after:?}"
    );
}

/// A version bump and a dependency edit answer `Unchanged`.
///
/// Control: drop the `old.roots == new.roots` check in `facts::delta`: this
/// answers `Affected`.
#[test]
fn a_pyproject_version_and_dependency_edit_answers_unchanged() {
    let dir = project();
    let facts = bulk_facts(dir.path());
    write(
        dir.path(),
        "pyproject.toml",
        &ONE_ROOT.replace("1.0.0", "1.0.1").replace("\"requests\"", "\"requests>=2\", \"attrs\""),
    );
    assert_eq!(PythonExtractor.resolution_delta(&facts, &load(dir.path())), ResolutionDelta::Unchanged);
}
