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
and members; a script under a directory holding a `.gdignore` is a bare
`File` node, as Godot does not see it. `res://` paths resolve against the
nearest directory holding a `project.godot`. On a case-insensitive volume
(macOS, Windows) a path whose case differs from the file's still resolves,
as in Godot's editor there; Godot's exported builds reject it. A script imports (`get_dependencies`) the scripts it
extends (by `class_name` or by path), `preload`s or `load`s with a literal
path, and every project `class_name` or autoload it mentions; `extends`
also links subclasses (`find_implementations`).

Calls (`find_callers`) are resolved through the receiver's type: a bare
call through the class's `extends` chain, `super`, a `class_name`, an
autoload, a `preload` constant or an inner class, and a local, parameter or
member with a written type, a `:=` from `Foo.new()`, `x as Foo` or a
function's declared return type, or `for x: T`. `Foo.new()` calls `Foo`'s
`_init`. Member reads, a function passed as a value, and signal uses
(`sig.emit()`, `sig.connect(cb)`, `emit_signal("sig")`) are references
(`find_references`); connecting a handler is a reference to it, never a
call.

A change to a class's members, types, `extends` or `class_name`
re-extracts every script that may reach it, also through another class's
member or return type; that can be half the project for a class most
scripts use.

Not resolved: a call through an untyped receiver (counted as an untyped
call of that name, never guessed), engine API calls, `$Node`/`get_node`
typing, and anything a `.tscn` scene connects.
