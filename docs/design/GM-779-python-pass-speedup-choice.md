# GM-779/S2: which cheap fix for the cold Python pass, and is option B needed

Input: `docs/results/GM-779-cheap-checks.md` (S1, the measurements) and
`docs/design/GM-767-python-pass-speedup.md` (option A shipped, option B in
section 7). Target: on brushwork without a `.venv`, Python receiver-call
answers complete in at most 30 s after a cold start, with the same 609
project edges and at most 3 GB peak memory.

No new measurement in this slice. The only new facts are read-only looks at
the installed pyright 1.1.414 (section 2.2).

## 1. Summary

- **Recommendation: no option B.** Use a pyright *configuration* that points
  pyright at a trimmed copy of its own bundled typeshed: the standard
  library stubs whole, and of the 201 third-party stub packages only those
  whose module is installed in the project's `.venv` (variant **T1**). On
  brushwork without a `.venv` that is S1's arm c2b: 15.2 s, 0.58 GB,
  609 of 609 edges, unmodified pyright.
- Not recommended: patching pyright (c3b), import-closure pruning, the c2a
  settings (`useLibraryCodeForTypes: false` and friends).
- Two things must be measured before the change ships (section 5, slice
  S1 of the follow-up task): the trim *without* c2a's settings (S1 measured
  c2b only on top of c2a), and the trim with a real `.venv` and on a project
  whose receiver types come through third-party stubs.

## 2. What the cost is, and what each option removes

S1 located the cost: for every definition answer that lands in a stub,
pyright's source mapper (`_isStubThatShouldBeMappedToImplementation` and
`getSourceFilesFromStub`) looks for the matching implementation across
every import root, and typeshed's `stubs/` contributes 201 of those roots.
Both fast arms remove exactly that lookup, one by removing the roots (c2b),
the other by skipping the lookup (c3b).

### 2.1 Options compared

| option | brushwork no `.venv`: wall s / pyright CPU s / peak GB | project edges | pyright change | maintenance | with a real `.venv` |
|---|---|---|---|---|---|
| today (A) | 297.7 / 377.3 / 2.57 | 609 | none | none | 47.5 s, 1,274 edges (GM-767, other day, other load) |
| **c2b: typeshed trimmed to `stdlib/`** (+ c2a) | **15.2 / 25.3 / 0.58** | 609 | none (settings) | rebuild the trimmed copy when the pyright version changes (keyed by typeshed `commit.txt`) | not measured; risk below |
| c2a: no library code, empty `stubPath`/`extraPaths` | 325.2 / 424.5 / 2.53 | 609 | none | none | would *lose* types: `useLibraryCodeForTypes: false` stops pyright reading untyped installed libraries |
| c3b: patched pyright, no stub-to-source mapping | 23.9 / 34.9 / 0.70 | 609 | one-line patch of `dist/pyright-internal.js` | see 2.3: breaks the hash-pinned managed install, cannot apply to a `PATH` pyright, re-found per upgrade in a minified bundle | not measured |
| c3a: patched `getSourceFilesFromStub` | 33.7 / 51.8 / 0.57 | 609 | patch | as c3b | not measured |
| pruning (import closure) | 284.5 / 358.2 / 2.53 | 609 *only* with a same-directory import rule g-mesh lacks (17 lost without it) | none | g-mesh's import graph must resolve like pyright, or edges vanish silently | not measured |
| c3b + pruning | 14.6 / 22.7 / 0.68 | 609 | patch | both of the above | not measured |
| B: 4 servers over file shards (GM-767) | 48.5 (with A) | 609 | none | `LspBridge` holds N clients, readiness/restarts/incremental routing per shard | A alone 47.5 s; B adds less |

Option B costs ~1 GB and up to 4 busy cores for a 3.7x gain on top of A;
c2b gives 19.6x on top of A (297.7 to 15.2 s) with 2 GB *less* memory and
no new moving part in the bridge. B and the trim attack different things (B
splits the work, the trim removes most of it), so they could be combined,
but nothing left after the trim needs it: 15.2 s is half the target.

### 2.2 Layout of the bundled typeshed (read-only look, pyright 1.1.414)

- `<pyright package>/dist/typeshed-fallback/` holds `stdlib/` (4.7 MB),
  `stubs/` (23 MB, 201 distributions, each `stubs/<Dist>/<module>` plus
  `METADATA.toml`) and `commit.txt` (`289e5d3568961c8bcd33d01eef5b7ec5e1ad33ad`).
