# g-mesh's GDScript plugin

A GDScript (Godot 4) plugin built on `plugins/sdk`, with a
tree-sitter-gdscript structural tier and no semantic tier. The design is
`docs/design/GM-755-gdscript-plugin.md`.

It is not in the main release archive. Install it beside an installed
g-mesh with:

```
g-mesh plugins install gdscript
```

An update of g-mesh through `install.sh` replaces the plugin directory, so
run the command again after an update.

## What it indexes

Every `.gd` file outside `.godot/`, as a `File` node with its script class
and members. `res://` paths resolve against the nearest directory holding a
`project.godot`. A script imports (`get_dependencies`) the scripts it
extends (by `class_name` or by path), `preload`s or `load`s with a literal
path, and every project `class_name` or autoload it mentions; `extends`
also links subclasses (`find_implementations`). Calls and references are
not extracted yet.
