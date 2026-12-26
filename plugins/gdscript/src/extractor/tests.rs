use g_mesh_plugin_sdk::{Extractor, FileGraph, RelPath};

use super::GdExtractor;
use crate::project::ProjectContext;

fn extract(source: &str) -> FileGraph {
    GdExtractor.extract(&ProjectContext::default(), &RelPath::new("scripts/player.gd"), source)
}

#[test]
fn a_file_is_its_own_file_node() {
    let graph = extract("extends Node\n\nfunc _ready():\n\tpass\n");
    assert_eq!(graph.nodes[0].kind, g_mesh_plugin_sdk::wire::NodeKind::File, "{:?}", graph.nodes);
    assert_eq!(graph.nodes[0].qualified_name, "scripts/player.gd");
    assert!(!graph.nodes[0].has_syntax_errors);
}

#[test]
fn a_parse_error_marks_the_file() {
    let graph = extract("func (:\n");
    assert!(graph.nodes[0].has_syntax_errors);
}