- The package directory is reachable from what the plugin already resolves:
  the managed install's script is `node_modules/pyright/langserver.index.js`
  (`MANAGED_PYRIGHT`), and the `PATH` command is a link to the same file
  (`/opt/local/bin/pyright-langserver -> ../lib/node_modules/pyright/langserver.index.js`).
  On Windows the `PATH` candidate is npm's `.cmd` shim, whose package sits
  at `<shim dir>/node_modules/pyright`.
- brushwork's `.venv` (GM-767's clone) has 5 packages that ship no types of
  their own and have typeshed stubs: `defusedxml`, `psutil`, `pygments`
  (`stubs/Pygments`), `tinycss2`, `webencodings`. T1 keeps these 5 of 201.

### 2.3 Why not the patched pyright (c3b)

- The managed install (`g-mesh servers install python`, GM-773) unpacks a
  tarball checked against a pinned sha512 (`core/src/cli/servers/pins.rs`).
  A patched file is no longer what the pin proves; we would have to ship and
  pin our own bundle, or patch after the check.
- A `PATH` pyright belongs to the user; g-mesh does not edit it. A
  `node --require` hook that replaces the method on the prototype avoids
  editing files but needs g-mesh to start node itself (the `PATH` candidate
  is a shebang script today) and depends on a private method name inside a
  minified bundle; any pyright upgrade can rename it and the hook then
  silently does nothing (slow again) or throws.
- It changes answers, not just cost: with the mapping off, a definition
  that lands in a *project's own* `.pyi` stub is no longer mapped to the
  `.py` beside it. g-mesh indexes both, so such an edge would move from the
  implementation to the stub node. brushwork has no such stubs, so S1
  could not see it. The trim leaves the project's own roots alone.

### 2.4 The trim's risk: projects that rely on third-party stubs

What is known:

- Without a `.venv`, pyright still resolves `import requests` to typeshed's
  `stubs/requests` and types receivers through it. S1's c2b moved 11 such
  answers (stub to nothing) on brushwork; none was a project edge.
- With a `.venv`, an installed package without its own types (no
  `py.typed`) is typed from typeshed's stub when one exists; without it,
  pyright reads the library's source (`useLibraryCodeForTypes`, on by
  default, and we must keep it on). Source inference is usually close but
  weaker (unannotated returns become partly unknown).
- A *project* edge depends on a third-party type only when the receiver's
  type flows through the library: a project object stored in and read back
  from a library container or callback, a library function returning a
  project type through a generic, a project class whose base comes from a
  stubbed library and whose method is inherited from a project mixin
  further up. A receiver typed by the project's own annotations is not
  affected.

What must be measured: the edge difference between the untrimmed control,
T0 (no third-party stubs) and T1 (stubs of installed packages kept) on
brushwork with its `.venv` (5 stubbed packages) and on one project that
leans on stubbed libraries (proposed: httpie, which uses `requests` and
`Pygments`, both stubbed in typeshed; see question 2).

Variants of the trim, in order of preference:

- **T1** (recommended): keep `stubs/<Dist>` when one of its top-level
  modules is a directory or `.py` file in the venv's site-packages that the
  plugin already finds (`site_packages`). No venv: same as T0. Cost grows
  with the number of kept distributions (5 on brushwork). Covers the case
  where the stub *replaces* real library code.
- **T0**: `stdlib/` only (what S1 measured). Simplest, fastest; loses
  stub types for every third-party library.
- **T2**: keep the stubs of every top-level module the project *imports*.
  Also covers imports of packages that are not installed, but needs the
  walk's import facts inside the semantic engine factory, which today gets
  only the root. Only if the measurement shows T1 losing edges on a
  project without a `.venv`.

## 3. Recommendation

T1, behind the measurement gate of section 5/S1; no option B, no patched
pyright, no pruning, no c2a settings. Reasons:

1. It reaches the target with half the time budget to spare (15.2 s) on
   unmodified pyright, and lowers peak memory from 2.6 to 0.6 GB.
2. It changes only settings the plugin already merges
   (`python.analysis.*`), so the managed install, its pin and a user's
   `PATH` pyright all stay untouched.
3. Its failure mode is visible and safe: if the bundled typeshed cannot be
   found or copied, the plugin logs it and runs untrimmed (slow, same edges).
4. It keeps the stub types exactly where they replace real library code
   (T1), which is where an edge could depend on them.

Decision rule for the measurement slice: ship T1 if its project edges equal
the control's on both projects and brushwork without a `.venv` stays at or
under 30 s; T0 if T1 and T0 have the same edges and T1 is not faster
(simpler code); stop and ask if T1 loses an edge, or if the with-`.venv`
pass is over 30 s (question 3).

