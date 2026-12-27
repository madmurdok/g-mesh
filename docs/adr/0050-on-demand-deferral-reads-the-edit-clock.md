# 0050. An on-demand server's empty answer is deferred by the edit clock, not by its progress

## Status
Accepted (GM-789). Measurement:
[`GM-789-python-pass-gap.md`](../results/GM-789-python-pass-gap.md).
Extends `readiness = "on-demand"` (GM-310), which until now skipped only the
start-up quiet period; keeps the per-answer deferral (GM-309) for every
answer that arrives right after an edit.

## Context
The bridge does not record an empty `definition`/`references` answer as "no
target" while the answer may be stale: it re-asks the question once, later.
Until now "may be stale" meant "the server has not been quiet (no
`$/progress` token open) for a whole 2 s settle", for every server. That is
right for an indexed server (rust-analyzer, gopls), whose progress gates its
answers.

pyright (Python) and the TypeScript servers are declared on-demand: they
resolve each question when it is asked, and their `$/progress` is background
work. On a cold whole-project pass pyright keeps a diagnostics token open for
~22 s while it answers at full speed, so every empty answer in that window
was deferred until the token closed plus a settle. On brushwork (184 files,
no `.venv`): 1,514 deferred questions, nothing sent for 12.5 s, and all 1,514
second answers byte-identical to the first. A prototype that believed the
first empty answer cut the Python pass from 25.4 s to 12.7 s (two runs,
alternated with the shipped rule), with the same 500 edges.

## Decision
For a server whose manifest says `readiness = "on-demand"`, an empty answer
is deferred only if it arrives within one settle (`Budgets::settle`, 2 s) of
the last edit (`didOpen`/`didChange`, or a `workspace/didChangeWatchedFiles`,
after which the server reanalyses the changed files just the same), and a
deferred question is re-asked once a
settle has passed since that edit, whether or not a progress token is open.
`LspClient::mark_edited` stamps the edit time unconditionally;
`LspClient::may_be_stale` is the one test `run_pass` uses at both the defer
and the re-queue site.

Indexed servers keep the quiet-period rule. The start-up wait and a pass's
wait for in-flight work before its first question (`wait_ready`,
`LspClient::settle`) are unchanged for both kinds: a pass that starts while an
on-demand server still has a token open (pyright's diagnostics token from a
previous pass) waits for it before asking anything. The edit clock replaces
only the per-answer deferral inside a pass.

A `ContentModified` error is not an empty answer and keeps its own rule on
every server: the question is re-asked once the server has been quiet for a
whole settle. The error says the server's state is moving, possibly by a move
the server started itself (a project reload) that the edit clock does not
see; re-asked at once, it would likely get `ContentModified` again, which the
bridge counts as a refusal.

One rule covers both on-demand servers (pyright and TypeScript's) rather than
a pyright-only switch, so the manifest key keeps a single meaning.

## Consequences
- The cold Python pass on brushwork halves (25.4 s to ~12.7 s; ~33 s to
  ~17 s under GM-787's load), under the 30 s target.
- The window right after an edit is still covered, as long as the settle
  stays above the server's didOpen-to-progress gap (pyright: 1.26-1.33 s).
- Risk: an empty answer an on-demand server gives during its background work
  and would correct when it ends is now recorded as "no target". It never
  happened on brushwork (1,514 of 1,514 identical); it is to be checked on
  httpie (with and without `.venv`) and brushwork with `.venv`.
- TypeScript, whose pass changes by the same rule, lost no edge: on three
  projects, with both the native server and vtsls, every semantic edge is
  identical under the old and the new rule
  ([`GM-789-ts-check.md`](../results/GM-789-ts-check.md)), so the rule has no
  TypeScript exception.
- A manifest that declares `on-demand` for a server whose progress does gate
  its answers would now lose edges, not only latency; the key is a claim a
  plugin makes deliberately.
