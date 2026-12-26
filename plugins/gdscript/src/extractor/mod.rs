//! The structural extractor: one `.gd` file's bytes to its graph.
//!
//! Each file is its own `File` node; a file with a parse error is marked as
//! having syntax errors and keeps whatever graph was extracted.

use g_mesh_plugin_sdk::{CharColumns, Extractor, FileGraph, FileGraphBuilder, RelPath};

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
        let mut graph = FileGraphBuilder::new(LANGUAGE, ENGINE, path);
        graph.file_node(CharColumns::new(source).file_range());
        if parse(source).is_some_and(|tree| tree.root_node().has_error()) {
            graph.mark_syntax_errors();
        }
        graph.finish()
    }
}

#[cfg(test)]
mod tests;
