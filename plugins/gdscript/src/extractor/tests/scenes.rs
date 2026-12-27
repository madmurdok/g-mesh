//! `scene::emit_scene`: a scene's edges, design note section 9.4.

use std::collections::BTreeSet;

use g_mesh_plugin_sdk::wire::EdgeKind;

use crate::testing::{edges, imports, Fixture};

const GODOT: (&str, &str) = ("game/project.godot", "");
const BASE: (&str, &str) =
    ("game/base.gd", "class_name Base\nextends Control\n\nsignal closed\n\nfunc _on_closed():\n\tpass\n");
const ROW_GD: (&str, &str) =
    ("game/row.gd", "class_name Row\nextends HBoxContainer\n\nsignal chosen\n\nfunc _on_pick():\n\tpass\n");
const ROW_TSCN: (&str, &str) = (
    "game/row.tscn",
    "[ext_resource type=\"Script\" path=\"res://row.gd\" id=\"1\"]\n\n[node name=\"Row\" type=\"HBoxContainer\"]\nscript = ExtResource(\"1\")\n\n[node name=\"Start\" type=\"Button\" parent=\".\"]\n",
);
const HUD_GD: (&str, &str) = ("game/hud.gd", "extends Base\n\nfunc _on_row_chosen():\n\tpass\n");
const KID_GD: (&str, &str) = ("game/kid.gd", "class_name Kid\nextends Label\n\nfunc _on_input():\n\tpass\n");

const HUD_TSCN: &str = "[gd_scene format=3]

