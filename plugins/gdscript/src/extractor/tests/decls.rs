//! `decls::declare_file`: the nodes a script declares.

use g_mesh_plugin_sdk::wire::NodeKind;

use crate::testing::{extract_alone, node, qualified_names, Fixture};

const ALL_KINDS: &str = "\
class_name Enemy
extends Node2D

signal hit(amount: int)
enum State { IDLE, WALK = 2 }
enum { FLAG_A, FLAG_B }
const MAX_HP := 10
@export var speed: float = 40.0
var hp := MAX_HP
static var count: int = 0


func _init(start_hp: int = MAX_HP) -> void:
	hp = start_hp


func attack(n: int) -> void:
	hp -= n


static func make() -> Enemy:
	return Enemy.new()


class Loot extends RefCounted:
	var items: Array[String] = []

	func roll() -> String:
		return \"\"

	class Rare:
		const ODDS := 1
";

#[test]
fn a_class_name_makes_the_script_a_type_named_by_it() {
    let graph = extract_alone("sim/enemy.gd", ALL_KINDS);
    let script = node(&graph, "Enemy");
    assert_eq!((script.kind, script.name.as_str()), (NodeKind::Type, "Enemy"));
    assert_eq!(script.native_kind.as_deref(), Some("class"));
    assert_eq!(script.signature.as_deref(), Some("class_name Enemy extends Node2D"));
}

#[test]
fn a_script_without_class_name_is_named_by_its_file_stem_and_qualified_by_its_res_path() {
    let fixture = Fixture::new(&[
        ("game/project.godot", "config_version=5\n"),
        ("game/sim/loot_table.gd", "extends RefCounted\n\nfunc roll():\n\tpass\n"),
    ]);
    let graph = fixture.extract("game/sim/loot_table.gd");
    let script = node(&graph, "res://sim/loot_table.gd");
    assert_eq!((script.kind, script.name.as_str()), (NodeKind::Type, "loot_table"));
    assert_eq!(script.native_kind.as_deref(), Some("script"));
    assert_eq!(node(&graph, "res://sim/loot_table.gd.roll").native_kind.as_deref(), Some("method"));
}

#[test]
fn every_member_kind_gets_its_node_kind_and_native_kind() {
    let graph = extract_alone("sim/enemy.gd", ALL_KINDS);
    let declared: Vec<(&str, NodeKind, &str)> = graph
        .nodes
        .iter()
        .filter(|node| node.kind != NodeKind::File)
        .map(|node| (node.qualified_name.as_str(), node.kind, node.native_kind.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(
        declared,
        vec![
            ("Enemy", NodeKind::Type, "class"),
            ("Enemy.hit", NodeKind::Variable, "signal"),
            ("Enemy.State", NodeKind::Type, "enum"),
            ("Enemy.State.IDLE", NodeKind::Variable, "enumerator"),
            ("Enemy.State.WALK", NodeKind::Variable, "enumerator"),
            ("Enemy.FLAG_A", NodeKind::Variable, "enumerator"),
            ("Enemy.FLAG_B", NodeKind::Variable, "enumerator"),
            ("Enemy.MAX_HP", NodeKind::Variable, "const"),
            ("Enemy.speed", NodeKind::Variable, "var"),
            ("Enemy.hp", NodeKind::Variable, "var"),
            ("Enemy.count", NodeKind::Variable, "static_var"),
            ("Enemy._init", NodeKind::Function, "constructor"),
            ("Enemy.attack", NodeKind::Function, "method"),
            ("Enemy.make", NodeKind::Function, "static_method"),
            ("Enemy.Loot", NodeKind::Type, "class"),
            ("Enemy.Loot.items", NodeKind::Variable, "var"),
            ("Enemy.Loot.roll", NodeKind::Function, "method"),
            ("Enemy.Loot.Rare", NodeKind::Type, "class"),
            ("Enemy.Loot.Rare.ODDS", NodeKind::Variable, "const"),
        ],
        "{:?}",
        qualified_names(&graph)
    );
}

#[test]
fn a_signature_ends_before_the_body_and_a_variable_keeps_no_value() {
    let graph = extract_alone("sim/enemy.gd", ALL_KINDS);
    let signature = |name: &str| node(&graph, name).signature.clone().unwrap_or_default();
    assert_eq!(signature("Enemy.attack"), "func attack(n: int) -> void");
    assert_eq!(signature("Enemy.make"), "static func make() -> Enemy");
    assert_eq!(signature("Enemy._init"), "func _init(start_hp: int = MAX_HP) -> void");
    assert_eq!(signature("Enemy.Loot"), "class Loot extends RefCounted");
    assert_eq!(signature("Enemy.hit"), "signal hit(amount: int)");
    assert_eq!(signature("Enemy.MAX_HP"), "const MAX_HP");
    assert_eq!(signature("Enemy.hp"), "var hp");
    assert_eq!(signature("Enemy.count"), "static var count: int");
    assert_eq!(signature("Enemy.Loot.items"), "var items: Array[String]");
}

#[test]
fn an_annotation_above_a_declaration_is_in_its_signature_but_a_standalone_one_is_not() {
    let source = "\
@tool
extends Node

@export_group(\"Movement\")
@export var speed: float = 40.0
@export_range(0, 10)
@export
var steps: int = 3
var plain := 1
";
    let graph = extract_alone("a.gd", source);
    let signature = |name: &str| node(&graph, name).signature.clone().unwrap_or_default();
    assert_eq!(signature("res://a.gd.speed"), "@export var speed: float");
    assert_eq!(signature("res://a.gd.steps"), "@export_range(0, 10) @export var steps: int");
    assert_eq!(signature("res://a.gd.plain"), "var plain");
    assert_eq!(node(&graph, "res://a.gd").signature.as_deref(), Some("extends Node"));
}

#[test]
fn a_doc_comment_is_the_hash_hash_lines_directly_above_cut_by_any_other_comment() {
    let source = "\
extends Node

## First line.
## Second line.
func documented():
	pass

## Cut off by the plain comment below.
# a plain comment
func cut():
	pass

## Separated by a blank line.

func separated():
	pass

## Above an annotation.
@export var speed: float = 1.0
";
    let graph = extract_alone("a.gd", source);
    let doc = |name: &str| node(&graph, name).doc_comment.clone();
    assert_eq!(doc("res://a.gd.documented").as_deref(), Some("First line.\nSecond line."));
    assert_eq!(doc("res://a.gd.cut"), None);
    assert_eq!(doc("res://a.gd.separated"), None);
    assert_eq!(doc("res://a.gd.speed").as_deref(), Some("Above an annotation."));
}

#[test]
fn a_script_doc_block_above_the_header_goes_on_the_script_type() {
    let graph = extract_alone("a.gd", "## A walking enemy.\n## Dies.\nclass_name Enemy\nextends Node\n");
    assert_eq!(node(&graph, "Enemy").doc_comment.as_deref(), Some("A walking enemy.\nDies."));
}
