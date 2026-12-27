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

Out of scope for GM-755 (Q4: next release). Consequence: a method called only
through a scene's `[connection ... method="_on_pressed"]` shows no caller.
Designed by GM-794 in [section 9](#9-scenes-tscn-gm-794).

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

## 9. Scenes (`.tscn`), GM-794

Status: design (GM-794/S1), approved. Owner decisions 2026-12-27 (9.9):
Q7 "Сцена как один файл (Recommended)" (option a), Q8 "Да, и ссылка на
сигнал (Recommended)" (option a).
Line numbers are 1-based at `4eb2cf48` (release-4.44.0, version bump on
main `91be8368`; the plugin's code equals main's, so the main checkout's
g-mesh index answered the cross-file questions). No production or test
change in this slice.

Goal: a scene that attaches a script or wires a signal to a method is
visible to the structural tools. Today a handler connected only in a scene
has no reference at all, and a script used only by a scene has no
reference or importer.

Acceptance (from the task): on `lovecraft-td` every `[connection]` handler
that exists in its target script gets a reference edge from its scene
(hand-checked, precision 100%, misses classed); an attachment gives a
scene -> script reference, and `find_references` on a scene-only script's
class lists its scene; a malformed or truncated `.tscn` does not fail
indexing (bounded, logged); saving a `.tscn` re-resolves its edges.

### 9.1 Survey of the 19 scenes

Line probe over `lovecraft-td` (scratch script, not committed). 16 scenes
are under `addons/gdUnit4`, 3 are the game's own (`scenes/main.tscn`,
`tools/editor/map_editor.tscn`, `tools/proto/map_viewer.tscn`: 6 lines
each, one script on the root node, no connections). No `.tres`, `.scn` or
`.escn` file exists. `project.godot` names `run/main_scene=
"res://scenes/main.tscn"` and has no `[autoload]`.

| Form | Count | Notes |
|---|---|---|
| `[gd_scene format=3]` / `format=4` | 18 / 1 | `uid="uid://..."` in 15 headers, `load_steps=` in 8; neither is needed |
| `[ext_resource type=.. path=.. id=..]` | 36 | every one has `path="res://..."`; **none has a `uid=` attribute** |
| ext_resource `type` | Script 23, PackedScene 12, Texture2D 1 | 22 distinct scripts (`GdUnitUpdateClient.gd` attached in 2 scenes) |
| ext_resource `id` styles | 17 plain (`"1"`, `"7"`), 19 Godot 4 (`"1_j37cs"`, `"1_main"`) | an opaque string; `ExtResource("..")` names it |
| `[node ...]` | 205 | 186 with `parent=`, 110 with `unique_id=` (format 4) |
| `script = ExtResource("..")` under a node | 23 | 18 on the root node, 5 on a child (`TcpServer`, `GdUnitTcpClient`, `ProgressBar`, `GdUnitUpdateClient` x2) |
| `[node ... instance=ExtResource("..")]` (instanced sub-scene) | 12 | all on child nodes: **no inherited scene** (a root node with `instance=`) |
| `[sub_resource type="GDScript"]` (built-in script) | 0 | 40 other sub_resources (styles, shortcuts) |
| `[editable path=..]` | 0 | |
| `[connection signal from to method]` | 45, in 11 scenes (all `addons/`) | `binds=` 10, `flags=18` 4; neither changes the target |
| connection `to="."` | 34 | the root node's own script |
| connection `to=` a child | 11 | all `to="VBoxContainer/MainPanel"` in `GdUnitInspector.tscn`, an instanced sub-scene: the script is the sub-scene's root script (`GdUnitInspectorTreeMainPanel.gd`) |
| connection `from=` a child | 39 | 11 of them from an instanced sub-scene whose script declares the signal (`GdUnitInspectorStatusBar.gd`, `select_error_next` ...); the other 34 signals are engine signals (`pressed`, `item_selected`) |
| a line starting with `[` inside a multi-line string | 0 | the parser must still not take one for a section header |

Handlers: 44 of 45 are declared in their target script, all as its own
member (none inherited). The one miss is
`GdUnitInspector.tscn:68`, `method="_on_status_bar_tree_view_mode_changed"`
on `VBoxContainer/MainPanel`: no script declares it (a stale connection,
which Godot reports when the scene loads). Its class: *handler absent from
the target script*.

