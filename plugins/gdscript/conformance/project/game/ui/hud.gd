## The heads-up display; attached only in `hud.tscn`, without a class_name.
extends BasePanel


func _on_row_chosen(index: int) -> void:
	print(index)


func _on_forged() -> void:
	pass
