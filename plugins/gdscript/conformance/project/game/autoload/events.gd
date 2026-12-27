## Game-wide signals, reachable as `Events`.
extends Node

signal enemy_died(enemy: Enemy)


func notify_died(enemy: Enemy) -> void:
	enemy_died.emit(enemy)