Scripts naming scenes: 25 `"res://....tscn"` string literals in `.gd`
files (preload/load and test fixtures, some of paths that do not exist,
`res://foo/my_scne.tscn`).

### 9.2 What a scene becomes in g-mesh's model

Checked against the plugin interface (section 5) and core:

- **Claim.** The SDK routes a file to the plugin by the manifest's
  `[plugin.languages] extensions` (`run.rs` `claims`, 804-806, used by
  `file_changed` 653-660), and the bulk walk iterates the same list
  (`bulk_index`, 171-195, `walk_project(root, &spec.extensions, ..)`).
  The plugin's own model walk has its own list
  (`ProjectContext::load`, `project/mod.rs` 142-188, line 146
  `[".gd", ".godot", ".gdignore"]`). Core's one per-language table must
  match the manifest: `core-index/src/languages.rs` `CATALOGUE` (106) is
  checked against every `plugin.toml` by
  `languages/tests.rs` `every_catalogue_entry_matches_its_real_plugin_manifest_extensions`
  (66-80). So `.tscn` is added in three places: `plugin.toml`
  extensions, `CATALOGUE`, and the model walk.
- **Without the plugin** (opt-in, Q5) a `.tscn` then counts toward the
  "gdscript has no plugin installed" file count and its path gets the
  install hint, like a `.gd` (section 5.1). Intended.
- **Non-code file in core.** Core has nothing language-specific per file:
  a `.tscn` is a `File` node with the graph the plugin returns. A file with
  no declarations is already a shape core stores (a `.gdignore`d script is
  a bare `File` node, `extractor/mod.rs` 46-48). Core has no file-size
  limit (grep: none in `core`, `core-index`, `plugins/sdk`), so the parser
  bounds itself (9.3).
- **The scene node** is the file's own `File` node, the source of every
  edge below. Edges from a `File` node are an established shape: GDScript
  class-level references (`bodies.rs` 136-137) and Python module-level
  code (`plugins/python/src/extractor/mod.rs` 263-265) use it.
- **What a result row shows.** `find_references` renders one row per
  referencing symbol (`core-mcp/src/find_references.rs` 212: a `File`-kind
  row has no `startLine`/`qualifiedName`), and `plugins check` writes it as
  `"path:"` (`core/src/cli/plugin_check/expectations.rs` 71-80). So with
  the `File` node as source, `find_references(_on_pressed)` lists
  `addons/.../GdUnitInspectorToolBar.tscn` without a line, once per scene
  however many connections it has. Whether scene nodes should become
  symbols instead is Q7.
- Each edge's own location (the placeholder's range) is the attribute
  value it was read from: `method="..."` for a handler, `script =
  ExtResource(..)` for an attachment, `path="..."` for an import.

### 9.3 Parsing

**Hand parser, no crate.** The format needed is small: one-line section
headers `[tag key=value ...]` and, under a `[node]`, the property line
`script = ExtResource("id")`. A crate would bring a parser for every
variant type for a subset this small, and no grammar for the format is in
the workspace. A new module `src/tscn.rs`, pure (text in,
`Scene` out, no project), unit-tested on its own.

The scanner, one pass over lines:

- Tracks whether it is inside a property value: an open string (unescaped
  `"` count odd, `\"` and `\\` escapes honoured) or an open `[`/`{`/`(`
  outside strings. A line starting with `[` is a header only outside a
  value. Godot writes multi-line strings (`text = "a\n[b]"`) and
  dictionaries across lines, so without this a label's text could forge a
  `[connection]`.
- A header: tag, then `key=value` pairs, value a quoted string,
  `ExtResource("..")`/`SubResource("..")`, a bare token, or a bracketed
  list (`binds= [7]`). Unknown tags and keys are skipped.
- Records: `[ext_resource]` -> `id -> (type, path, range of the path
  value)`; `[node]` -> its scene path (`"."` for the root, `name` under
  `parent="."`, else `parent/name`), `instance=` id, and its `script =`
  line if one follows before the next header; `[connection]` -> `signal`,
  `from`, `to`, `method` with the `method` value's range.
- Property values other than `script` are skipped without being stored:
  a scene with a megabyte `PackedByteArray` costs one linear scan.

