//! The project model: Godot roots, `res://` resolution, the class table,
//! autoloads, and what a save selects for re-extraction.

use std::collections::BTreeSet;

use g_mesh_plugin_sdk::wire::ResolutionDelta;
use g_mesh_plugin_sdk::{Extractor, RelPath};

use super::{facts, godot, ProjectContext};
use crate::extractor::GdExtractor;
use crate::syntax::ResourcePath;
use crate::testing::Fixture;

fn script(path: &str) -> ResourcePath {
    ResourcePath::Script(path.to_string())
}

fn affected(delta: Option<ResolutionDelta>) -> BTreeSet<String> {
    match delta {
        Some(ResolutionDelta::Affected { files, .. }) => files.into_iter().map(|scope| scope.under).collect(),
        other => panic!("expected Affected, got {other:?}"),
    }
}

fn changed(model: &mut ProjectContext, path: &str, source: Option<&str>) -> Option<ResolutionDelta> {
    model.source_changed(&RelPath::new(path), source)
}

#[test]
fn the_nearest_project_godot_decides_the_res_root() {
    let fixture = Fixture::new(&[
        ("project.godot", ""),
        ("game/project.godot", ""),
        ("game/sub/project.godot", ""),
        ("a.gd", ""),
        ("game/b.gd", ""),
        ("game/sub/c.gd", ""),
        ("gamex/d.gd", ""),
    ]);
    let roots: Vec<&str> = ["a.gd", "game/b.gd", "game/sub/c.gd", "gamex/d.gd"]
        .iter()
        .map(|path| fixture.model.res_root(path))
        .collect();
    assert_eq!(roots, ["", "game", "game/sub", ""]);
    let alone = Fixture::new(&[("a.gd", "")]);
    assert_eq!(alone.model.res_root("a.gd"), "");
}

#[test]
fn res_is_resolved_against_the_godot_root_and_a_relative_path_against_the_script() {
    let fixture = Fixture::new(&[("game/project.godot", ""), ("game/sim/x.gd", "")]);
    let resolve = |spec: &str| fixture.model.resolve_resource(spec, "game/sim/x.gd");
    assert_eq!(resolve("res://world/grid.gd"), script("game/world/grid.gd"));
    assert_eq!(resolve("boss.gd"), script("game/sim/boss.gd"));
    assert_eq!(resolve("../world/grid.gd"), script("game/world/grid.gd"));
}

#[test]
fn a_path_escaping_the_project_is_outside_and_a_non_script_or_foreign_scheme_names_no_script() {
    let fixture = Fixture::new(&[("game/project.godot", ""), ("game/sim/x.gd", "")]);
    let resolve = |spec: &str| fixture.model.resolve_resource(spec, "game/sim/x.gd");
    assert_eq!(resolve("../../other/y.gd"), ResourcePath::Outside);
    assert_eq!(resolve("res://../y.gd"), ResourcePath::Outside);
    assert_eq!(resolve("/abs/y.gd"), ResourcePath::Outside);
    assert_eq!(resolve("res://art/a.png"), ResourcePath::NotScript);
    assert_eq!(resolve("res://scenes/a.tscn"), ResourcePath::Scene("game/scenes/a.tscn".to_string()));
    assert_eq!(resolve("uid://abc"), ResourcePath::NotScript);
}

#[test]
fn res_case_is_folded_only_on_a_case_insensitive_volume() {
    let mut fixture =
        Fixture::new(&[("game/project.godot", ""), ("game/Sim/Boss.gd", ""), ("game/x.gd", "")]);
    fixture.model.folds_case = false;
    assert_eq!(fixture.model.resolve_resource("res://sim/boss.gd", "game/x.gd"), script("game/sim/boss.gd"));
    fixture.model.folds_case = true;
    assert_eq!(fixture.model.resolve_resource("res://sim/boss.gd", "game/x.gd"), script("game/Sim/Boss.gd"));
    assert_eq!(fixture.model.resolve_resource("res://Sim/Boss.gd", "game/x.gd"), script("game/Sim/Boss.gd"));
}