## 4. Edit map (follow-up implementation)

All in `plugins/python/src/semantic.rs` unless named; line numbers are
1-based on `release-4.41.0`.

| where | change |
|---|---|
| `prepare` (275-289) | after `resolve`, pass `resolved.command` to `add_project_settings` (it is the only place that knows which pyright runs). |
| `add_project_settings` (294-315) | after the extra paths: locate the bundled typeshed, build or reuse the trimmed copy, set `python.analysis.typeshedPaths = [<copy>]`, log one line (kept distributions, or why it ran untrimmed). |
| new `bundled_typeshed(command: &Path) -> Option<PathBuf>` | canonicalize `command`; for `.../node_modules/pyright/langserver.index.js` take its parent; for a Windows `.cmd` shim take `<dir>/node_modules/pyright`; return `<pkg>/dist/typeshed-fallback` if it has `stdlib/VERSIONS` and `commit.txt`. |
| new `kept_stub_dists(typeshed, packages: &[PathBuf]) -> Vec<String>` | T1's rule: list `stubs/*/` entries (directories only), keep a distribution whose top-level module name (dir or `<name>.pyi`) exists in any site-packages from `site_packages` (382-401) as a dir or `<name>.py`. |
| new `trimmed_typeshed(typeshed, kept, cache) -> Result<PathBuf>` | copy (not link: pyright may resolve a link back into the bundled tree and treat it as third-party again; not measured) `stdlib/`, `commit.txt` and the kept `stubs/<Dist>/` into `<cache>/pyright-typeshed/<commit>-<hash of kept list>/`, write to a staging dir and rename, reuse when present. `<cache>`: next to `lsp::servers_dir()`; if that is `None`, the OS cache dir. |
| new `set_typeshed_path` beside `set_python_path` (421-425) / `set_scope` (446-464) | merge into `python.analysis`; a `typeshedPaths` the manifest already sets wins, like `set_scope`. |
| `plugins/python/plugin.toml` (185-205, the settings comment) | say that `typeshedPaths` is merged at factory time and why. |
| `plugins/python/README.md` | one line: third-party stub types come only for packages installed in the project's venv. |
| tests: `semantic.rs` `mod tests` (474-972) | unit tests for the three new functions over a fake typeshed tree; one real-pyright test (like `real_pyright_skips_a_pruned_tree_and_still_resolves_imports_into_one`, 681-713) that a receiver typed by a kept stub still resolves and a dropped one does not crash the pass. |

Not touched: `core/src/cli/servers/pins.rs` and `core/src/language_servers.rs`
(the managed install stays as pinned), the SDK's `LspBridge`.

Known limit, unchanged by this design: a project with its own
`pyrightconfig.json` or `[tool.pyright]` that sets `typeshedPath` overrides
the setting, as it already overrides `extraPaths`.

## 5. Follow-up task and its slices

One task, "Python pass: trimmed typeshed for the semantic tier", in the next
release.

| slice | model | exit criterion |
|---|---|---|
| S1 measure | sonnet | One table from S1's driver (`.data/g-mesh/GM-779/tools/run_779.sh`, load gate on): arms control (A), T0 *without* c2a, T1, each on brushwork without `.venv`, brushwork with its `.venv` (GM-767's `v7b` setup) and the stub-reliant project; wall, CPU, peak RSS, project-edge diff against the control. The section 3 decision rule names T1, T0, or "ask". |
| S2 implement | sonnet (edit map above) | `cargo nextest` of `g-mesh-plugin-python` lib tests pass; on brushwork the plugin log shows `typeshedPaths` and the kept list; no `.venv`: kept list empty. |
| S3 tests | sonnet | New tests named in the edit map; controls: revert `set_typeshed_path` (unit and real-pyright test fail), break `kept_stub_dists` (unit test fails). |
| S4 verify | opus | `scripts/test-local.sh --base release-<v>` green; controls fail in a throwaway worktree. |
| S5 measure end to end | sonnet | Cold `g-mesh` daemon on brushwork without `.venv`: Python semantic pass done in at most 30 s, 609 receiver edges equal to the 4.41.0 baseline, peak RSS of pyright at most 3 GB; the same run with the `.venv` reports time and 1,274 edges unchanged. |

## 6. Questions for the owner