**Bounded on malformed input**: no recursion in the scanner; a value left
open at end of file (truncated scene, unterminated string) stops the scan
there and keeps what was read before it. Any malformed header (no closing
`]`, a missing `id`/`path`/`method`) drops only that record. The extractor
then marks the file as having syntax errors (`mark_syntax_errors`, as a
`.gd` parse error does) and logs one line per extraction of that file
through the SDK's `log_line!` naming the file and line. The SDK's
`extract_caught` (`run.rs` 1015-1040) already turns a panic into a skipped
file; the parser must not rely on it.

### 9.4 Edges

Every path is resolved like a script's `res://` path (section 4) against
the scene's Godot root. A node's script is found by `node_script(scene,
node_path)`:

1. The node is in the scene's own table: its `script =` attachment; else,
   if it is an instance, the root script of the instanced scene.
2. Otherwise the longest prefix of the path that is an instance node, and
   the rest of the path looked up in that sub-scene (a connection to a
   child of an instanced scene, or a node overridden through it).
3. An inherited scene (root node with `instance=`): a path not in the own
   table is looked up in the base scene.

The lookup reads other scenes from the project model (9.5), never the
disk, follows at most 24 scene hops (`types.rs` `MAX_DEPTH`) and keeps a
visited set, so an instance cycle (A instances B instances A) ends.

| Scene form | Edges, from the scene's `File` node |
|---|---|
| `[ext_resource type="Script" path=P]` used by a `script =` | IMPORTS to P's file (`specifier` = P) and REFERENCES to P's script class |
| `[ext_resource type="PackedScene" path=P]` used by an `instance=` | IMPORTS to P's file |
| `[connection ... to=T method=M]` | REFERENCES to member M of `node_script(T)`'s class, looked up through its `extends` chain; no edge when none is found |
| `[connection signal=S from=F ...]` | (Q8) REFERENCES to signal S of `node_script(F)`'s class, when a project script declares it |
| `[gd_scene]`, `[sub_resource]`, Texture/other ext_resources, `binds`, `flags` | none |

- The IMPORTS rows reuse `Imports::file_import`'s shape (a
  `ResolvedModule` placeholder with a `File` scope, `imports.rs`
  177-183), so core links them when the target file exists and re-links
  when it appears. That makes `get_dependencies(Incoming)` on a scene-only
  script list its scene, consistent with Q2 (a used class is a
  dependency).
- The REFERENCES onto a member reuse the cross-file branch of
  `Bodies::member_edge` (`bodies.rs` 552-575): a `PendingSymbol`
  placeholder scoped to the declaring file, keyed by its qualified name
  (`member_target`, 613-622). The REFERENCES onto a script class reuse
  `Bodies::class_reference` (579-599), including its rule that a script
  without `class_name` is keyed by its `res://` path with no `key_path`.
  A scene is never the declaring file, so every such edge is a
  placeholder that `graph::symbol_links` repoints; a renamed handler
  leaves it unlinked, not wrong.
- Handler lookup is `Resolver::find_member` (`types.rs` 166-182) on the
  script class, so an inherited handler (`Base._on_pressed` connected on a
  `Derived` node) resolves. A miss is either an engine method
  (`to="." method="hide"`) or a stale connection; neither gets an edge,
  and neither is guessed.
