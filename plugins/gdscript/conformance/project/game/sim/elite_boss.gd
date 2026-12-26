## A boss extended by path, with no class_name of its own.
extends "res://sim/boss.gd"

var home: Vector2i = Grid.cell_at(1, 2)


func _init() -> void:
	super(5)


func enrage() -> void:
	attack(3)
	die()
	spawn_minion()


## Inner classes extend a sibling and a project class.
class Phase:
	var index := 0


class FinalPhase extends Phase:
	var rage := true


class Minion extends Enemy:
	pass
