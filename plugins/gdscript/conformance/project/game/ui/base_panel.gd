## A panel's shared behaviour: a scene connects to its handler on a subclass.
class_name BasePanel
extends Control


func _on_closed() -> void:
	hide()
