# GM-755: a GDScript language plugin

Status: design (S1), approved by the owner 2026-12-26 with decisions Q1-Q5
(section 8); Q6 open. No production or test change in this slice. Line numbers are 1-based at `51af1eeb`
(release-4.43.0, version bump only; code equal to main `a2a943b8`).
Target project: `lovecraft-td` (Godot 4.7, read only).

## Goal and acceptance

On a Godot 4 project the structural tools answer for `.gd` files:

1. `get_file_outline` lists a script's funcs, signals and vars.
2. `find_definition` resolves a `class_name` and a method.
3. `find_callers` / `find_references` find call sites of a typed method
   across files.
4. `get_dependencies` follows `extends`, `preload`/`load` and `res://` paths.

## What the target project looks like

Counted with a line-regex probe over `lovecraft-td` (652 `.gd` files,
139,882 lines; 236 files under `addons/gdUnit4`, the rest the game):

| Construct | Lines | Construct | Lines |
|---|---|---|---|
| `class_name X` | 576 | `func` (all) | 9,858 |
| `extends Name` | 642 | `static func` | 1,234 |
| `extends "res://..."` | 2 | lambda `func(...)` | 845 |
| `preload("res://...")` | 107 | `await` | 1,317 |
| `load("res://...")` | 50 | `var x: T` | 4,852 |
| relative `preload("x.gd")` | 0 | `var x := expr` | 16,713 |
| inner `class` | 96 | `as T` | 593 |
| `signal` | 46 | `super` | 94 |
| `.connect(` | 121 | `@export` / `@onready` | 19 / 67 |
| `.emit(` / `emit_signal(` | 166 / 1 | `enum` | 39 |

`project.godot` has no `[autoload]` section. 19 `.tscn` scenes; script
attachments in them use `path="res://..."` (no `uid://` in `.gd` files,
though every script has a `.gd.uid` sidecar).

Method-call receivers outside `addons/` (416 files, 397 distinct
`class_name`s), classified by a regex probe:

| Receiver of `r.m(...)` | Calls | Resolvable structurally |
|---|---|---|
| a project `class_name` (`Foo.make()`) | 4,512 | yes |
| a variable/param/member annotated with a project class | 6,530 | yes |
| annotated with an engine type (`Node2D`, `Array`) | 5,003 | not needed (no project target) |
| untyped or `:=`-inferred | 6,112 | partly (see 3.3) |
| `self.` / `super.` | 19 | yes |

`var x := expr` initialisers: 6,229 bare calls `f()`, 2,291 receiver-call
chains, 1,019 `Class.static()`, 490 `Class.new()`, 67 `as` casts, the rest
literals and engine constructors. So typing from annotations alone reaches
about two thirds of the project-class calls; reading declared return types
reaches most of the rest.

## 1. Parser

### Options

| | tree-sitter-gdscript | Godot's LSP (`godot --lsp`) | Hand parser |
|---|---|---|---|
| Availability | crates.io `tree-sitter-gdscript` 6.1.0, MIT (crate metadata; the package ships no LICENSE file, the upstream repo `PrestonKnopp/tree-sitter-gdscript` is MIT), depends only on `tree-sitter-language` 0.1, builds and runs with the workspace's `tree-sitter` 0.25 | needs a Godot binary (not on `PATH` here; `/Applications/Godot.app` exists) and an editor process on TCP 6005 | nothing to fetch |
| Godot 4 syntax | measured below: 650/652 files clean | complete by definition | whatever we write |
| Error tolerance | yes (tree-sitter recovery), the `Extractor` contract | yes | must be built |
| Plugin rules | none violated: in-process, reads only the file given | violates ADR 0032 and 0033 (below) | none violated |
| Cost | one C grammar (2.2 MB `parser.c`, ABI 14) compiled in | an editor per project | weeks, and a grammar we maintain |

**Godot's LSP is excluded by the plugin rules, not by taste.** The LSP is
served by the editor (`godot --editor --headless --lsp-port 6005`). Opening
a project in the editor:

- imports it, writing `.godot/` (import cache, `global_script_class_cache.cfg`,
  `uid_cache.bin`) under the project root: ADR 0033 ("write nothing under
  the project root");
- runs project code: every `@tool` script (30 in `lovecraft-td`) and every
  enabled editor plugin (`addons/gdUnit4`): ADR 0032 ("execute no project
  code", `GM-513-semantic-servers-no-project-code.md`);
- listens on a TCP port: the OS sandbox of ADR 0039/0040 denies network.

A sandbox that denied all of this would leave an editor that cannot start.
The LSP stays a possible later, opt-in tier only if Godot gains a
read-only, no-tool-script analysis mode; nothing in this release depends on
it.

### Probe: tree-sitter-gdscript on lovecraft-td

Throwaway crate in the scratchpad (`tree-sitter` 0.25.10 +
`tree-sitter-gdscript` 6.1.0, release build), parsing every `.gd` file and
counting `ERROR`/`MISSING` nodes:

```
files 652  with_errors 2 (both addons/gdUnit4)  error_nodes 16  parse_total 855 ms
```

- `addons/gdUnit4/src/core/GdDiffTool.gd:307,332`: `&&` inside a
  parenthesised `while` condition.
- `addons/gdUnit4/src/core/parse/GdScriptParser.gd:416-599`: a
  `-> Array[Dictionary]` return type followed by a `match` with bare
  constant patterns; one error cascades over the function.

The game's own 416 files parse with zero errors. Every Godot 4 construct in
the task appears as a named node: `class_name_statement` (with an inline
`extends`), `extends_statement` (`type` or `string`), `annotation`/
`annotations`, `static_keyword`, `typed_parameter`, `typed_default_parameter`,
`inferred_type` (`:=`), `lambda`, `await_expression`, `get_node` (`$Node`),
`setget`/`get_body`/`set_body`, `enum_definition`/`enumerator`,
`class_definition` (inner class), `signal_statement`, `constructor_definition`
(`_init`), `string_name` (`&"x"`), `match_statement`. Shapes that matter for
extraction (from a sample dump):

- `super()` is `call (identifier "super")`; `super.run(e)` is
  `attribute (identifier "super") (attribute_call ...)`.
- `preload("res://x")` is `call (identifier "preload") (arguments (string))`.
- `e as Boss` is `binary_operator`, the `as` being the operator token.
- `a.b.c()` is one flat `attribute` node: `(identifier a) (identifier b)
  (attribute_call (identifier c) arguments)`.

**Decision: tree-sitter-gdscript 6.1.0**, pinned exactly (`= "6.1.0"`) so a
grammar update is a deliberate change with its node-kind fixtures re-run.
Trade-offs: error recovery on the two addon files costs the symbols inside
the broken function only (the file is marked `mark_syntax_errors`); a
grammar lag behind a future Godot syntax shows up as error nodes, which the
measure slice counts.

## 2. Symbol set

Every script is a class. The plugin models it as one `Type` node per file
(the script class), so the outline shows the class with its members, and
`find_definition("Enemy")` lands on it.

| GDScript | Node kind | `native_kind` | Name / qualifiedName |
|---|---|---|---|
| script with `class_name Enemy` | Type | `class` | `Enemy` / `Enemy` |
| script without `class_name` | Type | `script` | file stem / `res://sim/foo.gd` |
| inner `class Inner` | Type | `class` | `Inner` / `<owner>.Inner` |
| `func f` | Function | `method` | `f` / `<owner>.f` |
| `static func f` | Function | `static_method` | as above |
| `func _init` | Function | `constructor` | `_init` |
| `signal hit(...)` | Variable | `signal` | `hit` / `<owner>.hit` |
| `var x` (incl. `@export`, `@onready`, `static var`) | Variable | `var` (`static_var`) | `x` / `<owner>.x` |
| `const X` | Variable | `const` | `X` / `<owner>.X` |
| `enum State {...}` | Type | `enum` | `State` / `<owner>.State` |
| enumerator `IDLE` | Variable | `enumerator` | `IDLE` / `<owner>.State.IDLE` |
| unnamed `enum {A, B}` | its enumerators only, as members of the owner | `enumerator` | `<owner>.A` |

- `qualifiedName` is sent with `QualifiedPath` segments, separator `.`
  (ADR 0015), so a path-tail query `Enemy.attack` resolves.
- `signature`: the declaration line up to the body (`func attack(n: int) ->
  void`, `var speed: float`, `signal hit(amount: int)`), annotations
  included (`@export var speed: float`).
- `doc_comment`: the `##` comment lines directly above (Godot 4 doc
  comments); a script's own `##` block at the top goes on the script Type.
- Visibility: all members public (GDScript has none); a leading `_` is a
  convention only, so nothing is hidden.
- Lambdas are not nodes; their bodies belong to the enclosing function, so
  a call inside a lambda is a call by that function.
- Locals and parameters are not nodes (same as the other plugins).

## 3. Edges

### 3.1 The project model (`load_project`)

`Extractor::load_project` (`plugins/sdk/src/lib.rs` 179-189) is the one
place that may read other files. It builds:

- **Godot roots**: every directory holding a `project.godot`. A file's
  `res://` root is its nearest ancestor with one; none means the g-mesh
  root. `lovecraft-td` has one, at the root.
- **Class table**, from a tree-sitter pass over every `.gd` file of the
  walk: per script, its `class_name`, its `extends` target (name or path),
  and per member its name, kind, declared type (`var x: T`, `x := T.new()`,
  `x := y as T`), and for functions the declared return type. Inner classes
  the same, keyed `<owner>.Inner`.
- **Global names**: `class_name` -> file; autoload name -> file (from
  `project.godot` `[autoload]`, `Name="*res://path.gd"`; a `.tscn` autoload
  is recorded as unresolved, see out of scope).
- **Mentions**: per file, the set of global names it mentions (an identifier
  token scan), used only to select files to re-extract.

Duplicate `class_name` (a Godot error) resolves to none of the files: no
edge rather than a guessed one.

Freshness, with the SDK hooks that already exist:

- `source_changed` (`lib.rs` 197-238) reparses the saved file, updates its
  class-table row, and when its class facts changed (name, extends, member
  names, member types, return types) answers `Affected` with every script
  that may reach its classes: the closure of the saved script under "a
  script extends a selected script, mentions the class or autoload name of
  one, or names its path". The closure runs over every selected script, so
  `l.grid.f()` in a file that names only `Level` is re-extracted when
  `Grid` changes (owner, 2026-12-26: "Переиндексировать с запасом
  (Recommended)"). It over-selects: a member added to a hub class of
  lovecraft-td (`GameConfig`) selects 327 of 652 scripts, in ~11 ms. A
  body-only edit selects none. The Rust plugin does the same for its module
  tree.
- `file_presence_changed`: not implemented, and `files_created = false`.
  A presence event carries no source, and the class table needs the
  script's `class_name`; a deleted script's facts must also survive until
  `source_changed(None)` names the files its removal affects. A created
  script's own `source_changed` selects the files that mention its class
  name or name its path, so an importer extracted before it is corrected in
  the same batch, one extraction round later.
- `[plugin.workspace] watch_files = ["project.godot", ".gdignore"]` with
  `resolution_delta = true`: `resolution_facts` encodes the Godot roots,
  the autoload map and the `.gdignore` directories; `resolution_delta`
  answers `Affected` with the files mentioning a changed autoload name,
  `Unknown` when a Godot root or a `.gdignore` appeared or vanished (the
  language reindexes).

### 3.2 Imports (`get_dependencies`)

GDScript has no import statement; a script depends on another through
these forms, each an `IMPORTS` edge from the file to the target file
(`FileGraphBuilder::import_edge` onto a `ResolvedModule` placeholder with a
`File` scope, so core links it and re-links when the target appears):

| Form | Edge | `specifier` |
|---|---|---|
| `extends "res://a/base.gd"` / `extends "base.gd"` (relative to the script) | IMPORTS + SUPERTYPE_OF | the string |
| `extends Enemy` (project `class_name`) | IMPORTS + SUPERTYPE_OF | `Enemy` |
| `preload("res://x.gd")`, `load("res://x.gd")` with a literal string | IMPORTS | the string |
| a reference to another project `class_name` (type annotation, `Foo.new()`, `Foo.f()`, `is Foo`, `as Foo`) | IMPORTS (Q2) | `Foo` |
| an autoload name used as a receiver | IMPORTS | the name |

- `res://p` resolves to `<godot root>/p`; a relative path to the script's
  directory. A path outside the project, or to a file that does not exist,
  becomes an `ExternalModule` row (the existing "names nothing in this
  project" shape).
- A `res://` path to a non-script resource (`.tscn`, `.png`, `.tres`): no
  edge. Those files are not indexed, and 107 texture/scene paths would add
  rows that answer nothing.
- `extends Node2D` (engine class): no edge.

### 3.3 Calls and references (`find_callers`, `find_references`)

Each call is resolved by the plugin to a declaring file and a member name,
then emitted as a `CALLS` edge onto a `PendingSymbol` placeholder scoped to
that file (`TargetScope::File`, key `Name`), which `graph::symbol_links`
repoints onto the declaration. A same-file target is a resolved edge.

The receiver's type, in this order:

1. **Bare `f()`**: the enclosing class, then its `extends` chain through the
   class table (inherited project methods). Not found: an engine or global
   function, no edge.
2. **`Foo.f()`** where `Foo` is a `class_name`, an autoload, a
   `const Foo = preload("res://foo.gd")` alias, or an inner class: that
   class, then its chain.
3. **`x.f()`** where `x` is a typed local, parameter, member (own or
   inherited), or `for x: T in`: the annotated type. `x := Foo.new()`,
   `x := y as Foo`, `x := Foo.make()` / `x := own_func()` use the declared
   return type from the class table.
4. **`self.f()`**: the enclosing class. **`super()`** / **`super.f()`**:
   the parent's chain, starting above the enclosing class.
5. **Chains** `a.b.c()`: each segment's member type from the class table,
   stopping at the first segment with no known project type.
6. **`(e as Boss).f()`**: `Boss`.

Anything left (untyped or not inferable) is an `OpenSiteKind::ReceiverCall`
site with no `replaces`, and the builder runs with
`record_untyped_receiver_calls` (`plugins/sdk/src/graph.rs` 460-468), so
core's caller pages report "may be missing N untyped calls" for that name
(`core-mcp/src/untyped.rs`). No name-only guessing: a call to `x.attack()`
with `x` untyped does not become an edge to every `attack`.

Not a call, a `REFERENCES` edge: a member read or write through the same
receiver rules (`x.hp`, `Foo.MAX`, `State.IDLE`), a `class_name` used as a
type, a function passed as a value (`hit.connect(_on_hit)`).

### 3.4 Signals

| Form | Edges |
|---|---|
| `signal hit` | a `Variable` node, `native_kind = "signal"` |
| `hit.connect(cb)`, `x.hit.connect(cb)` | REFERENCES to `hit` (receiver rules), REFERENCES to `cb` |
| `hit.emit(...)`, `self.hit.emit(...)` | REFERENCES to `hit` |
| `emit_signal("hit", ...)`, `connect("hit", cb)` with a literal | REFERENCES to `hit` of the enclosing class (or the typed receiver) |

So `find_references(hit)` lists every connect and emit site;
`find_references(_on_hit)` lists where it is connected. Whether a connect
should also count as a call of the handler was Q1: it does not.

### 3.5 Inheritance

`SUPERTYPE_OF` from the script (or inner class) Type to its parent Type,
the subtype to the supertype as in core's convention and the Python
plugin, for both `extends` forms and for inner classes; `find_implementations(Enemy)` lists subclasses.
`member_overrides = "by_name"`: a method overrides the same-named member of
a supertype, which core derives from those edges.

### 3.6 Scenes (`.tscn`)

Out of scope for this release (Q4: next release). Consequence: a method called only
through a scene's `[connection ... method="_on_pressed"]` shows no caller.

## 4. `res://` resolution

`res://` is the directory holding the `project.godot` nearest above the
referring script (3.1). The plugin never reads `.godot/` or the editor's
`global_script_class_cache.cfg`: those are written by the editor and may be
stale or absent. `.godot` is in `exclude_dirs`. A directory holding a
`.gdignore` file is skipped by Godot; the plugin skips it too: its scripts'
`class_name`s are not in the class table and each of its scripts is
extracted as a bare `File` node. `addons/` is indexed (Q3).

Case: Godot's `res://` paths are case-sensitive in exported builds (the
`.pck` and Linux), while the editor on a case-insensitive volume (macOS,
Windows) opens a path whose case differs from the file's, with a warning.
The plugin follows the volume of the index root: on a case-insensitive one,
a path naming no script exactly names the one script it matches ignoring
case; on a case-sensitive one it names none.

## 5. Plugin interface

g-mesh calls (by g-mesh, at `51af1eeb`):

- A language plugin is a separate process speaking core's wire protocol.
  The Rust plugins implement **`g_mesh_plugin_sdk::Extractor`**
  (`plugins/sdk/src/lib.rs` 158-292; `find_implementations` on its id:
  `PythonExtractor` `plugins/python/src/extractor/mod.rs:189`,
  `RustExtractor`, `TypeScriptExtractor`, plus SDK test types and
  `plugins/sdk/toy/main.rs`), and `main` calls **`g_mesh_plugin_sdk::run`**
  with a `PluginSpec::from_manifest_str(include_str!("../plugin.toml"))`
  and an optional `SemanticEngineFactory` (`None` here).
- Core never calls the trait directly. `find_callers` on
  `Extractor::extract` returns no resolved caller and 59 untyped receiver
  calls (the call is through a generic in `plugins/sdk/src/run.rs`). Core
  reaches the plugin over the wire: `daemon/bulk_index.rs` (one-shot
  `--bulk-index`) and `daemon/plugin.rs` (control plane: `fileChanged`,
  `resolutionChanged`, `workspaceChanged`).
- The trait: `const LANGUAGE`, `type Project`, `load_project`, `extract`
  (required); `file_presence_changed`, `source_changed`,
  `resolution_facts`, `watch_paths`, `resolution_delta` (defaults). This
  plugin implements all but `watch_paths` and `file_presence_changed`
  (3.1).
- `plugins/go` is not a model here: it is a Go module with its own JSON-RPC
  loop (`get_dependencies` on `plugins/go/main.go`: only Go stdlib, nothing
  from `plugins/sdk`), and it has an in-process semantic tier. The model is
  `plugins/python` without its semantic half: `get_dependencies` on
  `plugins/python/src/extractor/mod.rs` shows it uses `g_mesh_plugin_sdk`
  and `g_mesh_plugin_sdk::wire::*` (`Extractor`, `FileGraph`,
  `FileGraphBuilder`/`GraphEmitter`, `NodeSpec`, `OpenSite`,
  `OpenSiteKind`, `PlaceholderKind`, `RelPath`, `CharColumns`,
  `ResolutionDelta`, `QualifiedPath`, `TargetKey`, `TargetScope`).

Core discovers plugins by scanning plugin roots for
`<root>/<language>/plugin.toml` (`core-index/src/plugin_manifest.rs`
`discover`, 716-720; callers by `find_callers`: daemon startup, bulk
index, `cli/{init,reindex,status,deps}`, tests). Extension routing comes
from the manifests; the MCP instructions sentence "Indexed here: ..." is
rendered from discovered plugins (`core-mcp/src/instructions.rs:255`), so
it needs no edit.

Manifest `plugins/gdscript/plugin.toml`:

```toml
[plugin]
language = "gdscript"
protocol_version = 2
plugin_version = "4.43.0"            # equals the crate version (cut-release check)

[plugin.spawn]
command = "${G_MESH_BIN_DIR}/g-mesh-plugin-gdscript"

[plugin.languages]
extensions = [".gd"]

[plugin.capabilities]
semantic_pass = false
receiver_calls = "unresolved"
receiver_calls_structural = "unresolved"
member_overrides = "by_name"
files_created = false
resolution_delta = true

[plugin.workspace]
watch_files = ["project.godot", ".gdignore"]
exclude_dirs = [".godot"]            # addons/ is indexed (Q3)
entry_points = []

[plugin.non_symbol_queries]
starts_with = ["res://", "uid://"]
contains = ["/"]
```

The one per-language table in core: `core-index/src/languages.rs`
`CATALOGUE` (85-106; module doc 31-36 "one entry, nothing else in core is
per-language"). `find_references` on it: `languages.rs`,
`core-mcp/src/instructions/tests.rs`, and unlinked uses in
`core/src/cli/embed_eval.rs` (the calibrated-floor gate; a new language
takes the default floor and stays out of it) and
`core/tests/scripts/release_packaging_scripts.rs:897-905`, which requires
the catalogue to equal `build-targets.sh --plugins`. The plugin is opt-in
(Q5), so that rule changes: section 5.1.

Packaging, CI and test sections (all generic over a plugin list except the
lines named):

- Workspace member `plugins/gdscript` (`Cargo.toml:38`).
- `scripts/build-targets.sh`: `gdscript:cargo:optional` in `PLUGINS`
  (134-139), `bundle_script_for` (225-232); not in the staged-binary
  discovery check (392-403), which lists bundled plugins only. Section 5.1.
- `scripts/bundle-cargo-plugin.sh` 79-82: `gdscript) DISPLAY_NAME="GDScript"`.
- `scripts/cut-release.sh`: nothing; crate-backed plugins come from
  `build-targets.sh --plugins cargo`, and the version bump touches
  `plugins/gdscript/{Cargo.toml,plugin.toml}` like the other cargo plugins.
- ADR 0030 sections: `plugin-gdscript` in `SECTIONS`
  (`scripts/test-sections.sh` 52-66) and in `section_filter` (139-141,
  `package(g-mesh-plugin-gdscript)`); a `tests: plugin-gdscript` step in
  `.github/workflows/ci.yml` after `plugin-python` (889-893), which
  `test-sections.sh check-ci` requires. `scripts/test-select.sh` needs no
  edit: its `plugins/*/*` rule (221-228) reads `SECTIONS`.
- `scripts/test-plugin-spawns.txt`: core tests that spawn every discovered
  plugin will spawn this one too; regenerate rows with
  `scripts/test-plugin-spawns.sh observe --write`.
- Release smoke: `scripts/release-smoke-fixture/gdscript/hello.gd`
  (`add`/`double`), exercised by the plugin-asset leg only (section 5.1);
  `scripts/mcp-smoke.py` and the PASS text at
  `.github/workflows/release.yml:657` stay bundled-only.
- Conformance: `plugins/gdscript/conformance/{project,expect.toml}`; CI's
  `plugins check` loop (`ci.yml` 975-992) picks it up by directory.
- Tests pinning the catalogue order: `core-index/src/languages/tests.rs`
  59 and 132.
- No language server: nothing in `core/src/language_servers.rs` (ADR 0046)
  or `scripts/install.sh`'s server prompt.

### 5.1 Opt-in delivery

The plugin is published with every release but is not in the main archive.
A person adds it with `g-mesh plugins install gdscript`.

**The install command exists and needs no change.** `g-mesh plugins
install <language>` (`core/src/cli/plugin_install.rs` 92-113, called only
by `cli::dispatch`, `core/src/cli/mod.rs:391`, by `find_callers`) downloads
`g-mesh-plugin-<language>-v<version>-<target>.tar.gz` and its `.sha256`
from this binary's own GitHub release (`install_release`, 217-262; layout
in `docs/architecture/plugin-distribution.md`, "Per-plugin release assets",
from GM-353), checks the digest (ADR 0027), unpacks into
`<exe dir>/plugins/gdscript/`, and prints the daemon-restart hint. Its
server step (`language_server`, 127-165) returns at once for a language
with no `language_servers::Language`, which is gdscript's case. `install
--from <path>` covers an offline machine.

**What a person sees on a Godot project without the plugin: already
built.** The catalogue entry is what makes it work. The bulk walk counts
files of catalogued languages with no discovered plugin
(`core/src/daemon/bulk_index.rs` 162-165, `languages::count_absent_files`;
the only caller by `find_callers`, unlinked) and records a `PluginAbsent`
outcome. Then:

- the session instructions list gdscript as absent, with the file count
  (`core-mcp/src/instructions.rs` 169-178, ADR 0022);
- `get_file_outline`, `find_definition` by position and `get_dependencies`
  on a `.gd` path refuse with a message carrying `g-mesh plugins install
  gdscript` (`core-mcp/src/not_indexed.rs`, `NotIndexed::absent`, the only
  caller of `CatalogueEntry::install_command` by `find_callers`);
- `g-mesh reindex` prints "gdscript has no plugin installed - its files are
  not indexed; install it with `g-mesh plugins install gdscript`".

**Who requires every catalogued language to be bundled.** One test and one
list:

- `core/tests/scripts/release_packaging_scripts.rs:898`
  `bundled_plugins_are_the_catalogue_languages`: catalogue ==
  `build-targets.sh --plugins` (found by `find_references` on
  `languages::CATALOGUE`, unlinked use).
- `scripts/build-targets.sh` `PLUGINS` (134-139): one list that both the
  main-archive staging loop (333-346, `BUNDLED_PLUGINS`) and
  `--asset-names` (429-450) iterate.

`--plugins` is read in 10 places besides that test (grep; shell and YAML, which g-mesh does
not index). They fall into two meanings:

| Meaning | Readers | After the change |
|---|---|---|
| every published plugin (catalogue, assets, crates, test sections) | `cut-release.sh:315` (`--plugins cargo`, version agreement), `test-plugin-spawns.sh:60-61`, `test-select.sh:275`, `test-sections.sh:113` (`core-spawns-<p>`), `prepare-release-assets.sh:154` (asset count), `release-smoke.sh:232` (asset leg, paired with `--asset-names` by position), the packaging test | unchanged: `--plugins` stays "published" |
| in the main archive | `release.yml:600` and `:797` (installed binary discovers each), `refresh-mcp-install.sh:234`, `test-install.sh:300`, the staging loop | switch to a new `--bundled` |

The rule:

- `PLUGINS` entries become `<language>:<kind>:<delivery>`, delivery
  `bundled` or `optional`. `--plugins [kind]` keeps printing every entry;
  `--bundled` prints the `bundled` ones. `BUNDLED_PLUGINS` is derived from
  the delivery field.
- `build_one`: bundled plugins are staged into `<stage>/plugins` as today;
  optional ones into a sibling stage that only `make_plugin_asset` reads, so
  the main archive never carries them. `--asset-names` keeps iterating
  every entry, so the asset is named, built, checksummed, listed in
  `SHA256SUMS` and uploaded by the existing release steps.
- The packaging test becomes two: catalogue == `--plugins`, and `--bundled`
  is a subset of `--plugins` naming every language but gdscript (its
  control: mark python optional, the second fails).
- `release-smoke.sh`: the bundled leg copies only the fixture
  subdirectories of `--bundled` languages (otherwise `hello.gd` makes
  reindex print "has no plugin installed", which the script turns into a
  failure, 180-185); the asset leg copies all and adds `gd` to the
  per-language extension loop (208). This leg is the release's proof that
  the gdscript asset installs and indexes.
- `mcp-smoke.py` (release.yml 652, the installed bundled binary): its
  `EXPECTED_FILES` stays without gdscript. Whether an un-indexed `hello.gd`
  in its fixture copy changes its outcome is checked in the packaging
  slice; if it does, the copy skips optional languages as above.
- `install.sh`/`install.ps1`: unchanged. They install the main archive
  and replace the whole install directory (`install.sh` 815-835), so an
  upgrade removes an opt-in plugin (Q6).
- `cut-release.sh`: unchanged; gdscript is crate-backed through
  `--plugins cargo`, so its `plugin_version` is checked against its crate.

In a checkout (tests, `cargo run`) discovery reads the repo's `plugins/`,
so gdscript is always present there; opt-in only affects installs.

## 6. Edit map

New crate `plugins/gdscript/` (model: `plugins/python`, minus `semantic*`,
`typeshed.rs`, `package.json`):

| Path | Contents |
|---|---|
| `Cargo.toml` | `g-mesh-plugin-gdscript` 4.43.0; deps `g-mesh-plugin-sdk` (feature `tree-sitter`), `g-mesh-wire`, `tree-sitter` (workspace), `tree-sitter-gdscript = "=6.1.0"`, `anyhow`, `serde`, `serde_json`; dev `g-mesh-manifest`, `tempfile` |
| `plugin.toml` | section 5 |
| `src/main.rs` | `run(GdExtractor, PluginSpec::from_manifest_str(...), None)` |
| `src/lib.rs` | modules, `LANGUAGE = "gdscript"`, `ENGINE = "tree-sitter"` |
| `src/syntax.rs` | `parse`, node-kind helpers, `res://`/relative path resolution |
| `src/project/mod.rs` | `ProjectContext`: Godot roots, class table, global names, mentions; `load`, `source_changed` |
| `src/project/godot.rs` | `project.godot` reader (`[autoload]`, `config_version`); ini-like, read as data |
| `src/project/facts.rs` | `resolution_facts` encoding and `resolution_delta` |
| `src/extractor/mod.rs` | `impl Extractor for GdExtractor` |
| `src/extractor/decls.rs` | section 2 nodes, `DEFINES`, signatures, doc comments |
| `src/extractor/types.rs` | receiver typing (3.3 rules 1-6) over scopes and the class table |
| `src/extractor/bodies.rs` | calls, references, signals, imports |
| `src/extractor/tests.rs` | unit tests per form |
| `tests/conformance.rs` | runs `plugins check` with `expect.toml` |
| `tests/indexing_writes_nothing_and_stays_offline.rs` | same shape as python's |
| `conformance/project/` | a small Godot project: `project.godot` with one autoload, `class_name` scripts with `extends` by name and by path, preload alias, typed/inferred receivers, signals, inner class, enum |
| `conformance/expect.toml` | the four acceptance criteria as linked-index assertions |
| `README.md` | what it resolves and what it does not |

Existing files: the list in section 5, plus `core-index/src/languages.rs`
`CATALOGUE` (one entry: `gdscript`, `[".gd"]`, `[".godot"]`).

Opt-in packaging (section 5.1):

| Path | Change |
|---|---|
| `scripts/build-targets.sh` | `PLUGINS` (134-139) gains the delivery field, `gdscript:cargo:optional`; `BUNDLED_PLUGINS` (140) from it; `plugins_of_kind` (143-) ignores the third field; new `--bundled` flag beside `--plugins` (425-428); `build_one` staging loop (333-346) stages optional plugins into a sibling stage that only `make_plugin_asset` reads; header comment (125-132) states the two lists |
| `scripts/release-smoke.sh` | fixture copy (173) per leg: `--bundled` languages for the bundled leg, all for the asset leg; `gd` in the per-language loop (208) of the asset leg |
| `.github/workflows/release.yml` | `--plugins` -> `--bundled` at 600 and 797 |
| `scripts/refresh-mcp-install.sh` | `--plugins` -> `--bundled` at 234 |
| `scripts/test-install.sh` | `--plugins` -> `--bundled` at 300 and in its fake `build-targets.sh` (580-582) |
| `core/tests/scripts/release_packaging_scripts.rs` | 894-905: split into catalogue == `--plugins` and `--bundled` == every catalogued language but gdscript; a test that the main archive's stage lacks `plugins/gdscript` while `--asset-names` names its asset |
| `docs/architecture/plugin-distribution.md` | "Per-plugin release assets" (426-449): bundled vs optional plugins |
| `README.md` (repo) | Godot: `g-mesh plugins install gdscript` |

Read for context: `plugins/sdk/src/lib.rs` 1-292 (trait), `graph.rs`
(builder, placeholders, open sites), `plugins/python/src/extractor/mod.rs`
188-277 (extract flow), `plugins/python/src/extractor/{decls,bodies,emit}.rs`,
`plugins/rust/src/project` (`source_changed` for a model built from
sources), `plugins/python/conformance/expect.toml` (format),
`docs/architecture/multi-language-plugins.md`.

## 7. Slicing

| Slice | Kind | Exit criterion |
|---|---|---|
| S2 scaffold | implement | crate builds, `g-mesh plugins check plugins/gdscript` passes on an empty-graph extractor; catalogue entry, `PLUGINS` entry with the delivery field and `--bundled` (no reader switched yet), bundle script, sections, ci.yml step, spawn map in; `test-sections.sh check-ci` green |
| S2b opt-in packaging | implement | section 5.1 readers switched and the staging loop split; `scripts/release-smoke.sh` on the host target passes both legs, the bundled archive has no `plugins/gdscript`, the asset leg indexes `hello.gd`; packaging tests green |
| S3 declarations | implement | outline of a conformance script lists class, funcs (static too), signals, vars (`@export`/`@onready`), consts, enum + members, inner class, with signatures and `##` docs |
| S4 project model + imports | implement | class table, Godot roots, autoloads; IMPORTS/SUPERTYPE_OF for both `extends` forms and `preload`/`load`; `get_dependencies` on the fixture follows them; `source_changed`/`resolution_delta` re-select dependents |
| S5 calls/references/signals | implement | 3.3-3.4: a typed cross-file call, a `class_name` static call, an inherited bare call, a `super` call and a `:=`-inferred call link; untyped sites counted |
| S6 review | review | fresh read of the diff against this note |
| S7 tests | tests | unit tests per form; `expect.toml` with the four criteria; 6-8 controls (below) |
| S8 verify | verify | `scripts/test-local.sh --base release-4.43.0`, controls in a throwaway worktree |
| S9 measure | measure | on `lovecraft-td`: index time, node/edge counts, error-node count, and for 10 sampled methods `find_callers` against a grep of call sites (recall/precision by receiver class) |

The `PLUGINS` entry has to land in S2: once `plugins/gdscript/` exists,
`test-select.sh` selects `core-spawns-gdscript`, which `test-sections.sh`
accepts only for a language of `--plugins`. The rest of the packaging is its
own slice S2b because its exit criterion is a release-smoke run, not a
plugin check, and it touches release workflows no other slice reads. S2b
can run in parallel with S3-S5 (disjoint files).

Controls (revert the code, the named test must fail):

1. `extends ClassName` resolution off: the SUPERTYPE_OF/IMPORTS expectation fails.
2. `res://` resolved against the g-mesh root instead of the Godot root (fixture with `project.godot` in a subdirectory): the preload IMPORTS expectation fails.
3. Typed parameter receivers ignored: the cross-file typed-call `callers` expectation fails.
4. Declared return types not read (`x := Foo.make()`): the inferred-call expectation fails.
5. Inherited lookup stops at the own class: the bare inherited-call expectation fails.
6. `source_changed` answers `None`: renaming a method's declaring `class_name` leaves a caller stale (unit test on the delta).
7. `emit_signal("x")` literal not read: the signal `references` expectation fails.
8. `record_untyped_receiver_calls` not called: the untyped-count unit test fails.
9. (packaging, S2b) `build_one` stages optional plugins into the main stage: the "main archive lacks `plugins/gdscript`" packaging test fails.

Out of scope for this release:

- `.tscn`/`.tres` files (script attachments, signal connections in scenes):
  next release, own task (Q4).
- Keeping an opt-in plugin across an upgrade (Q6).
- `uid://` references (none in `lovecraft-td` `.gd` files).
- A semantic tier of any kind (Godot LSP excluded, section 1).
- Duck-typed receivers (untyped `x.f()`): counted, not guessed.
- Engine API symbols (`Node.add_child`): no nodes, no edges.
- Autoloads pointing at a `.tscn`.
- `get_node("Path")` / `$Path` typing (needs the scene tree).

## 8. Owner decisions (2026-12-26) and open questions

Q1-Q5 were answered on 2026-12-26 and the design approved ("Одобряю
(Recommended)"). Each decision is recorded under its question with the
chosen label verbatim.

**Q1. Should connecting a signal count as a call of the handler?**
Godot code rarely calls a handler like `_on_enemy_died` directly; it
connects it (`enemy.died.connect(_on_enemy_died)`) and Godot calls it
when the signal fires. Today's design records only "referenced here".
- (a) **References only (recommended).** `find_callers(_on_enemy_died)`
  is empty; `find_references` shows the connect line. Honest: nothing in
  the code calls it. Risk: someone asking "who calls this?" sees nothing
  and must know to ask for references.
- (b) Also a call edge from the signal to the handler. `find_callers`
  then shows "called by signal `died`". Convenient, but it is an edge no
  line of code makes, and a handler connected in a scene file still
  shows nothing.

Decision: "Только как ссылку (Recommended)" = (a), references only.

**Q2. Does using another script's `class_name` count as a dependency?**
GDScript has no import lines; a script uses `Enemy` anywhere and Godot
finds it by name. `get_dependencies` can show only `extends`/`preload`/
`load`, or every class the script mentions.
- (a) **Every mentioned project class (recommended).** The dependency
  view matches reality (a script that calls `Grid.cell_at()` depends on
  `grid.gd`). Risk: wide fan-out; a hub class like `Config` shows
  hundreds of importers.
- (b) Only `extends`, `preload` and `load`. Small, literal answers, but
  `get_dependencies` misses most real dependencies in a project like
  `lovecraft-td`, where 576 of 652 scripts are reached by `class_name`.

Decision: "Все упомянутые классы (Recommended)" = (a).

**Q3. Index the `addons/` folder?** `lovecraft-td/addons/gdUnit4` is a
third-party test framework copied into the repo: 236 of 652 scripts.
- (a) **Index it (recommended).** The 234 test scripts extend
  `GdUnitTestSuite` and call its asserts, so their inheritance and calls
  resolve. Cost: about a third more files, and search results can show
  framework code.
- (b) Skip `addons/` like `node_modules`. Smaller, game-only answers;
  test scripts' base class and assert calls then go unresolved.

Decision: "Индексировать (Recommended)" = (a), `addons/` is indexed.

**Q4. Scene files (`.tscn`): this release or the next?** Scenes attach
scripts to nodes and wire signals to methods
(`[connection signal="pressed" ... method="_on_pressed"]`).
- (a) **Next release, own task (recommended).** This release delivers the
  four criteria on `.gd` files. Risk: handlers wired only in scenes show
  no caller until then.
- (b) This release. Scene-wired handlers get callers now, at the cost of a
  second file format (claiming `.tscn` in the manifest) and about two more
  slices.

Decision: "Следующий релиз (Recommended)" = (a).

**Q5. Ship it bundled in every g-mesh install, or as an opt-in plugin?**
- (a) **Bundled (recommended).** It works out of the box for any Godot
  project; the release packaging already requires every catalogued
  language to be bundled. Cost: each archive grows by one binary
  (a few MB, the grammar is 2.2 MB of C).
- (b) Opt-in (`g-mesh plugins install gdscript`). Smaller default install,
  but it needs a packaging rule for a catalogued-but-not-bundled plugin,
  which does not exist today.

Decision: "Ставить по желанию" = (b), opt-in. Section 5.1 designs the rule.

**Q6. Should an upgrade keep an opt-in plugin?** Decision: "Пока ставить заново вручную (Recommended)", option (a). The installer
(`install.sh`, `install.ps1`) replaces the whole g-mesh folder with the new
release, so a person who ran `g-mesh plugins install gdscript` loses it at
the next upgrade. Godot files then stop being indexed until they run the
command again; g-mesh says so (the "not installed, install it with ..."
message of section 5.1), but nothing reinstalls it.
- (a) **Accept it for this release, reinstall by hand (recommended).** No
  installer change; the message tells the person what to type. Risk: after
  every upgrade, Godot answers are missing until someone notices the
  message.
- (b) The installer carries opt-in plugins over: before replacing the
  folder it notes which optional plugins were installed and fetches the
  same plugins for the new version. Upgrades keep Godot support, but it
  changes both installers (shell and PowerShell) and their tests, about one
  more slice, and an upgrade then also needs network access for each such
  plugin.