[ext_resource type=\"Script\" path=\"res://hud.gd\" id=\"1_hud\"]
[ext_resource type=\"PackedScene\" path=\"res://row.tscn\" id=\"2_row\"]
[ext_resource type=\"Script\" path=\"kid.gd\" id=\"3\"]

[node name=\"HUD\" type=\"Control\"]
script = ExtResource(\"1_hud\")

[node name=\"Kid\" type=\"Label\" parent=\".\"]
script = ExtResource(\"3\")

[node name=\"Row\" parent=\".\" instance=ExtResource(\"2_row\")]

[connection signal=\"chosen\" from=\"Row\" to=\".\" method=\"_on_row_chosen\"]
[connection signal=\"pressed\" from=\"Row/Start\" to=\"Row\" method=\"_on_pick\"]
[connection signal=\"gui_input\" from=\"Kid\" to=\"Kid\" method=\"_on_input\"]
[connection signal=\"visibility_changed\" from=\".\" to=\".\" method=\"_on_closed\"]
[connection signal=\"resized\" from=\".\" to=\".\" method=\"hide\"]
[connection signal=\"ready\" from=\".\" to=\".\" method=\"_on_missing\"]
";

fn hud() -> Fixture {
    Fixture::new(&[GODOT, BASE, ROW_GD, ROW_TSCN, HUD_GD, KID_GD, ("game/hud.tscn", HUD_TSCN)])
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn an_attachment_references_the_script_class_with_or_without_class_name_and_imports_its_file() {
    let graph = hud().extract("game/hud.tscn");
    let references = edges(&graph, EdgeKind::References);
    assert!(references.contains("game/hud.tscn -> game/hud.gd::res://hud.gd"), "{references:?}");
    assert!(references.contains("game/hud.tscn -> game/kid.gd::Kid"), "{references:?}");
    let imports = imports(&graph);
    assert!(imports.contains("game/hud.gd [res://hud.gd]"), "{imports:?}");
    assert!(imports.contains("game/kid.gd [kid.gd]"), "{imports:?}");
}

#[test]
fn an_instance_imports_the_instanced_scene() {
    let imports = imports(&hud().extract("game/hud.tscn"));
    assert!(imports.contains("game/row.tscn [res://row.tscn]"), "{imports:?}");
}

#[test]
fn a_handler_is_found_on_the_root_a_scripted_child_an_instanced_node_and_through_extends() {
    let references = edges(&hud().extract("game/hud.tscn"), EdgeKind::References);
    for expected in [
        // to="." with the root's own script
        "game/hud.tscn -> game/hud.gd::res://hud.gd._on_row_chosen",
        // a child with its own script
        "game/hud.tscn -> game/kid.gd::Kid._on_input",
        // an instanced sub-scene node: its root script
        "game/hud.tscn -> game/row.gd::Row._on_pick",
        // declared by the base class of the root's script
        "game/hud.tscn -> game/base.gd::Base._on_closed",
    ] {
        assert!(references.contains(expected), "{expected} missing from {references:?}");
    }
}

#[test]
fn an_engine_method_and_a_stale_handler_draw_no_edge() {
    let references = edges(&hud().extract("game/hud.tscn"), EdgeKind::References);
    assert!(
        !references.iter().any(|edge| edge.contains("hide") || edge.contains("_on_missing")),
        "{references:?}"
    );
}

#[test]
fn a_connection_references_its_signal_when_a_project_script_declares_it_and_not_an_engine_signal() {
    let references = edges(&hud().extract("game/hud.tscn"), EdgeKind::References);
    assert!(references.contains("game/hud.tscn -> game/row.gd::Row.chosen"), "{references:?}");
    // `closed` is declared by Base but wired by no connection here.
    assert!(!references.iter().any(|edge| edge.ends_with("Base.closed")), "{references:?}");
    for engine in ["pressed", "gui_input", "visibility_changed", "resized", "ready"] {
        assert!(
            !references.iter().any(|edge| edge.ends_with(&format!(".{engine}"))),
            "{engine} must have no edge: {references:?}"
        );
    }
}

#[test]
fn a_signal_declared_by_a_base_class_of_the_emitting_script_is_referenced() {
    let scene = "[ext_resource type=\"Script\" path=\"res://hud.gd\" id=\"1\"]\n\n[node name=\"HUD\" type=\"Control\"]\nscript = ExtResource(\"1\")\n\n[connection signal=\"closed\" from=\".\" to=\".\" method=\"_on_row_chosen\"]\n";
    let fixture = Fixture::new(&[GODOT, BASE, HUD_GD, ("game/s.tscn", scene)]);
    let references = edges(&fixture.extract("game/s.tscn"), EdgeKind::References);
    assert!(references.contains("game/s.tscn -> game/base.gd::Base.closed"), "{references:?}");
}

#[test]
fn a_handler_of_an_inherited_scene_is_found_in_its_base_scene() {
    let child = "[ext_resource type=\"PackedScene\" path=\"res://row.tscn\" id=\"1\"]\n\n[node name=\"Row2\" instance=ExtResource(\"1\")]\n\n[connection signal=\"pressed\" from=\"Start\" to=\".\" method=\"_on_pick\"]\n";
    let fixture = Fixture::new(&[GODOT, ROW_GD, ROW_TSCN, ("game/row2.tscn", child)]);
    let references = edges(&fixture.extract("game/row2.tscn"), EdgeKind::References);
    assert!(references.contains("game/row2.tscn -> game/row.gd::Row._on_pick"), "{references:?}");
}

#[test]
fn a_header_written_inside_a_multi_line_string_is_not_read() {
    let scene = "[ext_resource type=\"Script\" path=\"res://hud.gd\" id=\"1\"]\n\n[node name=\"HUD\" type=\"Label\"]\nscript = ExtResource(\"1\")\ntext = \"a\n[connection signal=\\\"x\\\" from=\\\".\\\" to=\\\".\\\" method=\\\"_on_row_chosen\\\"]\n\"\n";
    let fixture = Fixture::new(&[GODOT, BASE, HUD_GD, ("game/s.tscn", scene)]);
    let graph = fixture.extract("game/s.tscn");
    let references = edges(&graph, EdgeKind::References);
    assert!(!references.iter().any(|edge| edge.contains("_on_row_chosen")), "{references:?}");
    assert!(!graph.nodes[0].has_syntax_errors);
}

#[test]
fn a_truncated_scene_keeps_the_records_before_the_break_and_is_marked() {
    let scene = format!("{HUD_TSCN}[node name=\"Cut\" type=\"Label\" parent=\".\"]\ntext = \"never closed\n");
    let fixture = Fixture::new(&[GODOT, BASE, ROW_GD, ROW_TSCN, HUD_GD, KID_GD, ("game/cut.tscn", &scene)]);
    let graph = fixture.extract("game/cut.tscn");
    assert!(graph.nodes[0].has_syntax_errors);
    let references = edges(&graph, EdgeKind::References);
    assert!(references.contains("game/cut.tscn -> game/kid.gd::Kid._on_input"), "{references:?}");
    assert!(imports(&graph).contains("game/row.tscn [res://row.tscn]"));
}

#[test]
fn a_header_cut_off_mid_line_marks_the_scene_and_drops_only_that_record() {
    let scene = "[ext_resource type=\"Script\" path=\"res://hud.gd\" id=\"1\"]\n\n[node name=\"HUD\" type=\"Control\"]\nscript = ExtResource(\"1\")\n\n[connection signal=\"x\" from=\".\" to=\".\" meth";
    let fixture = Fixture::new(&[GODOT, BASE, HUD_GD, ("game/s.tscn", scene)]);
    let graph = fixture.extract("game/s.tscn");
    assert!(graph.nodes[0].has_syntax_errors);
    assert!(imports(&graph).contains("game/hud.gd [res://hud.gd]"));
}

#[test]
fn an_instance_cycle_ends_and_still_emits_the_scene_s_own_edges() {
    let a = "[ext_resource type=\"PackedScene\" path=\"res://b.tscn\" id=\"1\"]\n\n[node name=\"A\" type=\"Node\"]\n\n[node name=\"B\" parent=\".\" instance=ExtResource(\"1\")]\n\n[connection signal=\"s\" from=\"B/A/B/A/B/Deep\" to=\"B/A/B/A/B/Deep\" method=\"m\"]\n";
    let b = "[ext_resource type=\"PackedScene\" path=\"res://a.tscn\" id=\"1\"]\n\n[node name=\"B\" type=\"Node\"]\n\n[node name=\"A\" parent=\".\" instance=ExtResource(\"1\")]\n";
    let fixture = Fixture::new(&[GODOT, ("game/a.tscn", a), ("game/b.tscn", b)]);
    let graph = fixture.extract("game/a.tscn");
    assert!(imports(&graph).contains("game/b.tscn [res://b.tscn]"));
    assert!(edges(&graph, EdgeKind::References).is_empty());
}

#[test]
fn a_connection_in_scenes_that_root_instance_each_other_draws_no_edge_and_returns() {
    let a = "[ext_resource type=\"PackedScene\" path=\"res://b.tscn\" id=\"1\"]\n\n[node name=\"A\" instance=ExtResource(\"1\")]\n\n[node name=\"Kid\" parent=\".\"]\n\n[connection signal=\"s\" from=\"Kid\" to=\".\" method=\"m\"]\n\n[connection signal=\"s\" from=\"Kid\" to=\"Missing\" method=\"m\"]\n";
    let b = "[ext_resource type=\"PackedScene\" path=\"res://a.tscn\" id=\"1\"]\n\n[node name=\"B\" instance=ExtResource(\"1\")]\n";
    let graph = std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let fixture = Fixture::new(&[GODOT, ("game/a.tscn", a), ("game/b.tscn", b)]);
            let _ = sender.send(edges(&fixture.extract("game/a.tscn"), EdgeKind::References));
        });
        receiver.recv_timeout(std::time::Duration::from_secs(5)).expect("the extraction did not return")
    });
    assert!(graph.is_empty());
}

#[test]
fn a_scene_with_no_edges_has_only_its_file_node() {
    let fixture =
        Fixture::new(&[GODOT, ("game/s.tscn", "[gd_scene format=3]\n\n[node name=\"N\" type=\"Node\"]\n")]);
    let graph = fixture.extract("game/s.tscn");
    assert_eq!(edges(&graph, EdgeKind::References), set(&[]));
    assert_eq!(imports(&graph), set(&[]));
}
