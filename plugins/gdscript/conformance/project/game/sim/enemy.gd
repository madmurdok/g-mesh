## A walking enemy.
## Takes damage and dies.
class_name Enemy
extends Node2D

## Emitted on every hit.
signal hit(amount: int)
signal died

enum State { IDLE, WALK = 2 }
enum { FLAG_A, FLAG_B }

const MAX_HP := 10
## Movement speed in px/s.
@export var speed: float = 40.0
@onready var sprite: Sprite2D = $Sprite
var hp := MAX_HP
static var count: int = 0


func _init(start_hp: int = MAX_HP) -> void:
	hp = start_hp


## Applies `n` damage.
func attack(n: int) -> void:
	hp -= n
	hit.emit(n)


static func make() -> Enemy:
	return Enemy.new()


## A per-enemy loot table.
class Loot extends RefCounted:
	var items: Array[String] = []

	func roll() -> String:
		return items.pick_random()


func die() -> void:
	died.emit()
	emit_signal("hit", 0)