1. **How much of pyright's third-party type library to keep.** pyright ships
   type descriptions for 201 popular libraries; searching through all of
   them is what makes the pass take 5 minutes instead of 15 seconds.
   - *Keep only the libraries installed in the project's `.venv`*
     (Recommended): fast (5 of 201 on brushwork) and keeps types where they
     replace real library code; risk: a project without a `.venv` loses
     those types (on brushwork: no lost link).
   - *Drop all of them*: simplest and fastest; risk: a project whose calls
     go through such a library (e.g. `requests`) may lose links.
   - *Keep the libraries the project imports*: safest; risk: more code (the
     type checker setup must read the project's imports), and slower if a
     project imports many.
2. **Which second project proves no link is lost.** brushwork's `.venv` has
   only 5 such libraries.
   - *httpie* (Recommended): an open-source tool built on `requests` and
     `Pygments`, both covered by those descriptions; risk: a new project to
     set up (~an hour).
   - *brushwork only*: no extra work; risk: proves little about projects
     that lean on such libraries.
   - *A project you name.*
3. **If the pass with a real `.venv` stays above 30 s** (today 47.5 s; the
   trim was measured only without one).
   - *Ship anyway and record the number* (Recommended): still faster than
     today with no new risk; risk: the 30 s goal holds only without a venv.
   - *Stop and ask*: no surprise; risk: the release waits.
   - *Reopen several servers (option B)*: may close the gap; risk: ~1 GB
     more memory and the biggest change of all options.
4. **Patching pyright itself** (12x faster alone, but changes pyright's
   code).
   - *Reject* (Recommended): the trim is faster without touching pyright;
     risk: none known.
   - *Keep as a fallback if the trim fails the measurement*: a second
     route; risk: breaks the checksum-verified install and every pyright
     upgrade.

## 7. g-mesh answers

Server indexes the main checkout on `release-4.41.0` (this branch changed
only `docs/`).

- `search_code("python plugin pyright workspace configuration analysis settings ...")`
  -> `plugins/python/src/semantic.rs` (`set_python_path`).
- `get_file_outline(plugins/python/src/semantic.rs)` -> `engine` 260-271,
  `prepare` 275-289, `add_project_settings` 294-315, `site_packages`
  382-401, `no_interpreter` 406-412, `set_python_path` 421-425,
  `add_extra_paths` 429-439, `set_scope` 446-464, `MANAGED_PYRIGHT`
  234-238, tests 475-973 (0-based +1).
- `find_callers(site_packages)` -> only `add_project_settings`.
- `search_code("g-mesh servers install managed ... version pin")` ->
  `core/src/language_servers.rs`, `core/src/cli/servers.rs`,
  `plugins/sdk-lsp/src/resolve.rs` (`ManagedNpm`).
- `get_file_outline(core/src/language_servers.rs)` -> `Pins` 295-299,
  `PYRIGHT_LAYOUT` 342-347.
- `find_references(Pins)` -> `presence`, `install_lines`
  (`language_servers.rs`), `cli::servers::PINS` (`core/src/cli/servers.rs:51`).
- grep (single known files, non-code): `core/src/cli/servers/pins.rs:8`
  `PYRIGHT_VERSION = "1.1.414"` with the tarball's sha512;
  `plugins/sdk-lsp/src/resolve.rs:76` `struct Resolved` (`command` is the
  resolved server path); `plugins/python/plugin.toml` settings block.
- `search_code("python project model list of external modules imported")`
  -> `extractor::model::Import::External`, `FileModel.imports`: the import
  facts T2 would need live in the extractor, not in the semantic factory.

## 8. Owner decisions (2026-12-22)

- Third-party stubs kept: "Те, что проект импортирует" - variant T2 (keep the
  `stubs/` distributions whose top-level module the project imports), not
  the recommended T1. The edit map in section 4 is written for T1; the
  follow-up task re-does it for T2 in its first slice.
- Second project: "httpie (Recommended)".
- If the pass with a `.venv` stays over 30 s: "Выпустить и записать цифру
  (Recommended)" - ship and record the number; the section 3 rule's "stop and
  ask" for that case is replaced. Losing an edge still stops and asks.
- Patched pyright: not chosen (rejected).
- The follow-up implementation task goes into release 4.41.0: "В этот батч 4.41.0".

## 9. T2 edit map (GM-787)

Owner's variant T2: pyright gets a copy of its bundled typeshed with
`stdlib/` and only the `stubs/<Dist>` distributions whose modules the project
imports. This section replaces section 4's T1 rows for `kept_stub_dists`;
the rest of section 4 (`bundled_typeshed`, `trimmed_typeshed`,
`set_typeshed_path`, the fallback) carries over with the changes below. Line
numbers are 1-based on `release-4.41.0`.

### 9.1 Where the project's imports come from

The factory does not know them. `engine(root)` (`semantic.rs` 260-271) gets
only the root; the SDK calls it from `LazyEngine::start`
(`plugins/sdk/src/semantic.rs` 313-336) on `prepareSemanticPass` or the
first `semanticPass`, and pyright's settings are fixed there
(`LspBridge::new` takes the finished `SemanticConfig`).

Candidates:

- **(b) the extractor's facts: no.** `Import::External` carries no module
  name on purpose (`extractor/model.rs` 100-108). The `IMPORTS` edges in
  each file's graph do carry the specifier (`import_edges`,
  `extractor/decls.rs` 671-718), but the SDK fills `SdkIndex` only inside
  the `semanticPass` handler (`run.rs` 485-497, `hydrate`), after
  `prepareSemanticPass` has already run the factory, so the facts are not
  there when the settings are built. Reordering that would change the SDK
  for every language.
