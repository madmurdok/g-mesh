## A boss: an `Enemy` by class name, with a preloaded loot table.
class_name Boss
extends Enemy

const LootTable = preload("res://sim/loot_table.gd")

var table := LootTable.new()


func spawn_minion() -> Enemy:
	var grid = load("../world/grid.gd")
	Events.notify_died(self)
	return Enemy.make()


func attack(n: int) -> void:
	super.attack(n * 2)


func drop() -> String:
	return table.roll()
