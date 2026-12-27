//! `bodies::emit_bodies` and the resolver behind it: calls, references and
//! signals.

use std::collections::BTreeSet;

use g_mesh_plugin_sdk::wire::EdgeKind;

use crate::testing::{edges, untyped_calls, Fixture};

const ENEMY: &str = "\
class_name Enemy
extends Node2D

signal hit(amount: int)
signal died

enum State { IDLE, WALK = 2 }

var hp := 10


func _init(start_hp: int = 10) -> void:
	hp = start_hp


func attack(n: int) -> void:
	hp -= n
	hit.emit(n)


func die() -> void:
	died.emit()
	emit_signal(\"hit\", 0)


static func make() -> Enemy:
	return Enemy.new()


class Loot extends RefCounted:
	func roll() -> String:
		return \"\"
";

const BOSS: &str = "\
class_name Boss
extends Enemy


func _init() -> void:
	super(5)


func attack(n: int) -> void:
	super.attack(n * 2)
	die()


func spawn_minion() -> Enemy:
	return Enemy.make()


func drop() -> String:
	return \"\"
";

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn fixture(tower: &str) -> Fixture {
    Fixture::new(&[
        ("project.godot", "config_version=5\n\n[autoload]\n\nEvents=\"*res://events.gd\"\n"),
        ("events.gd", "extends Node\n\nsignal enemy_died\n\n\nfunc notify_died(enemy: Enemy) -> void:\n\tenemy_died.emit(enemy)\n"),
        ("enemy.gd", ENEMY),
        ("boss.gd", BOSS),
        ("tower.gd", tower),
    ])
}

fn tower_calls(tower: &str) -> BTreeSet<String> {
    edges(&fixture(tower).extract("tower.gd"), EdgeKind::Calls)
}

#[test]
fn a_typed_parameter_local_member_and_loop_variable_receiver_is_a_cross_file_call() {
    let calls = tower_calls(
        "\
class_name Tower
extends Node

var last: Enemy


func by_param(target: Enemy) -> void:
	target.attack(1)


func by_member() -> void:
	last.attack(3)


func by_local() -> void:
	var local: Boss = null
	local.spawn_minion()


func by_loop() -> void:
	for each: Enemy in []:
		each.die()
",
    );
    assert_eq!(
        calls,
        set(&[
            "Tower.by_param -> enemy.gd::Enemy.attack",
            "Tower.by_member -> enemy.gd::Enemy.attack",
            "Tower.by_local -> boss.gd::Boss.spawn_minion",
            "Tower.by_loop -> enemy.gd::Enemy.die",
        ])
    );
}

#[test]
fn a_class_name_autoload_and_inner_class_receiver_is_a_cross_file_call() {
    let calls = tower_calls(
        "\
class_name Tower
extends Node


func spawn() -> void:
	var e := Enemy.new()
	Events.notify_died(e)
	var loot := Enemy.Loot.new()
	loot.roll()
",
    );
    assert_eq!(
        calls,
        set(&[
            "Tower.spawn -> enemy.gd::Enemy._init",
            "Tower.spawn -> events.gd::res://events.gd.notify_died",
            "Tower.spawn -> enemy.gd::Enemy.Loot.roll",
        ])
    );
}

#[test]
fn a_cast_receiver_is_typed_by_the_cast() {
    let calls = tower_calls(
        "\
class_name Tower
extends Node

var last: Enemy


func drop_it() -> void:
	(last as Boss).drop()
",
    );
    assert_eq!(calls, set(&["Tower.drop_it -> boss.gd::Boss.drop"]));
}

#[test]
fn a_walrus_variable_takes_the_declared_return_type() {
    let calls = tower_calls(
        "\
class_name Tower
extends Node


func spawn() -> void:
	var made := Enemy.make()
	made.attack(2)
	var minion := Boss.new().spawn_minion()
	minion.die()
",
    );
    assert_eq!(
        calls,
        set(&[
            "Tower.spawn -> enemy.gd::Enemy.make",
            "Tower.spawn -> enemy.gd::Enemy.attack",
            "Tower.spawn -> boss.gd::Boss._init",
            "Tower.spawn -> boss.gd::Boss.spawn_minion",
            "Tower.spawn -> enemy.gd::Enemy.die",
        ])
    );
}

#[test]
fn a_bare_call_follows_the_extends_chain() {
    let graph = fixture("class_name Tower\nextends Node\n").extract("boss.gd");
    let calls = edges(&graph, EdgeKind::Calls);
    assert!(calls.contains("Boss.attack -> enemy.gd::Enemy.die"), "{calls:?}");
}

#[test]
fn super_starts_at_the_parent_not_at_the_enclosing_class() {
    let graph = fixture("class_name Tower\nextends Node\n").extract("boss.gd");
    let calls = edges(&graph, EdgeKind::Calls);
    assert!(calls.contains("Boss.attack -> enemy.gd::Enemy.attack"), "{calls:?}");
    assert!(calls.contains("Boss._init -> enemy.gd::Enemy._init"), "{calls:?}");
    assert!(!calls.contains("Boss.attack -> Boss.attack"), "{calls:?}");
    assert!(!calls.contains("Boss._init -> Boss._init"), "{calls:?}");
}

#[test]
fn a_literal_signal_name_is_a_reference_to_that_signal() {
    let enemy = fixture("class_name Tower\nextends Node\n").extract("enemy.gd");
    assert!(edges(&enemy, EdgeKind::References).contains("Enemy.die -> Enemy.hit"));

    let references = edges(
        &fixture(
            "class_name Tower\nextends Node\n\n\nfunc poke(target: Enemy) -> void:\n\ttarget.emit_signal(\"hit\", 1)\n",
        )
        .extract("tower.gd"),
        EdgeKind::References,
    );
    assert!(references.contains("Tower.poke -> enemy.gd::Enemy.hit"), "{references:?}");
}

#[test]
fn connect_references_the_signal_and_the_callback_and_calls_neither() {
    let graph = fixture(
        "\
class_name Tower
extends Node

signal fired


func _ready() -> void:
	fired.connect(_on_fired)
	var e := Enemy.make()
	e.died.connect(_on_died)


func _on_fired() -> void:
	pass


func _on_died() -> void:
	pass
",
    )
    .extract("tower.gd");
    let references = edges(&graph, EdgeKind::References);
    for expected in [
        "Tower._ready -> Tower.fired",
        "Tower._ready -> Tower._on_fired",
        "Tower._ready -> Tower._on_died",
        "Tower._ready -> enemy.gd::Enemy.died",
    ] {
        assert!(references.contains(expected), "{expected} in {references:?}");
    }
    let calls = edges(&graph, EdgeKind::Calls);
    assert!(calls.iter().all(|call| !call.contains("_on_")), "{calls:?}");
}

#[test]
fn a_member_read_is_a_reference_through_the_same_receiver_rules() {
    let graph = fixture(
        "class_name Tower\nextends Node\n\n\nfunc look(target: Enemy) -> void:\n\tprint(target.hp, Enemy.State.WALK)\n",
    )
    .extract("tower.gd");
    let references = edges(&graph, EdgeKind::References);
    assert!(references.contains("Tower.look -> enemy.gd::Enemy.hp"), "{references:?}");
    assert!(references.contains("Tower.look -> enemy.gd::Enemy.State.WALK"), "{references:?}");
}

#[test]
fn untyped_receiver_calls_are_counted_by_name_and_draw_no_edge() {
    let graph = fixture(
        "\
class_name Tower
extends Node


func probe() -> void:
	var mystery = get_parent()
	mystery.attack(5)
	mystery.attack(6)
	mystery.heal()
	add_child(Node.new())
",
    )
    .extract("tower.gd");
    assert_eq!(untyped_calls(&graph, "Tower.probe"), vec!["attack".to_string(), "heal".to_string()]);
    assert_eq!(edges(&graph, EdgeKind::Calls), set(&[]));
}
