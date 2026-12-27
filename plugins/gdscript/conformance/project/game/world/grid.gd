## The map's cell grid.
class_name Grid
extends Node

const SIZE := 16


static func cell_at(x: int, y: int) -> Vector2i:
	return Vector2i(x % SIZE, y % SIZE)
