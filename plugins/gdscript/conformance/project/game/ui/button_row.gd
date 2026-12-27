## A row of buttons, instanced as a sub-scene of `hud.tscn`.
class_name ButtonRow
extends HBoxContainer

signal chosen(index: int)


func _on_button_pressed() -> void:
	chosen.emit(0)
