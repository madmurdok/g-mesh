//! The structural extractor: one `.gd` file's bytes to its graph.
//!
//! Each file is its own `File` node, defining the script class and its
//! members ([`decls`]). A file with a parse error is marked as having syntax
//! errors and keeps whatever graph was extracted.

mod decls;

use g_mesh_plugin_sdk::wire::NodeKind;
use g_mesh_plugin_sdk::{
    CharColumns, Extractor, FileGraph, FileGraphBuilder, GraphEmitter, NodeSpec, RelPath,
};

use crate::syntax::parse;
use crate::{ENGINE, LANGUAGE};

/// The [`Extractor`] this binary registers with the SDK's `run` loop.
pub struct GdExtractor;

impl Extractor for GdExtractor {
    const LANGUAGE: &'static str = LANGUAGE;
    type Project = ();

    fn load_project(&self, _root: &std::path::Path) -> anyhow::Result<()> {
        Ok(())
    }

    fn extract(&self, _project: &(), path: &RelPath, source: &str) -> FileGraph {
        let columns = CharColumns::new(source);
        let graph = FileGraphBuilder::new(LANGUAGE, ENGINE, path);
        let file_name = path.as_str().rsplit('/').next().unwrap_or(path.as_str());
        let file = NodeSpec::new(NodeKind::File, file_name, path.as_str(), columns.file_range());
        let mut emitter = GraphEmitter::new(graph, path, file);
        if let Some(tree) = parse(source) {
            let root = tree.root_node();
            // `res://` paths are taken against the index root.
            decls::declare_file(&mut emitter, &columns, path, "", root, source);
            if root.has_error() {
                emitter.mark_syntax_errors();
            }
        }
        emitter.finish()
    }
}

#[cfg(test)]
mod tests;
