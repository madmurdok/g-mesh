# GM-789/S7: does the on-demand deferral rule lose TypeScript edges?

Verdict: **no**. On three projects, with both TypeScript servers, every
semantic edge is identical between the old rule (`35f580b6`) and the new rule
(`ac908f3b`, ADR 0050). No edge is flaky in either arm.

## Servers

`plugins/typescript` resolves the server in this order: managed native, `tsc`
on `PATH`, `tsgo` on `PATH`, managed vtsls, `vtsls` on `PATH`
(`plugins/typescript/src/semantic.rs`, ADR 0049). This machine has no managed
servers (`~/.g-mesh/servers` empty), no `tsc`/`tsgo` on `PATH`, and
`/opt/local/bin/vtsls` 0.3.0. Left alone, the plugin therefore runs **vtsls**.
So both were measured:

| server arm | how | daemon log line |
|---|---|---|
| native | `tsc` symlink to `plugins/typescript/node_modules/.bin/tsc` first on `PATH` | `tsc (Version 7.1.2, found on PATH)`, i.e. TypeScript 7 / tsgo |
| vtsls | plain `PATH` | `/opt/local/bin/vtsls (0.3.0, found on PATH)` |

## Method

- Binaries: `old` = `35f580b6`, `new` = `ac908f3b` (release builds, separate
  throwaway worktrees). `instr` = `ac908f3b` plus a log line in `run_pass`
  for every first empty answer, recording `old_defer` (`!quiet_for(settle)`)
  and `new_defer` (`may_be_stale(settle)`). Its behaviour is the new rule's.
- Cold index per run: APFS clone of the project, isolated `G_MESH_HOME`
  (short path under the scratchpad: the daemon socket path limit is 103
  bytes), `g-mesh deps`, wait for `semanticPass.completed`, read the
  `semantic` edges of the index with sqlite. The user's daemon was not
  touched.
- Per project and server: old x2, new x2, instr x1. Edges are compared as
  `kind|engine|from|file|to|file|line` rows.
- Projects: the plugin fixture `plugins/typescript/conformance/project` (36
  files, the small fixture of the GM-325 note), brushwork (43 `.ts` files,
  `.venv` removed), excalidraw (`.data/g-mesh/gm518/excalidraw`, `1acf66eda`,
  existing checkout, nothing cloned).
- Machine: macOS, load averages 5-10 during the runs (other agents working;
  the script waits while the 1-minute load is 10 or more). Per-run `uptime`
  and `time -p` are in `.data/g-mesh/GM-789/ts-check/summary.txt`; `time -p`
  covers only the `g-mesh deps` shim (user 0.07-0.4 s, real 0.3-12 s of
  waiting for the daemon to start), not the daemon.

## Results

TS pass = `[typescript] semantic pass ... in` from the daemon log. Edges =
TypeScript semantic edge rows. "only" = edges absent from the other arm's run
of the same repeat; it is 0 in every run.

| project | server | arm | TS pass s (r1 / r2) | edges | only |
|---|---|---|---|---|---|
| fixture | native | old | 2.20 / 2.18 | 9 | 0 |
| fixture | native | new | 2.24 / 2.13 | 9 | 0 |
| fixture | vtsls | old | 3.36 / 3.93 | 9 | 0 |
| fixture | vtsls | new | 3.57 / 3.81 | 9 | 0 |
| brushwork | native | old | 2.28 / 2.27 | 15 | 0 |
| brushwork | native | new | 2.37 / 2.30 | 15 | 0 |
| brushwork | vtsls | old | 7.08 / 8.21 | 15 | 0 |
| brushwork | vtsls | new | 15.4 / 10.5 | 15 | 0 |
| excalidraw | native | old | 15.6 / 9.9 | 2165 | 0 |
| excalidraw | native | new | 18.3 / 11.3 | 2165 | 0 |
| excalidraw | vtsls | old | 63.8 / 54.0 | 2165 | 0 |
| excalidraw | vtsls | new | 54.1 / 54.5 | 2165 | 0 |

(2160 distinct rows on excalidraw, 8 on the fixture: duplicates in the dump.)
Pass times are noise-level under load 5-10; brushwork vtsls new r1 at 15.4 s
is the largest swing and its edges equal the old arm's. The new rule is not
slower in any measurable way on TypeScript, and not faster either.

## Empty answers the new rule believed that the old rule re-asked

From the `instr` run (`old_defer=true new_defer=false`; filtered to
TypeScript/JavaScript files, since brushwork's Python pass writes the same
lines):

| project | server | first empty answers | diverging |
|---|---|---|---|
| fixture | native / vtsls | 1 / 1 | 0 / 0 |
| brushwork | native | 3128 | 0 |
| brushwork | vtsls | 3140 | 7 |
| excalidraw | native | 673 | 0 |
| excalidraw | vtsls | 662 | 18 |

The old rule's extra re-asks fall only on vtsls (tsserver goes quiet but keeps
a progress token open) and number 7 and 18. Under tsgo there are none:
its empty answers arrive either inside the 2 s edit window (both rules defer)
or after it with no progress open (neither defers). The 25 diverging vtsls
questions were all empty or equally empty on the re-ask: the edge sets
are identical, so none of them was a lost edge.

## Differing edges

None. Stable-old-only 0, stable-new-only 0, flaky-in-one-arm 0, for every
project and server. No judgement is needed per edge.

## Limits

- Edge sets match, but the old rule would have re-asked 25 empty answers on
  vtsls; none of them turned out non-empty on this data. The GM-325 trace
  (an empty answer 0.9-2.1 s after `didOpen` during project load) is inside
  the 2 s edit window, which the new rule still defers; the corpus here did
  not hit an empty answer past the window on a project still loading.
- vtsls is what this machine's `PATH` gives; the shipped default is the
  managed native server, which was measured through `PATH`, not through
  `g-mesh servers install`.
- Raw runs, daemon logs, edge dumps: `.data/g-mesh/GM-789/ts-check/runs/`.
