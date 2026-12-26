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

Every `.gd` file outside `.godot/`, as a `File` node. Declarations, imports
and calls are not extracted yet.
