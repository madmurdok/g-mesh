# GM-785/S1: how many Python calls address a scope that does not exist

Question: does Python need the `scopePath` that the Rust plugin sends for
GM-774 B2 (a call whose container scope has no node, resolved through an
ancestor's re-export)? Measured on two real Python projects.

**Verdict: close as not needed.** The re-export-module shape is 0 of 10,391
calls in brushwork and 6 to 18 of 10,800 calls (0.06 to 0.17 %) in SQLAlchemy.
The 6 are not reachable by core today either, because the Python plugin emits
no re-export row for them (see "Why 0 resolved" below).

## Method

- Build: `cargo build --release -p g-mesh -p g-mesh-plugin-python` of this
  worktree (branch off release-4.41.0, 4.41.0), `real 565.53 user 79.51 sys
  28.12`, start load average 5.4 (`uptime` 14:42, up 4 d 14:25).
- Index: `g-mesh deps --json` in each project (the index builds through the
  daemon). brushwork `real 25.10 user 0.68`, SQLAlchemy `real 95.71 user
  4.56` (the daemon does the work, so the client `user` is small); load
  average at start 175 and 123 (the machine was busy with other slices).
  Rust and TypeScript plugins were not built, so those languages failed to
  index; irrelevant here. Counts are from the **structural** index
  (`phase: structural`): the Python semantic pass had not finished, so
  "unresolved" is an upper bound, and so is every count below.
- Projects: (a) `brushwork` at 72f8f96 (read-only; `git status` unchanged);
  (b) SQLAlchemy tag `rel_2_0_36`, commit
  `66e31814644bad95c8cda853f03088f59be0053d`, cloned to
  `~/Projects/ClaudeProjects/.data/g-mesh/gm-785/sqlalchemy`.
- Counting script: `.data/g-mesh/gm-785/pysim.py` (copy of GM-774's
  `b2sim.py` adapted to `.` separators; run on a `.backup` copy of each
  `index.db`). It reads `edges`, `nodes`, `containers`, `placeholder_targets`.
  - call site = a `CALLS` edge from a python node;
  - unresolved = such an edge whose target is a `pending_symbol` placeholder
    with a `container` scope;
  - scope missing = no `containers.key` and no `nodes.container` equals it;
  - re-export resolvable = the `rebase` rule of
    `docs/design/GM-774-B2-scope-through-reexport.md` section 3 (deepest
    existing prefix, then each segment a child module or a hop through a
    `reexport` node row, exactly one module out, depth 8).
- Where the rule lives: `find_definition(container_target)` listed the three
  builders; `plugins/rust/src/extractor/emit.rs:246` sets
  `scope_path: scope_path(container)`, `plugins/python/src/extractor/emit.rs:328`
  sets `scope_path: None`. `find_callers` on the Python builder: 6 callers in
  `decls.rs` (4) and `bodies.rs` (2). Core's consumption is the design note's
  `Resolver::rebase`, which the script mirrors.

## Counts

| | brushwork | SQLAlchemy 2.0.36 |
|---|---|---|
| Python call sites (`CALLS` edges) | 10,391 | 10,800 |
| unresolved (edge to a placeholder) | 138 | 2,177 |
| of those, scope exists (name or member not found) | 129 | 1,840 |
| of those, scope has no node | **9** | **337** |
| of the 337: first missing segment is a declared member (class, variable, function) of a module | 8 | 260 |
| of the 337: first missing segment unknown | 1 | 77 |
| resolved by the B2 `rebase` rule on today's rows | **0** | **0** |
| module alias through a package `__init__` (the B2 shape), by reading the source | 0 | 6 (up to 18) |

The missing scopes are not modules. The Python plugin addresses `obj.method()`
as container `module.obj` when `obj` is a module-level name, so the scope is a
variable, a class or an imported stdlib name: `brushwork.loop.CALL_FINISH_OR_CONTINUE`
(`.format`), `brushwork.standalone.datetime` (`.now`), SQLAlchemy
`testing.config.db` (32 calls), `sql.func` (21, an object re-exported by
`from .expression import func as func`). No ancestor re-export of a module
can answer those: the target is an instance or a class, not a module.

## Examples (file:line is the call site)

Missing scope that is not a module (not B2):

1. `src/brushwork/modes/logo/composite.py:314`: `BOARD_NAME.format`, scope `brushwork.boards.BOARD_NAME` (a string).
2. `tests/test_loop.py:240`: `CALL_FINISH_OR_CONTINUE.format`.
3. `tests/test_regions_paint.py:601`: `standalone.datetime.now()`, scope `brushwork.standalone.datetime`.
4. `lib/sqlalchemy/dialects/postgresql/base.py:3970`: `func.array_agg`, scope `lib.sqlalchemy.sql.func` (re-exported object).
5. `lib/sqlalchemy/dialects/mssql/base.py:3583`: `information_schema.extended_properties.c.value.label`, a SQL column chain.
6. `lib/sqlalchemy/orm/loading.py:1596`: `_none_set.issubset`, scope `orm.util._none_set` (a frozenset).

The B2 shape (module alias bound in a package `__init__`):

7. `lib/sqlalchemy/orm/_orm_constructors.py:2221` and `:2247`: `mapperlib._all_registries()`, scope `lib.sqlalchemy.orm.mapperlib`; `orm/__init__.py:21` is `from . import mapper as mapperlib`, the real module is `orm.mapper` (4 calls).
8. `lib/sqlalchemy/dialects/postgresql/base.py:3322`: `arraylib.array`, scope `lib.sqlalchemy.dialects.postgresql.arraylib`; `postgresql/__init__.py:11` is `from . import array as arraylib` (2 calls).
9. `lib/sqlalchemy/testing/suite/test_ddl.py:365`: `testing.combinations`, scope `testing.suite.testing`, bound by `from . import testing` (line 11); 12 calls share this and similar scopes, possibly through a glob re-export, unverified.

## Why 0 resolved

Core's `rebase` hops through `reexport` node rows. The Python plugin emits
such a row only for `from x import *` (`decls.rs:508`) and a few `__all__`
cases; SQLAlchemy has 204 rows, none in `lib.sqlalchemy.orm`, and none for
`mapperlib` or `arraylib`. Sending `scopePath` alone would therefore change
nothing: Python would first need `from . import mod as alias` to emit a
re-export row, a larger plugin change for 6 calls in a 10,800-call project.

## Recommendation

Close GM-785 as not needed. The number: 6 of 10,800 calls (0.06 %; 18 at most,
0.17 %) in the heaviest-`__init__` project tried, 0 of 10,391 in brushwork;
the other 330 or so missing-scope calls are variables, classes and stdlib
names that B2 cannot resolve. Reopen if a Python project is found where
`import a.b as c; c.f()` is common; the per-project counting script is
`.data/g-mesh/gm-785/pysim.py`.
