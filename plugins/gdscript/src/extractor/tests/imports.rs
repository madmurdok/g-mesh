//! `imports::emit_imports`: dependencies and inheritance edges.

use std::collections::BTreeSet;

use g_mesh_plugin_sdk::wire::EdgeKind;

use crate::testing::{edges, imports, Fixture};

const GODOT: (&str, &str) =
    ("game/project.godot", "config_version=5\n\n[autoload]\n\nEvents=\"*res://autoload/events.gd\"\n");

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn project() -> Fixture {
    Fixture::new(&[
        GODOT,
        ("game/autoload/events.gd", "extends Node\n\nfunc notify():\n\tpass\n"),
        ("game/sim/enemy.gd", "class_name Enemy\nextends Node2D\n"),
        (
            "game/sim/boss.gd",
            "class_name Boss\nextends Enemy\n\nconst Loot = preload(\"res://sim/loot.gd\")\n",
        ),
        ("game/sim/loot.gd", "extends RefCounted\n"),
        ("game/world/grid.gd", "class_name Grid\nextends Node\n"),
        ("game/sim/by_path.gd", "extends \"res://sim/boss.gd\"\n"),
        ("game/sim/by_relative.gd", "extends \"boss.gd\"\n"),
    ])
}

#[test]
fn extends_a_class_name_is_an_import_and_a_supertype_edge_from_subtype_to_parent() {
    let graph = project().extract("game/sim/boss.gd");
    assert_eq!(edges(&graph, EdgeKind::SupertypeOf), set(&["Boss -> game/sim/enemy.gd::Enemy"]));
    assert!(imports(&graph).contains("game/sim/enemy.gd [Enemy]"), "{:?}", imports(&graph));
}

#[test]
fn extends_a_path_is_an_import_and_a_supertype_edge_whether_absolute_or_relative() {
    let fixture = project();
    for script in ["game/sim/by_path.gd", "game/sim/by_relative.gd"] {
        let graph = fixture.extract(script);
        let own = format!("res://sim/{}", script.rsplit('/').next().unwrap());
        assert_eq!(
            edges(&graph, EdgeKind::SupertypeOf),
            set(&[&format!("{own} -> game/sim/boss.gd::Boss")]),
            "{script}"
        );
        let imported = imports(&graph);
        assert!(imported.iter().any(|row| row.starts_with("game/sim/boss.gd [")), "{script}: {imported:?}");
    }
}

#[test]
fn preload_and_load_with_a_literal_path_import_it_resolved_against_the_godot_root_or_the_script() {
    let fixture = Fixture::new(&[
        GODOT,
        ("game/sim/loot.gd", "extends RefCounted\n"),
        ("game/world/grid.gd", "extends Node\n"),
        (
            "game/sim/boss.gd",
            "extends Node\n\nconst Loot = preload(\"res://sim/loot.gd\")\n\nfunc f():\n\tvar g = load(\"../world/grid.gd\")\n",
        ),
    ]);
    let graph = fixture.extract("game/sim/boss.gd");
    assert_eq!(
        imports(&graph),
        set(&["game/sim/loot.gd [res://sim/loot.gd]", "game/world/grid.gd [../world/grid.gd]"])
    );
}

#[test]
fn a_path_that_escapes_the_project_is_external_a_scene_is_imported_and_another_resource_draws_nothing() {
    let fixture = Fixture::new(&[
        GODOT,
        (
            "game/sim/boss.gd",
            "extends Node\n\nconst Out = preload(\"../../elsewhere/x.gd\")\nvar tex = preload(\"res://art/boss.png\")\nvar scene = load(\"res://scenes/boss.tscn\")\n",
        ),
    ]);
    let graph = fixture.extract("game/sim/boss.gd");
    assert_eq!(
        imports(&graph),
        set(&[
            "external:../../elsewhere/x.gd [../../elsewhere/x.gd]",
            "game/scenes/boss.tscn [res://scenes/boss.tscn]",
        ])
    );
}

#[test]
fn a_mentioned_class_name_or_autoload_is_a_dependency() {
    let source =
        "extends Node\n\nvar cell: Grid\n\nfunc f(e: Enemy):\n\tEvents.notify()\n\tprint(e is Boss)\n";
    let mut files: Vec<(&str, &str)> = vec![GODOT];
    files.extend([
        ("game/autoload/events.gd", "extends Node\n\nfunc notify():\n\tpass\n"),
        ("game/sim/enemy.gd", "class_name Enemy\n"),
        ("game/sim/boss.gd", "class_name Boss\n"),
        ("game/world/grid.gd", "class_name Grid\n"),
        ("game/use.gd", source),
    ]);
    let graph = Fixture::new(&files).extract("game/use.gd");
    assert_eq!(
        imports(&graph),
        set(&[
            "game/autoload/events.gd [Events]",
            "game/sim/enemy.gd [Enemy]",
            "game/sim/boss.gd [Boss]",
            "game/world/grid.gd [Grid]",
        ])
    );
}

#[test]
fn an_inner_class_shadows_a_global_class_name() {
    let fixture = Fixture::new(&[
        GODOT,
        ("game/world/grid.gd", "class_name Grid\n"),
        ("game/use.gd", "extends Node\n\nclass Grid:\n\tvar cells := 0\n\nvar g := Grid.new()\n"),
    ]);
    assert_eq!(imports(&fixture.extract("game/use.gd")), set(&[]));
}

#[test]
fn an_inner_class_extending_a_sibling_resolves_inside_the_file() {
    let source = "class_name Outer\nextends Node\n\nclass Phase:\n\tvar index := 0\n\nclass Final extends Phase:\n\tvar rage := true\n";
    let graph = Fixture::new(&[("a.gd", source)]).extract("a.gd");
    assert_eq!(edges(&graph, EdgeKind::SupertypeOf), set(&["Outer.Final -> Outer.Phase"]));
    assert_eq!(imports(&graph), set(&[]));
}

#[test]
fn an_inner_class_extending_a_project_class_points_at_that_class() {
    let fixture = Fixture::new(&[
        ("enemy.gd", "class_name Enemy\n"),
        ("a.gd", "extends Node\n\nclass Minion extends Enemy:\n\tpass\n"),
    ]);
    let graph = fixture.extract("a.gd");
    assert_eq!(edges(&graph, EdgeKind::SupertypeOf), set(&["res://a.gd.Minion -> enemy.gd::Enemy"]));
}

#[test]
fn an_engine_class_draws_no_import_and_no_supertype() {
    let graph = Fixture::new(&[(
        "a.gd",
        "class_name A\nextends Node2D\n\nvar sprite: Sprite2D\n\nfunc f(v: Vector2i):\n\tadd_child(Node.new())\n",
    )])
    .extract("a.gd");
    assert!(graph.edges.iter().all(|edge| !matches!(edge.kind, EdgeKind::Imports | EdgeKind::SupertypeOf)));
}

#[test]
fn extends_a_scene_path_is_not_a_script_and_draws_no_edge() {
    let fixture = Fixture::new(&[
        GODOT,
        ("game/ui/hud.tscn", "[gd_scene format=3]\n\n[node name=\"Hud\" type=\"Node\"]\n"),
        ("game/ui/by_scene.gd", "extends \"res://ui/hud.tscn\"\n"),
    ]);
    let graph = fixture.extract("game/ui/by_scene.gd");
    assert_eq!(edges(&graph, EdgeKind::SupertypeOf), set(&[]));
    assert_eq!(imports(&graph), set(&[]));
}