#[test]
fn a_class_name_two_scripts_declare_names_neither() {
    let fixture = Fixture::new(&[
        ("a.gd", "class_name Dup\n"),
        ("b.gd", "class_name Dup\n"),
        ("c.gd", "class_name Single\n"),
    ]);
    assert_eq!(fixture.model.class_script("", "Dup"), None);
    assert_eq!(fixture.model.class_script("", "Single"), Some("c.gd"));
}

#[test]
fn a_gdignore_directory_is_out_of_the_class_table_and_its_scripts_are_bare_file_nodes() {
    let fixture = Fixture::new(&[
        ("hidden/.gdignore", ""),
        ("hidden/secret.gd", "class_name Secret\nextends Node\n\nfunc f():\n\tpass\n"),
        ("user.gd", "extends Node\n\nvar s: Secret\n"),
    ]);
    assert!(fixture.model.is_ignored("hidden/secret.gd"));
    assert_eq!(fixture.model.class_script("", "Secret"), None);
    let graph = fixture.extract("hidden/secret.gd");
    assert_eq!(graph.nodes.len(), 1, "{:?}", graph.nodes);
    assert_eq!(graph.nodes[0].qualified_name, "hidden/secret.gd");
    assert!(graph.edges.is_empty());
    let user = fixture.extract("user.gd");
    assert!(user.edges.iter().all(|edge| edge.kind != g_mesh_plugin_sdk::wire::EdgeKind::Imports));
}

#[test]
fn autoloads_come_from_the_autoload_section_and_need_the_enabled_star() {
    let text = "\
[application]

Ignored=\"*res://ignored.gd\"

[autoload]

Events=\"*res://autoload/events.gd\"
Disabled=\"res://autoload/disabled.gd\"
Scene=\"*res://autoload/scene.tscn\"

[display]

Late=\"*res://late.gd\"
";
    let found = godot::autoloads(text);
    let names: Vec<&str> = found.keys().map(String::as_str).collect();
    assert_eq!(names, ["Events", "Scene"]);
    assert_eq!(found["Events"], "res://autoload/events.gd");
}

#[test]
fn an_autoload_names_its_script_under_its_godot_root_and_a_scene_autoload_names_none() {
    let fixture = Fixture::new(&[
        (
            "game/project.godot",
            "[autoload]\n\nEvents=\"*res://autoload/events.gd\"\nHud=\"*res://autoload/hud.tscn\"\n",
        ),
        ("game/autoload/events.gd", "extends Node\n"),
    ]);
    assert_eq!(fixture.model.autoload_script("game", "Events"), Some("game/autoload/events.gd"));
    assert_eq!(fixture.model.autoload_script("game", "Hud"), None);
    assert_eq!(fixture.model.autoload_script("", "Events"), None);
}

fn chain_project() -> Fixture {
    Fixture::new(&[
        ("grid_base.gd", "class_name GridBase\nextends Node\n\nfunc f():\n\tpass\n"),
        ("grid.gd", "class_name Grid\nextends GridBase\n"),
        ("level.gd", "class_name Level\nextends Node\n\nvar grid: Grid\n"),
        ("x.gd", "extends Node\n\nvar l: Level\n\nfunc g():\n\tl.grid.f()\n"),
        ("unrelated.gd", "extends Node\n\nfunc h():\n\tpass\n"),
    ])
}

#[test]
fn a_renamed_class_selects_the_files_that_mention_it() {
    let mut fixture = Fixture::new(&[
        ("grid.gd", "class_name Grid\nextends Node\n"),
        ("user.gd", "extends Node\n\nvar g: Grid\n"),
        ("other.gd", "extends Node\n"),
    ]);
    let delta = changed(&mut fixture.model, "grid.gd", Some("class_name Grid2\nextends Node\n"));
    assert_eq!(affected(delta), ["user.gd".to_string()].into());
}