- Connections stay references only (Q1, "Только как ссылку
  (Recommended)"): `find_callers(_on_pressed)` stays empty,
  `find_references(_on_pressed)` lists the scene.
- **Scripts naming scenes.** `preload("res://ui/hud.tscn")` /
  `load(..)` in a `.gd` today makes no edge (3.2: "those files are not
  indexed"). With scenes indexed that reason is gone: such a literal
  becomes an IMPORTS edge to the scene file, a missing scene path an
  unlinked one (the existing shape for a missing script). Decided here,
  not asked: it is the same rule 3.2 applies to scripts.

Expected on `lovecraft-td`: 23 attachment REFERENCES + 23 IMPORTS, 12
sub-scene IMPORTS, 44 handler REFERENCES (the 45th is the stale one), and
with Q8 (a) 11 signal REFERENCES.

### 9.5 Project model and incremental re-selection

How re-selection works today (by `find_callers`/`find_references` and
reading): core calls `source_changed` through the SDK's `file_changed`
(`run.rs` 653-700: presence, then `source_changed`, then `extract` of the
same file); the plugin answers `ResolutionDelta::Affected { files }`
(`project/mod.rs` `source_changed` 294-319, `dependents` 329-362); core
re-extracts each named file (`core/src/ingest/apply.rs`
`reextract_affected` 410-, a share above `FALLBACK_SHARE_PERCENT` becomes
a whole-language reindex). `Extractor::load_project` and `source_changed`
have no resolved caller by `find_callers` (the SDK calls them through the
generic `E: Extractor` in `plugins/sdk/src/run.rs`: `bulk_index` 177,
`Session::load_project` 400-401, `resolution_changed` 611,
`Session::source_changed` 785-790).

Model change: `ProjectContext` gains `scenes: BTreeMap<String,
SceneFacts>`, filled by `load` (the walk adds `.tscn`) and kept by
`source_changed`. `SceneFacts` is what *other* files' extraction reads of a
scene: its node table (path -> attached script, path -> instanced scene,
its base scene) with paths resolved, and `paths`, every script and scene
path it names (resolved, including ones that do not exist). Connections
are not facts: no other file reads them.

`source_changed`, dispatched on the extension:

| Saved | Model update | `Affected` |
|---|---|---|
| a `.tscn`, facts unchanged (a connection, a property, a node without script) | replace its `SceneFacts` | none: only the scene's own edges change, and this round trip re-extracts it |
| a `.tscn`, facts changed (an attachment, an instance, a node renamed) | replace | every scene whose `paths` reach it, transitively (a scene connecting to a node inside it) |
| a `.tscn` created or deleted | insert / remove | the same closure, so a scene that instanced a not-yet-existing path re-resolves (`files_created = false` stays: the created file's own `source_changed` selects them, as for scripts) |
| a `.gd` whose class facts changed (today's rule) | today's | today's closure, which now also walks `scenes`: a scene is selected when its `paths` name a selected script or a selected scene, and a selected scene selects the scenes instancing it. Scenes never select scripts: no script reads a scene's facts |

So renaming `_on_pressed` in `hud.gd` (a member-name change, so class
facts changed) re-extracts `hud.tscn`, whose edge then stops linking. A
body-only edit of `hud.gd` selects nothing, as today. Editing the scene
alone re-resolves its own edges in the same round trip.

`script_path`'s case folding (`project/mod.rs` 214-224) looks the target
up among scripts and scenes, so a scene path differing only in case
resolves on a case-insensitive volume as a script path does.
`resolution_facts` is unchanged: no new watch file.

### 9.6 Decided out (no owner question)

- **`.tres` resources**: none in `lovecraft-td`; a `.tres` attaches a
  script through a `[resource] script = ExtResource(..)` section, the same
  parser would read it. Own task when a project has them.
- **`uid://` references**: no `ext_resource` in `lovecraft-td` has a
  `uid=` attribute, and Godot 4 writes `path=` next to every `uid=` and
  falls back to it. The parser reads `path`; a `path="uid://..."` (no file
  path at all) resolves to nothing and is counted in the plugin's log line,
  not guessed. Resolving uids needs every scene header and `.uid` sidecar.
- **Autoloads pointing at a `.tscn`**: `lovecraft-td` has no autoload.
  It stays as section 3.1 records it (unresolved). With scenes in the
  model it could later resolve to the scene's root script.
- **`$Path` / `get_node("Path")` typing** from the scene tree: needs the
  reverse map (which scene a script runs in), ambiguous when one script is
  attached in several scenes (`GdUnitUpdateClient.gd`: 2). Out; it would
  feed receiver typing, GM-793's area.
- **`run/main_scene`** in `project.godot`: no edge (an entry point, not a
  dependency).
- **Built-in scripts** (`[sub_resource type="GDScript"]` with
  `script/source`): none here; no edge.

### 9.7 Edit map

Functions to change (1-based lines at `4eb2cf48`):

| File | Lines | Change |
|---|---|---|
| `plugins/gdscript/plugin.toml` | 17 | `extensions = [".gd", ".tscn"]` |
| `core-index/src/languages.rs` | 106 | gdscript entry `extensions: &[".gd", ".tscn"]` |
| `plugins/gdscript/src/lib.rs` | 5-7 | `pub mod tscn;`; crate doc names scenes |
| `plugins/gdscript/src/tscn.rs` | new | 9.3 scanner: `Scene`, `ExtResource`, `SceneNode`, `Connection`, `parse(source) -> (Scene, Option<Malformed>)`; a `tests` module |
| `plugins/gdscript/src/syntax.rs` | 123-134, 136-166 | `ResourcePath::Scene(String)` for a `.tscn` path inside the Godot root; `resolve_resource` splits path normalisation from the `.gd` check |
| `plugins/gdscript/src/extractor/imports.rs` | 79-94 (`extends` match), 152-160 (`path_import`) | sites by role: `extends "x.tscn"` is not a script, no edge (new arm beside `NotScript`); `preload`/`load` of a scene -> `file_import` (9.4) |
| `plugins/gdscript/src/project/mod.rs` | 1-26 (module doc), 121-137 (`ProjectContext`: `scenes`), 142-188 (`load`: walk `.tscn`, parse into `SceneFacts`), 214-224 (`script_path` over scenes too), 294-319 (`source_changed`: dispatch on extension), 329-362 (`dependents`: scenes in the closure) | 9.5 |
| `plugins/gdscript/src/project/scenes.rs` | new | `SceneFacts::of(scene, path, res_root, project)`, `ProjectContext::node_script` (9.4 rules 1-3, depth cap, visited set), `scene_dependents` |
| `plugins/gdscript/src/extractor/mod.rs` | 1-9 (doc), 31-65 (`extract_with_census`) | a `.tscn` path goes to `scene::emit_scene` after the `is_ignored` check; returns an empty `CallCensus` |
| `plugins/gdscript/src/extractor/scene.rs` | new | 9.4 table; uses `Resolver::new(project, path, &ScriptFacts::default())`, `find_member`, `class_path`, `has_class_name` |
| `plugins/gdscript/src/extractor/bodies.rs` | 579-599, 613-622 | factor the cross-file target of `class_reference` and `member_target` into `pub(super)` free functions the scene emitter shares |
| `plugins/gdscript/src/extractor/types.rs` | 41-43 | `ClassRef::script_class` becomes `pub(crate)` (only change in GM-793's file) |
| `plugins/gdscript/README.md` | | scenes: what is read, what is not (9.6) |
| `plugins/gdscript/conformance/project/game/` | new files | `ui/hud.tscn` (root script, a child with its own script, an instanced `ui/button_row.tscn`, connections to `.`, to the instanced node, to an inherited handler, to an engine method, one stale), `ui/hud.gd`, `ui/button_row.{tscn,gd}`, `ui/base_panel.gd`; a `preload` of the scene from an existing script |
| `plugins/gdscript/conformance/expect.toml` | append | `[[references]]` handler -> `"game/ui/hud.tscn:"`, scene-only script class -> its scene, inherited handler; `[[importers]]` of `ui/hud.gd` and `ui/button_row.tscn`; the stale and engine-method handlers have no row |

Functions to read: `plugins/sdk/src/run.rs` `file_changed` (653-730),
`claims` (804-806), `extract_caught` (1015-1040); `plugins/sdk/src/emit.rs`
`GraphEmitter::placeholder`/`placeholder_edge`/`mark_syntax_errors`;
`plugins/gdscript/src/extractor/types.rs` `Resolver` (104-368);
`core/src/ingest/apply.rs` `reextract_affected` (388-470);
`core/src/cli/plugin_check/expectations.rs` 66-90 (row format).

**GM-793 interaction.** GM-793 (member-chain and override receiver
typing) edits `extractor/types.rs` and `project/classes.rs`. This work
calls `Resolver::new`, `find_member`, `class_path`, `has_class_name` and
changes one visibility in `types.rs`; it does not touch `classes.rs`. The
code slice branches after GM-793 lands and adapts to any signature it
changed; if GM-793 changes how `find_member` walks overrides, the
inherited-handler expectation is the test that notices.

### 9.8 Slicing

| Slice | Kind | Exit criterion |
|---|---|---|
| S2 code | implement | 9.7 edit map; `g-mesh plugins check plugins/gdscript` passes with the new fixture files; catalogue test green |
| S3 review | review | fresh read of the diff against this section |
| S4 tests | tests | behaviours below pinned; 7 controls (8 with Q8 (a)) |
| S5 verify | verify | `scripts/test-local.sh --base release-4.44.0`; controls in a throwaway worktree |
| S6 measure | measure | on `lovecraft-td`: all 45 connections checked by hand against `find_references` of each handler (44 rows, 1 classed stale), the 23 attachments by `find_references` on each script class and `get_dependencies(Incoming)` on 3 scene-only scripts, the 12 instances by `get_dependencies(Outgoing)`; a live edit through the daemon: rename a handler in a `.tscn` and in its script, each re-resolves; a truncated copy of a scene indexes with a log line; index time before/after |

Behaviours to pin (unit tests in `tscn.rs`, `project/tests.rs`,
`extractor/tests/scenes.rs`; conformance in `expect.toml`):

1. Header recognition, ids of both styles, node paths for root/child/
   grandchild, `script =` bound to the node above it.
2. A `[`-line inside a multi-line string or dictionary is not a header.
3. Truncated / unterminated scene: records before the break kept, file
   marked with syntax errors, no panic.
4. Handler on `.`, on a child with its own script, on an instanced
   sub-scene node, on an inherited method; no edge for an engine method or
   a stale handler.
5. Attachment: REFERENCES to the script class (with and without
   `class_name`) and IMPORTS to its file; instance IMPORTS.
6. Re-selection: a script's member rename selects the scene attaching it
   and the scenes instancing that scene; a scene's attachment change
   selects scenes instancing it; a connection-only edit selects nothing.
7. Instance cycle ends.

Controls (revert the code, the named test must fail):

1. `node_script` stops at the own table (no instance following): the
   instanced-node handler expectation fails.
2. String/bracket tracking off in the scanner: the forged-header unit test
   fails.
3. Handler lookup on the own class only (no `extends` chain): the
   inherited-handler expectation fails.
4. Attachment REFERENCES not emitted: the scene-only script's
   `[[references]]` expectation fails.
5. `dependents` ignores `scenes`: the "member rename selects its scene"
   delta test fails.
6. A `.tscn`'s `source_changed` answers `None`: the "attachment change
   selects the instancing scene" delta test fails.
7. Truncation handling drops `mark_syntax_errors`: the truncated-scene test
   fails.
8. (Q8 (a) only) signal references not emitted: the signal
   `[[references]]` expectation fails.

The catalogue/manifest agreement is already pinned by
`every_catalogue_entry_matches_its_real_plugin_manifest_extensions`.

### 9.9 Owner questions

**Q7. What should a scene look like in g-mesh's answers: one file, or a
list of its nodes?** A scene file (`hud.tscn`) holds a tree of nodes
(`Root`, `Root/Buttons/Start` ...). When a button's `pressed` signal is
wired to `_on_start_pressed`, g-mesh must say *something* referenced that
method.
- (a) **The scene as one file (recommended).** `find_references
  (_on_start_pressed)` answers "`ui/hud.tscn`", with no line number and one
  row per scene even if four buttons use the same handler. The outline of a
  `.tscn` is empty. Benefit: nothing new in g-mesh's model, no extra search
  results (`lovecraft-td` has 205 scene nodes). Risk: the answer names the
  scene but not which button or line; the reader opens the file to see.
- (b) Every scene node becomes an entry. The answer reads "`ui/hud.tscn`
  › `Buttons/Start`" with its line, and `get_file_outline` on a `.tscn`
  lists the node tree with each node's type and script. Benefit: precise
  answers, a scene browsable like code. Risk: about 200 more entries on
  `lovecraft-td` (thousands on a large game) that also surface in name and
  semantic searches; roughly one more slice of work, and a new kind of
  entry the other languages do not have.

**Q8. Should a scene's wiring also count as a use of the signal?**
`[connection signal="select_error_next" from="StatusBar" ...]` uses the
signal `select_error_next`, which `GdUnitInspectorStatusBar.gd` declares.
In code, `status_bar.select_error_next.connect(f)` already shows up under
`find_references(select_error_next)` (section 3.4).
- (a) **Yes, a reference to the signal too (recommended).**
  `find_references(select_error_next)` then lists the scene, so "where is
  this signal wired?" has the same answer for code and scenes. Only
  signals a project script declares get an edge: 11 of the 45 connections
  in `lovecraft-td`; engine signals such as a button's `pressed` have no
  entry in g-mesh to point to. Risk: small; one more lookup per
  connection, through the node that emits the signal.
- (b) No, only the handler, as the task was scoped. A signal wired only in
  scenes shows no references. Risk: a reader concludes such a signal is
  unused and deletes it, which breaks the scene at load.
