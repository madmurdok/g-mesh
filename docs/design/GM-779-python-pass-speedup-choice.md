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
