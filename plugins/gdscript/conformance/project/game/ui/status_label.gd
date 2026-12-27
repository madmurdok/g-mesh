## A label on a child node of `hud.tscn`, with its own script.
extends Label


func _on_gui_input(event: InputEvent) -> void:
	print(event)
