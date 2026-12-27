use g_mesh_plugin_sdk::wire::NodeKind;

use crate::testing::extract_alone;

mod calls;
mod decls;
mod imports;
mod robustness;
mod scenes;

#[test]
fn a_file_is_its_own_file_node() {
    let graph = extract_alone("scripts/player.gd", "extends Node\n\nfunc _ready():\n\tpass\n");
    assert_eq!(graph.nodes[0].kind, NodeKind::File, "{:?}", graph.nodes);
    assert_eq!(graph.nodes[0].qualified_name, "scripts/player.gd");
    assert!(!graph.nodes[0].has_syntax_errors);
}

/// A parse error marks the file's nodes and keeps the declarations before it.
#[test]
fn a_parse_error_marks_the_file_and_keeps_what_parsed() {
    let graph = extract_alone("scripts/player.gd", "class_name Player\n\nfunc ok():\n\tpass\n\nfunc (:\n");
    assert!(graph.nodes[0].has_syntax_errors);
    assert!(graph.nodes.iter().any(|node| node.qualified_name == "Player.ok"), "{:?}", graph.nodes);
}