- **(a) a scan at factory time: chosen.** Walk the project with the
  indexer's own rules (`walk_project(root, [py, pyi], EXCLUDE_DIRS)`, the
  call `ProjectContext::load` makes, `project/mod.rs` 440-453: `.gitignore`
  and the excluded names honoured, `.venv` never read), parse each file with
  the plugin's tree-sitter grammar, and collect the dotted name of every
  absolute `import a.b` / `from a.b import x` statement anywhere in the file
  (module level, functions, `try`, `if TYPE_CHECKING`). Relative imports
  are skipped (always the project's own). Tree-sitter, not a regex: it is
  error-tolerant, handles parenthesised and multi-line imports, and is
  already the crate's parser. Cost: one walk plus one parse per file, a few
  hundred ms on brushwork and around a second on a 1,000-file repository
  (estimate; S2 measures it on brushwork and httpie and S6 reports it).
  It runs once per plugin process, inside the pass it speeds up.
- No shadow check against the project's own modules. A project module
  named like a stub distribution (a vendored `six.py`) only makes the kept
  set one distribution larger: pyright resolves local code before typeshed's
  third-party stubs, so the extra stub is never used, and keeping it costs
  only time. Filtering with `has_container` could only ever drop a stub, so
  it buys nothing and adds a way to be wrong.

### 9.2 From an import name to `stubs/<Dist>`

An index built from the bundled typeshed once per factory call (201
directory listings plus 201 small `METADATA.toml` reads, milliseconds; no
need to persist it):

- **Keys of a distribution**: every entry of `stubs/<Dist>/` except
  `METADATA.toml` and `@`-prefixed ones: a directory `x` or a file
  `x.pyi` gives key `x`. A directory without `__init__.pyi` is a namespace
  package and gives one key per child instead (`stubs/protobuf/google/`
  gives `google.protobuf` and `google._upb`; `stubs/google-cloud-ndb/google/`
  gives `google.cloud`). On pyright 1.1.414, `google` is the only top-level
  name two distributions share; namespace keys keep `import google.protobuf`
  from pulling in `google-cloud-ndb`.
- **Match**: a distribution is kept when one of its keys equals the first
  `n` segments of an imported dotted name, `n` being the key's segment
  count. `import google` alone (no second segment) keeps every distribution
  with a `google.*` key.
- **Closure**: `METADATA.toml`'s `dependencies` list names other stub
  distributions as `types-<Dist>[version spec]` (34 of 201 have one, e.g.
  `Pygments` needs `types-docutils`, five need `types-protobuf`). Kept
  distributions pull those in, transitively; the name is matched to a
  `stubs/` directory after PEP 503 normalisation (lowercase, runs of `-_.`
  as `-`). Non-`types-` dependencies (`urllib3>=2`) are packages, not stubs,
  and are ignored. Without the closure a kept stub that imports another
  stub's module would see it as unresolved.
- Over-keeping is always safe (only slower); a key collision with a stdlib
  module (`setuptools` ships `distutils`) keeps that distribution, which is
  accepted.

### 9.3 A new import after the first pass

The kept set is decided once, when the engine is built, and pyright runs
with it for the plugin process's life (the factory is `FnOnce`;
`workspaceChanged` reaches the engine but never rebuilds it). A file that
later imports a stubbed library outside the set gets that library's types
from its installed source in the `.venv` (`useLibraryCodeForTypes`) or, if
it is not installed, none, until the daemon restarts.