#[test]
fn a_deleted_class_selects_the_files_that_mention_it() {
    let mut fixture = Fixture::new(&[
        ("grid.gd", "class_name Grid\nextends Node\n"),
        ("user.gd", "extends Node\n\nvar g: Grid\n"),
        ("other.gd", "extends Node\n"),
    ]);
    let delta = changed(&mut fixture.model, "grid.gd", None);
    assert_eq!(affected(delta), ["user.gd".to_string()].into());
    assert!(fixture.model.script("grid.gd").is_none());
    assert_eq!(fixture.model.class_script("", "Grid"), None);
}

#[test]
fn unchanged_class_facts_and_a_body_only_edit_select_nothing() {
    let mut fixture = Fixture::new(&[
        ("grid.gd", "class_name Grid\nextends Node\n\nfunc f() -> int:\n\treturn 1\n"),
        ("user.gd", "extends Node\n\nvar g: Grid\n"),
    ]);
    let same = "class_name Grid\nextends Node\n\nfunc f() -> int:\n\treturn 1\n";
    assert_eq!(changed(&mut fixture.model, "grid.gd", Some(same)), None);
    let body = "class_name Grid\nextends Node\n\nfunc f() -> int:\n\tvar x := 2\n\treturn x\n";
    assert_eq!(changed(&mut fixture.model, "grid.gd", Some(body)), None);
}

#[test]
fn a_new_member_or_a_new_return_type_selects_the_mentioning_files() {
    let mut fixture = Fixture::new(&[
        ("grid.gd", "class_name Grid\nextends Node\n\nfunc f() -> int:\n\treturn 1\n"),
        ("user.gd", "extends Node\n\nvar g: Grid\n"),
    ]);
    let retyped = "class_name Grid\nextends Node\n\nfunc f() -> float:\n\treturn 1.0\n";
    assert_eq!(
        affected(changed(&mut fixture.model, "grid.gd", Some(retyped))),
        ["user.gd".to_string()].into()
    );
    let added = "class_name Grid\nextends Node\n\nfunc f() -> float:\n\treturn 1.0\n\nfunc g():\n\tpass\n";
    assert_eq!(affected(changed(&mut fixture.model, "grid.gd", Some(added))), ["user.gd".to_string()].into());
}

#[test]
fn subclasses_are_selected_down_to_grandchildren() {
    let mut fixture = Fixture::new(&[
        ("a.gd", "class_name A\nextends Node\n"),
        ("b.gd", "class_name B\nextends A\n"),
        ("c.gd", "class_name C\nextends B\n"),
        ("d.gd", "class_name D\nextends Node\n"),
    ]);
    let delta =
        changed(&mut fixture.model, "a.gd", Some("class_name A\nextends Node\n\nfunc added():\n\tpass\n"));
    assert_eq!(affected(delta), ["b.gd".to_string(), "c.gd".to_string()].into());
}

#[test]
fn a_subclass_by_path_is_selected_through_its_extends_string() {
    let mut fixture = Fixture::new(&[
        ("base.gd", "extends Node\n"),
        ("child.gd", "extends \"res://base.gd\"\n"),
        ("other.gd", "extends Node\n"),
    ]);
    let delta = changed(&mut fixture.model, "base.gd", Some("extends Node\n\nfunc added():\n\tpass\n"));
    assert_eq!(affected(delta), ["child.gd".to_string()].into());
}

#[test]
fn a_file_reaching_a_class_only_through_a_member_chain_is_selected() {
    let mut fixture = chain_project();
    let delta = changed(
        &mut fixture.model,
        "grid.gd",
        Some("class_name Grid\nextends GridBase\n\nfunc f():\n\tpass\n"),
    );
    let files = affected(delta);
    assert!(files.contains("x.gd"), "{files:?}");
    assert!(files.contains("level.gd"), "{files:?}");
    assert!(!files.contains("unrelated.gd"), "{files:?}");
}

