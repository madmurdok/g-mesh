//! The structural extractor: one `.gd` file's bytes to its graph.
//!
//! Each file is its own `File` node, defining the script class and its
//! members ([`decls`]), with its imports and supertypes ([`imports`]),
//! resolved against the [`ProjectContext`]. A file with a parse error is
//! marked as having syntax errors and keeps whatever graph was extracted.

mod decls;
mod imports;

use g_mesh_plugin_sdk::wire::{NodeKind, ResolutionDelta};
use g_mesh_plugin_sdk::{
    CharColumns, Extractor, FileGraph, FileGraphBuilder, GraphEmitter, NodeSpec, RelPath,
};

use crate::project::{facts, ProjectContext};
use crate::syntax::parse;
use crate::{ENGINE, LANGUAGE};

/// The [`Extractor`] this binary registers with the SDK's `run` loop.
pub struct GdExtractor;

impl Extractor for GdExtractor {
    const LANGUAGE: &'static str = LANGUAGE;
    type Project = ProjectContext;

    fn load_project(&self, root: &std::path::Path) -> anyhow::Result<ProjectContext> {
        ProjectContext::load(root)
    }

    /// Re-reads the script's class facts; names the scripts that mention its
    /// old or new `class_name`, or name its path, when they changed.
    fn source_changed(
        &self,
        project: &mut ProjectContext,
        path: &RelPath,
        source: Option<&str>,
    ) -> Option<ResolutionDelta> {
        project.source_changed(path, source)
    }

    /// The Godot roots and the autoloads.
    fn resolution_facts(&self, project: &ProjectContext) -> Option<String> {
        Some(facts::GdFacts::of(project).encode())
    }

    /// What a `project.godot` save changed.
    fn resolution_delta(&self, previous: &str, project: &ProjectContext) -> ResolutionDelta {
        facts::resolution_delta(previous, project)
    }

    fn extract(&self, project: &ProjectContext, path: &RelPath, source: &str) -> FileGraph {
        let columns = CharColumns::new(source);
        let graph = FileGraphBuilder::new(LANGUAGE, ENGINE, path);
        let file_name = path.as_str().rsplit('/').next().unwrap_or(path.as_str());
        let file = NodeSpec::new(NodeKind::File, file_name, path.as_str(), columns.file_range());
        let mut emitter = GraphEmitter::new(graph, path, file);
        if let Some(tree) = parse(source) {
            let root = tree.root_node();
            let res_root = match project.res_root(path.as_str()) {
                "" => String::new(),
                dir => format!("{dir}/"),
            };
            let classes = decls::declare_file(&mut emitter, &columns, path, &res_root, root, source);
            imports::emit_imports(&mut emitter, &columns, project, path, root, source, &classes);
            if root.has_error() {
                emitter.mark_syntax_errors();
            }
        }
        emitter.finish()
    }
}

#[cfg(test)]
mod tests;
