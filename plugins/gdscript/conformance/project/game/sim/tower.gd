## Shoots enemies: every receiver form of a call.
class_name Tower
extends Node

signal fired(target: Enemy)

var last: Enemy
var loot := Enemy.Loot.new()
var row_scene := preload("res://ui/button_row.tscn")


func shoot(target: Enemy) -> void:
	target.attack(1)
	fired.emit(target)
	emit_signal("fired", target)


func spawn() -> void:
	var boss := Enemy.make()
	boss.attack(2)
	var local: Boss = null
	local.spawn_minion()
	last.attack(3)
	Grid.cell_at(0, 0)
	Events.notify_died(boss)
	(last as Boss).drop()
	loot.roll()
	for each: Enemy in []:
		each.attack(4)
	var mystery = get_parent()
	mystery.attack(5)
	add_child(Node.new())


func _ready() -> void:
	fired.connect(_on_fired)
	Events.enemy_died.connect(_on_enemy_died)


func _on_fired(target: Enemy) -> void:
	print(target.hp, Enemy.State.WALK)


func _on_enemy_died(enemy: Enemy) -> void:
	enemy.died.connect(func(): shoot(enemy))