What a loss looks like: a *project* edge is lost only when the receiver's
type flows through that library (section 2.4): e.g. a new
`import yaml` and `cfg = yaml.safe_load(f)` loses nothing project-side, but a
project object stored in and read back from a library container typed by
the stub, then `obj.method()`, would get no edge in that file until restart.
A receiver typed by the project's own annotations is unaffected.

Simplest safe rule (recommended, owner question 9.8): **fixed per process,
documented**; no detection, no restart. The alternative that grows the set
without a daemon restart is in 9.8.

### 9.4 Cache key, location, staging, cleanup

- **Location**: `<servers_dir parent>/cache/pyright-typeshed/`, i.e.
  `~/.g-mesh/cache/pyright-typeshed/` (from `lsp::servers_dir()`,
  `sdk-lsp/src/resolve.rs` 162-175). `servers_dir()` is `None` (no home):
  run untrimmed, logged. Never under the project root.
- **Key**: `<commit>-<fnv64 of the kept list>` with `<commit>` the first 12
  characters of `typeshed-fallback/commit.txt` and the kept list sorted and
  joined with `\n`. FNV-1a 64 written out (about 10 lines) rather than
  `DefaultHasher`, whose output Rust does not promise to keep across
  versions; no new crate. The copy holds a `KEPT` file with the list; reuse
  requires `KEPT` to match exactly (a hash collision then rebuilds instead
  of serving the wrong set).
