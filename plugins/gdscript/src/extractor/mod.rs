//! The structural extractor: one `.gd` or `.tscn` file's bytes to its graph.
//!
//! Each file is its own `File` node, defining the script class and its
//! members ([`decls`]), with its imports and supertypes ([`imports`]) and
//! its calls, references and signal uses ([`bodies`], typed by [`types`]),
//! resolved against the [`ProjectContext`]. A file with a parse error is
//! marked as having syntax errors and keeps whatever graph was extracted. A
//! file under a `.gdignore` directory, invisible to Godot, is its bare
//! `File` node. A scene (`.tscn`) is its `File` node with the edges of its
//! script attachments, instanced scenes and connections ([`scene`]).

mod bodies;
mod decls;
mod imports;
mod scene;
mod types;

use g_mesh_plugin_sdk::wire::{NodeKind, ResolutionDelta};
use g_mesh_plugin_sdk::{
    CharColumns, Extractor, FileGraph, FileGraphBuilder, GraphEmitter, NodeSpec, RelPath,
};

use crate::project::{facts, ProjectContext, ScriptFacts};
use crate::syntax::parse;
use crate::{ENGINE, LANGUAGE};

/// The [`Extractor`] this binary registers with the SDK's `run` loop.
pub struct GdExtractor;

pub use bodies::CallCensus;

impl GdExtractor {
    /// The graph of `path` and how its call sites were settled, for
    /// measuring the extractor on a real project.
    pub fn extract_with_census(
        &self,
        project: &ProjectContext,
        path: &RelPath,
        source: &str,
    ) -> (FileGraph, CallCensus) {
        let columns = CharColumns::new(source);
        let graph = FileGraphBuilder::new(LANGUAGE, ENGINE, path);
        let file_name = path.as_str().rsplit('/').next().unwrap_or(path.as_str());
        let file = NodeSpec::new(NodeKind::File, file_name, path.as_str(), columns.file_range());
        let mut emitter = GraphEmitter::new(graph, path, file);
        emitter.graph_mut().record_untyped_receiver_calls();
        let mut census = CallCensus::default();
        if project.is_ignored(path.as_str()) {
            return (emitter.finish(), census);
        }
        if path.as_str().ends_with(".tscn") {
            scene::emit_scene(&mut emitter, &columns, project, path.as_str(), source);
            return (emitter.finish(), census);
        }
        if let Some(tree) = parse(source) {
            let root = tree.root_node();
            let res_root = match project.res_root(path.as_str()) {
                "" => String::new(),
                dir => format!("{dir}/"),
            };
            let classes = decls::declare_file(&mut emitter, &columns, path, &res_root, root, source);
            imports::emit_imports(&mut emitter, &columns, project, path, root, source, &classes);
            let own = ScriptFacts::of_tree(path.as_str(), root, source, project.res_root(path.as_str()));
            let resolver = types::Resolver::new(project, path.as_str(), &own);
            census = bodies::emit_bodies(&mut emitter, &columns, &resolver, path.as_str(), source, &classes);
            if root.has_error() {
                emitter.mark_syntax_errors();
            }
        }
        (emitter.finish(), census)
    }
}

impl Extractor for GdExtractor {
    const LANGUAGE: &'static str = LANGUAGE;
    type Project = ProjectContext;

    fn load_project(&self, root: &std::path::Path) -> anyhow::Result<ProjectContext> {
        ProjectContext::load(root)
    }

    /// Re-reads the script's class facts; when they changed, names its
    /// subclasses (transitively), the scripts that mention any of their
    /// class or autoload names or name any of their paths, and the scenes
    /// naming any of those. A scene's changed facts name the scenes naming
    /// it, transitively.
    fn source_changed(
        &self,
        project: &mut ProjectContext,
        path: &RelPath,
        source: Option<&str>,
    ) -> Option<ResolutionDelta> {
        project.source_changed(path, source)
    }

    /// The Godot roots, the autoloads and the `.gdignore` directories.
    fn resolution_facts(&self, project: &ProjectContext) -> Option<String> {
        Some(facts::GdFacts::of(project).encode())
    }

    /// What a `project.godot` or `.gdignore` save changed.
    fn resolution_delta(&self, previous: &str, project: &ProjectContext) -> ResolutionDelta {
        facts::resolution_delta(previous, project)
    }

    fn extract(&self, project: &ProjectContext, path: &RelPath, source: &str) -> FileGraph {
        self.extract_with_census(project, path, source).0
    }
}

#[cfg(test)]
mod tests;
