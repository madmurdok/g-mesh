//! Test support: a project written to a scratch directory and loaded the way
//! the plugin loads a real one, and compact renderings of a file's graph.

use std::collections::{BTreeMap, BTreeSet};

use g_mesh_plugin_sdk::wire::{EdgeKind, TargetKey, TargetScope, WireNode};
use g_mesh_plugin_sdk::{Extractor, FileGraph, RelPath};
use tempfile::TempDir;

use crate::extractor::GdExtractor;
use crate::project::ProjectContext;

/// Scripts on disk and the model [`ProjectContext::load`] built from them.
pub(crate) struct Fixture {
    _dir: TempDir,
    pub model: ProjectContext,
    sources: BTreeMap<String, String>,
}

impl Fixture {
    /// Writes `files` (index-relative path, text) and loads the project.
    pub fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("a scratch directory");
        for (path, text) in files {
            let target = dir.path().join(path);
            std::fs::create_dir_all(target.parent().expect("a file has a parent")).expect("mkdir");
            std::fs::write(&target, text).expect("write");
        }
        let model = ProjectContext::load(dir.path()).expect("the project loads");
        let sources = files.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect();
        Self { _dir: dir, model, sources }
    }

    /// The graph of the script `path` as written on disk.
    pub fn extract(&self, path: &str) -> FileGraph {
        let source = self.sources.get(path).unwrap_or_else(|| panic!("{path} is not in the fixture"));
        GdExtractor.extract(&self.model, &RelPath::new(path), source)
    }
}

/// The graph of one script alone in an empty project.
pub(crate) fn extract_alone(path: &str, source: &str) -> FileGraph {
    Fixture::new(&[(path, source)]).extract(path)
}

/// The node qualified `qualified_name`.
pub(crate) fn node<'g>(graph: &'g FileGraph, qualified_name: &str) -> &'g WireNode {
    graph
        .nodes
        .iter()
        .find(|node| node.qualified_name == qualified_name && node.target.is_none())
        .unwrap_or_else(|| panic!("no node {qualified_name} in {:?}", qualified_names(graph)))
}

/// `native_kind` and qualified name of every declaration, in stream order.
pub(crate) fn qualified_names(graph: &FileGraph) -> Vec<String> {
    graph
        .nodes
        .iter()
        .filter(|node| node.target.is_none() && node.native_kind.as_deref() != Some("external_module"))
        .map(|node| format!("{}:{}", node.native_kind.as_deref().unwrap_or("file"), node.qualified_name))
        .collect()
}

/// What an edge points at: a declaration's qualified name, a placeholder as
/// `<file>::<key>` (a module placeholder as `<file>`), an external module as
/// `external:<specifier>`.
fn target_text(node: &WireNode) -> String {
    if node.native_kind.as_deref() == Some("external_module") {
        return format!("external:{}", node.name);
    }
    match &node.target {
        Some(target) => {
            let TargetScope::File(file) = &target.scope else { return node.qualified_name.clone() };
            match (&target.key, node.native_kind.as_deref()) {
                (_, Some("resolved_module")) => file.clone(),
                (TargetKey::Name(key) | TargetKey::QualifiedName(key), _) => format!("{file}::{key}"),
            }
        }
        None => node.qualified_name.clone(),
    }
}

/// Every edge of `kind` as `<from qualified name> -> <target>`.
pub(crate) fn edges(graph: &FileGraph, kind: EdgeKind) -> BTreeSet<String> {
    let by_id: BTreeMap<&str, &WireNode> = graph.nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    graph
        .edges
        .iter()
        .filter(|edge| edge.kind == kind)
        .map(|edge| {
            let from = by_id[edge.from_id.as_str()];
            let to = by_id[edge.to_id.as_str()];
            format!("{} -> {}", from.qualified_name, target_text(to))
        })
        .collect()
}

/// The specifiers of the `IMPORTS` edges, per target.
pub(crate) fn imports(graph: &FileGraph) -> BTreeSet<String> {
    let by_id: BTreeMap<&str, &WireNode> = graph.nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    graph
        .edges
        .iter()
        .filter(|edge| edge.kind == EdgeKind::Imports)
        .map(|edge| {
            format!(
                "{} [{}]",
                target_text(by_id[edge.to_id.as_str()]),
                edge.specifier.as_deref().unwrap_or("")
            )
        })
        .collect()
}

/// The names of the untyped receiver calls the node qualified
/// `qualified_name` reports.
pub(crate) fn untyped_calls(graph: &FileGraph, qualified_name: &str) -> Vec<String> {
    node(graph, qualified_name).untyped_calls.clone()
}