- **Contents**: `stdlib/` (whole), `commit.txt`, `KEPT`, and each kept
  `stubs/<Dist>/` copied whole (files, not links; section 4's reason).
- **Staging**: copy into `pyright-typeshed/.staging-<pid>-<nanos>/`, then
  `rename` onto the key. If the rename fails because the key now exists
  (another daemon won the race), delete the staging dir and use the existing
  copy after the `KEPT` check.
- **Cleanup**, after the copy is ready: touch `<copy>/KEPT` on every reuse;
  delete sibling copies whose `KEPT` mtime is older than 30 days and
  `.staging-*` dirs older than 1 hour. Never delete by "different commit":
  another daemon may run a different pyright against its own copy right now.
  A copy is about 5 MB; a cleanup failure is logged and ignored.

### 9.5 Fallback

Untrimmed (no `typeshedPaths` set, pyright uses its bundled tree; slow,
same edges as today), with one log line naming the reason, when: the
bundled typeshed is not found next to the resolved command
(`bundled_typeshed` returns `None`), `commit.txt` or `stdlib/VERSIONS` is
missing, the cache dir cannot be created, or any copy/rename fails. The
manifest setting `typeshedPaths` itself wins (like `set_scope`): nothing
is computed or copied. A walk or parse problem on one project file skips
that file; it never falls back.

An empty import list is not a failure: the copy holds `stdlib/` only (T0).

### 9.6 Edit map

| where | change |
|---|---|
| `semantic.rs` `prepare` (275-289) | pass `&resolved.command` to `add_project_settings`. |
| `semantic.rs` `add_project_settings` (294-315) | new param `command: &Path`; after `set_scope`, call `crate::typeshed::trim(command, root, cache)` and, on `Some(path)`, `set_typeshed_path(config, &path)`; log one line: kept distributions (or `none`) and the import scan's file count and time, or the fallback reason. Skip all of it if the manifest already sets `typeshedPaths`. |
| new `semantic.rs` `fn set_typeshed_path(config: &mut SemanticConfig, path: &Path)` next to `set_scope` (446-464) | merge `python.analysis.typeshedPaths = [path]`; leave a manifest value alone. |
| new file `plugins/python/src/typeshed.rs` (`pub(crate) mod typeshed;` in `lib.rs`) | the functions below; module doc links section 9 of this design doc. |
| `typeshed.rs` `pub(crate) fn trim(command: &Path, root: &Path, cache: Option<&Path>) -> Result<PathBuf, String>` | orchestration: `bundled_typeshed` -> `project_imports` -> `StubIndex::read` -> `kept` -> `trimmed_copy` -> `sweep`; `Err` is the log reason for the untrimmed fallback. |
| `typeshed.rs` `fn bundled_typeshed(command: &Path) -> Option<PathBuf>` | as section 4. |
| `typeshed.rs` `pub(crate) fn project_imports(root: &Path) -> BTreeSet<String>` | `walk_project(root, &["py","pyi"], &EXCLUDE_DIRS)`, read each file (skip unreadable), `imports_in(source)`. |
| `typeshed.rs` `fn imports_in(source: &str) -> Vec<String>` | parse with the thread-local tree-sitter parser (`extractor/mod.rs` 173-179, make it reachable as `pub(crate)` or add a `pub(crate) fn parse(source) -> Option<Tree>` there); walk all `import_statement` / `import_from_statement` nodes; `dotted_name` / `aliased_import`'s `name` for the first, `module_name` unless it is `relative_import` for the second; dotted text via `syntax::dotted_segments` (`syntax.rs` 61). `future_import_statement` ignored. |
| `typeshed.rs` `struct StubIndex { keys: Vec<(Vec<String>, String)>, deps: BTreeMap<String, Vec<String>> }`, `fn read(typeshed: &Path) -> io::Result<StubIndex>` | 9.2's keys (namespace dirs expanded) and normalised `types-*` dependencies from each `METADATA.toml` (read with the crate's `toml`). |
| `typeshed.rs` `fn kept(index: &StubIndex, imports: &BTreeSet<String>) -> BTreeSet<String>` | segment-prefix match, then dependency closure. |
| `typeshed.rs` `fn trimmed_copy(typeshed: &Path, kept: &BTreeSet<String>, cache: &Path) -> io::Result<PathBuf>` | 9.4: key, reuse with `KEPT` check, staging + rename, race handling. |
| `typeshed.rs` `fn sweep(cache: &Path, keep: &Path, now: SystemTime)` | 9.4 cleanup; errors logged. |
| `plugins/python/plugin.toml` (185-205, the settings comment) | `typeshedPaths` is merged at factory time: a copy of pyright's typeshed with the stdlib and the stubs of what the project imports; a manifest value wins. |
| `plugins/python/README.md` | third-party stub types come only for libraries the project imports when the semantic engine starts; a library first imported later gets them after a daemon restart (or per 9.8's answer). |
| `scripts/test-select.sh` rules | check that `plugins/python/src/typeshed.rs` already maps to the Python sections (a path with no rule selects `full`). |

Not touched: core, `plugins/sdk*`, the managed install and its pin.

### 9.7 S2 (measure gate) emulation, before code exists

S2 computes the kept list by script with the same rules, so the gate
measures T2 and not an approximation:

1. Walk: `git ls-files -co --exclude-standard '*.py' '*.pyi'` in the project
   copy, minus any path with a component in `EXCLUDE_DIRS` (`.venv venv
   __pycache__ .tox .mypy_cache site-packages node_modules`). Report the file
   count.
2. Imports: `ast.parse` each file (on `SyntaxError`, fall back to a regex
   for `^\s*(from|import)\s` lines and say how many files needed it); every
   `ast.Import` name and every `ast.ImportFrom` with `level == 0` and a
   `module`, anywhere in the tree.
3. Index and match per 9.2 against
   `/opt/local/lib/node_modules/pyright/dist/typeshed-fallback` (commit
   `289e5d35...`, the same pyright 1.1.414 as the managed pin), including
   namespace expansion and the `types-*` closure.
4. Build the copy (stdlib, `commit.txt`, kept dists) under
   `.data/g-mesh/GM-787/typeshed-<project>/` and run S1's driver
   (`.data/g-mesh/GM-779/tools/run_779.sh`, load gate on) with
   `--analysis-json '{"typeshedPaths": ["<copy>"]}'` next to the untrimmed
   control, on: brushwork without `.venv`, brushwork with its `.venv`,
   httpie with its `.venv` and without.
5. Output: the kept list per project (expected on httpie to include at least
   `requests` and `Pygments`, and `docutils` through the closure; if not, the
   emulation is wrong, stop), the scan's wall time, pass wall/CPU/peak RSS,
   and the project-edge diff against the control. Gate (section 8): any
   lost project edge stops and asks; over 30 s with a `.venv` is recorded,
   not a stop.

### 9.8 Owner question

**When a project starts using a new library after g-mesh has started.**
g-mesh hands pyright the type descriptions only for the libraries the
project imports at the moment the Python type checker starts (once per
daemon run). If someone then adds `import yaml` to a file, pyright keeps
working but reads `yaml`'s own source code instead of its description
(or nothing, if the library is not installed), until the daemon restarts.
In practice this can lose a link only in the rare case from 9.3: a project
object that passes through the library and comes back out before a method
is called on it. Links typed by the project's own code are never affected.

- *Fixed until the daemon restarts* (Recommended): the simplest code; the
  README says it. Risk: in the rare case above, a missing link in the
  edited files until the next restart.
- *Re-check when the project's config changes*: when g-mesh already
  re-reads the project (a `pyproject.toml` save, where a new dependency
  usually appears), re-scan the imports and, if the list grew, restart
  pyright with a bigger copy; the full re-check g-mesh does then anyway
  absorbs the restart (about 15 s on brushwork). Risk: more code (a wrapper
  around the type checker), and an import added without touching
  `pyproject.toml` is still missed.
- *Also keep descriptions of every library installed in `.venv`* (T1 and
  T2 together): a later import of an installed library is covered from the
  start. Risk: slower start on projects with large `.venv`s (on brushwork:
  5 libraries more at most, already measured as cheap).

### 9.9 Behaviours the tests slice pins

Unit tests over a fake typeshed tree (`tempfile`):

1. `imports_in`: `import a.b as c`, `from a.b import x`, parenthesised
   multi-line `from`, imports inside a function / `try` / `if
   TYPE_CHECKING`, a file with a syntax error elsewhere still yields its
   imports; `from . import x` and `from .m import y` yield nothing.
2. `project_imports` skips `.venv/` and a `.gitignore`d directory (a
   `.venv/lib/.../site-packages/foo.py` importing `requests` adds nothing).
3. `StubIndex` + `kept`: a dir key, a `.pyi` key, a namespace package
   (`import google.protobuf` keeps `protobuf`, not `google-cloud-ndb`); a
   bare `import google` keeps both; a `types-X` dependency is kept
   transitively; a non-`types-` dependency is ignored; nothing imported
   keeps nothing.
4. `trimmed_copy`: holds `stdlib/`, `commit.txt`, exactly the kept
   `stubs/` dirs; a second call reuses (no rewrite, `KEPT` mtime touched);
   a different kept list makes a different dir; a pre-existing dir with a
   mismatched `KEPT` is rebuilt; an existing target at rename time is
   reused and the staging dir removed.
5. `sweep`: removes a copy with an old `KEPT` and an old `.staging-*`,
   keeps the current one and a fresh one.
6. `set_typeshed_path` merges into `python.analysis` with other keys kept;
   a manifest `typeshedPaths` wins.
7. Fallback: a command with no bundled typeshed next to it, and an
   unwritable cache dir, give `Err` and no `typeshedPaths` in the config.

One real-pyright test (pattern of `real_pyright_skips_a_pruned_tree_and_still_resolves_imports_into_one`,
682-714): a project importing a stubbed library whose stub types a
receiver resolves it through the trimmed copy, and the same project with
that import's stub dropped still completes the pass.

Controls (pick 6-8): disable `set_typeshed_path` (6 and the real test
fail); drop namespace expansion (3); drop the closure (3); skip
`relative_import` check (1); stop excluding `EXCLUDE_DIRS` in the walk (2);
skip the `KEPT` comparison (4).

### 9.10 g-mesh answers (this section)

Server indexes the main checkout on `release-4.41.0` (same code as this
branch).

- `get_file_outline(plugins/python/src/semantic.rs)` -> `engine` 260-271,
  `prepare` 275-289, `add_project_settings` 294-315, `set_scope` 446-464,
  tests 475-973 (0-based +1).
- `find_callers(semantic::factory, python)` -> only `main`
  (`plugins/python/src/main.rs`): the factory gets the root and nothing else.
- `find_references(extractor::model::Import::External, python)` ->
  `Declarer::import_statement`, `Declarer::imported_name`,
  `Bodies::binding_is_importlib`: produced and read inside the extractor
  only; it carries no module name.
- `find_definition(import_edges)` -> `extractor/decls.rs` 671-718: the
  `IMPORTS` edges keep the specifier, but they reach the engine only via
  `SdkIndex` at pass time.
- `find_definition(walk_scope)` + `get_file_outline(plugins/sdk/src/walk.rs)`
  -> `walk_project` 56-58 and `walk_scope` share one walker and its
  `.gitignore` rules.
- `find_definition(ProjectContext::load)` (python) ->
  `project/mod.rs` 440-453: the walk call the scan repeats.
- grep (single known files): `plugins/sdk/src/run.rs` 485-531 (hydration
  in the `semanticPass` handler, `PrepareSemanticPass` starts the engine
  first), `plugins/sdk/src/semantic.rs` 152-375 (`LazyEngine`),
  `plugins/sdk-lsp/src/resolve.rs` 162-175 (`servers_dir`); typeshed layout
  read from `/opt/local/lib/node_modules/pyright/dist/typeshed-fallback`.

Owner decision on 9.8 (2026-12-22): "До перезапуска демона (Recommended)" - the kept set is fixed until the daemon restarts; the README says so.