#[test]
fn a_file_reaching_an_array_member_only_through_a_subscripted_chain_is_selected() {
    let mut fixture = Fixture::new(&[
        ("a.gd", "class_name A\nextends Node\n\nfunc f():\n\tpass\n"),
        ("b.gd", "class_name B\nextends Node\n\nfunc f():\n\tpass\n"),
        ("x.gd", "class_name X\nextends Node\n\nvar items: Array[A]\n"),
        ("y.gd", "class_name Y\nextends Node\n\nvar x_ref: X\n"),
        ("z.gd", "extends Node\n\nvar y: Y\n\nfunc h(i: int):\n\ty.x_ref.items[i].f()\n"),
        ("unrelated.gd", "extends Node\n\nfunc h():\n\tpass\n"),
    ]);
    let delta =
        changed(&mut fixture.model, "x.gd", Some("class_name X\nextends Node\n\nvar items: Array[B]\n"));
    let files = affected(delta);
    assert!(files.contains("z.gd"), "{files:?}");
    assert!(files.contains("y.gd"), "{files:?}");
    assert!(!files.contains("unrelated.gd"), "{files:?}");
}

#[test]
fn through_the_extractor_a_save_answers_the_same_as_the_model() {
    let mut fixture = chain_project();
    let delta = GdExtractor.source_changed(
        &mut fixture.model,
        &RelPath::new("grid.gd"),
        Some("class_name Grid\nextends GridBase\n\nfunc f():\n\tpass\n"),
    );
    assert!(affected(delta).contains("x.gd"));
}

fn facts_of(files: &[(&str, &str)]) -> (Fixture, String) {
    let fixture = Fixture::new(files);
    let blob = facts::GdFacts::of(&fixture.model).encode();
    (fixture, blob)
}

const AUTOLOAD_PROJECT: &[(&str, &str)] = &[
    ("project.godot", "[autoload]\n\nEvents=\"*res://events.gd\"\n"),
    ("events.gd", "extends Node\n"),
    ("other_events.gd", "extends Node\n"),
    ("user.gd", "extends Node\n\nfunc f():\n\tEvents.notify()\n"),
    ("bystander.gd", "extends Node\n"),
];

fn with(
    files: &[(&'static str, &'static str)],
    change: (&'static str, &'static str),
) -> Vec<(&'static str, &'static str)> {
    let mut all: Vec<_> = files.iter().filter(|(path, _)| *path != change.0).copied().collect();
    all.push(change);
    all
}

#[test]
fn a_changed_autoload_selects_the_files_mentioning_it() {
    let (_, blob) = facts_of(AUTOLOAD_PROJECT);
    let after = Fixture::new(&with(
        AUTOLOAD_PROJECT,
        ("project.godot", "[autoload]\n\nEvents=\"*res://other_events.gd\"\n"),
    ));
    let delta = facts::resolution_delta(&blob, &after.model);
    assert_eq!(affected(Some(delta)), ["user.gd".to_string()].into());
}

#[test]
fn unchanged_facts_are_unchanged() {
    let (_, blob) = facts_of(AUTOLOAD_PROJECT);
    let after = Fixture::new(AUTOLOAD_PROJECT);
    assert_eq!(facts::resolution_delta(&blob, &after.model), ResolutionDelta::Unchanged);
}

#[test]
fn a_godot_root_appearing_or_a_gdignore_appearing_is_unknown() {
    let (_, blob) = facts_of(AUTOLOAD_PROJECT);
    let mut with_root = AUTOLOAD_PROJECT.to_vec();
    with_root.push(("sub/project.godot", ""));
    let delta = facts::resolution_delta(&blob, &Fixture::new(&with_root).model);
    assert!(matches!(delta, ResolutionDelta::Unknown { .. }), "{delta:?}");

    let mut with_ignore = AUTOLOAD_PROJECT.to_vec();
    with_ignore.push(("hidden/.gdignore", ""));
    let delta = facts::resolution_delta(&blob, &Fixture::new(&with_ignore).model);
    assert!(matches!(delta, ResolutionDelta::Unknown { .. }), "{delta:?}");
}

#[test]
fn facts_of_another_format_are_unknown() {
    let after = Fixture::new(AUTOLOAD_PROJECT);
    let delta = facts::resolution_delta("{\"format\":1}", &after.model);
    assert!(matches!(delta, ResolutionDelta::Unknown { .. }), "{delta:?}");
}
