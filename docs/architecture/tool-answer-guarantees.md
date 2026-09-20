# What a tool answer guarantees

**Last measured:** 2026-09-20, g-mesh 3.7.0.

Every tool in this server returns markers that read as assertions about
completeness — `resolved: true`, `hasMore: false`, `truncated: false`,
`resolvedBy: "qualifiedName"`. Most of the time they are true. This document
exists because when one of them is false, nothing in the response says so, and
the caller has been told not to check.

That combination has now produced enough defects to be worth writing down as a
class rather than rediscovering. Four instances were found on a single day
(2026-09-20): GM-356, GM-357, GM-358 and GM-362. Two were found inside tools
built to end the confusion. Earlier ones — GM-256, GM-258, GM-259 — are
closed, and are useful here as the shape a fix takes.

Three sections, kept apart on purpose. Conflating them is how a deliberate
boundary gets filed as a bug, and how a bug gets excused as a boundary.

1. **[Guarantees that hold](#1-guarantees-that-hold)** — what a marker asserts,
   and what it is scoped to.
2. **[Boundaries narrower than they read](#2-boundaries-narrower-than-they-read)**
   — correct behaviour that answers a narrower question than the prompt implies.
3. **[Known-wrong answers](#3-known-wrong-answers)** — measured, with the query
   that produces each and its open task.

A through-line worth stating once: **several guarantees are
language-dependent, and none of them says which language it was measured on.**
Every instance in section 3 holds for TypeScript and fails somewhere else. Both
corpora this project benchmarks against were TypeScript until this week, which
is why the class went unnoticed for as long as it did.

---

## 1. Guarantees that hold

### `resolved: true` on a row

The edge's target was confirmed. As of 0.8.x this is narrow and accurate
rather than decorative: same-file edges are always `resolved: true`, matched
against declarations actually in scope, and `resolved: false` means only that
the target lives in another file the indexer could not confirm. Check the row,
not the page.

### An absent `allUnresolved`

The page as a whole is confirmed. `allUnresolved: true` says the opposite and
is a page-level flag, not a row-level one.

### `hasMore: false` on `find_references` / `find_callers` / `find_callees` / `find_implementations`

The page is complete **for the edge kind that tool walks**, when anchored by
`symbol_id` or by an unambiguous `symbol_name` — the guarantee is identical
either way, including after disambiguating a candidate list down to one `id`.
The edge-kind scoping is not a footnote; see §2.

### `truncated: false` on `get_dependencies`

The walk reached everything **within the depth and fanout bounds it was
given**. It is not a claim about the whole transitive tree: the default
`max_depth` is 2. `truncated: true` is actionable rather than fatal, and
`truncatedBy` says how — `maxDepth` re-anchors on `frontierNodes`, `maxFanout`
re-queries that one node, `explorationBudget`/`responseSize` resume from
`resumeToken`.

At `max_depth: 1` with `truncated: false` and an empty `frontierNodes`, the
result is exactly the complete set of direct importers or imports. A depth
bound limits how far the walk goes, never how completely it walked the levels
it did reach.

### The `files` array

Computed over the **whole** edge set, not the returned page. It is attached
exactly when the rows do not already answer at file granularity. Measured on
excalidraw's `pointFrom`: a `limit: 200` call returns 51 rows across 46 files
and still says `hasMore: true`, while the same response's `files` lists all 81
referencing files with per-file counts, in a quarter of the bytes. So for "what
do I have to touch", `files` is both cheaper and *more* complete than the rows.

### `excludedReferences`

Present on `find_callers` when the CALLS walk skipped REFERENCES-kind edges.
`count` is uncapped — understating the gap is the one thing this field must
never do — and `files` names every file holding one, capped, with
`filesTruncated: true` when the cap bites. This field is what a fix in this
class looks like: the answer stayed narrow, and the response started saying so
(GM-256, GM-258).

---

## 2. Boundaries narrower than they read

These are correct. They are listed because each answers a narrower question
than a natural-language prompt implies, and the response does not restate the
narrowing.

### `find_callers` walks only CALLS edges

A CALLS edge exists only when the call site sits lexically inside a named,
tracked function or method. A call at a file's top level, or inside an
anonymous callback that is not itself an extracted symbol — exactly the shape
of `it("...", () => { requireTask(...) })` — produces a REFERENCES edge, which
`find_callers` never returns, on an otherwise complete page.

For an exhaustive caller list — before a rename or a removal, or anything that
must include tests — use `find_references` **instead of**, not as well as:
for the same anchor it returns a strict superset, and each row's
`referenceKind` separates the kinds inside one page.

### A usage outside any tracked symbol comes back as a whole-file row

`kind: File`, no `qualifiedName`, no `startLine`. The graph has no smaller unit
to point at there. That is the answer at the granularity it claims, not a row
with fields missing.

### `find_implementations` is direct-only by default

A class extending a class that implements the anchor does not appear on a
`hasMore: false` page. `transitive: true` walks the same edges transitively.
Measured working on Python: `AuthBase` returns `HTTPBasicAuth` and
`HTTPDigestAuth` and correctly omits `HTTPProxyAuth`, which extends
`HTTPBasicAuth`; `transitive: true` adds exactly it.

### `IMPORTS` edges carry no position

A `get_dependencies` row is a file, not an import statement. Which names the
importing file binds, whether that import was type-only, and on what line are
not in the schema. Read that one file when you need them.

### A receiver call's resolution is a fact about the annotation, not the runtime

Measured on `psf/requests`: `find_callers("HTTPAdapter.send")` returns one
caller and does not include `sessions.py:784`'s `adapter.send(...)`. That call
*is* resolved — to `BaseAdapter.send`, because `get_adapter` is annotated
`-> BaseAdapter`, even though `Session.__init__` only ever mounts concrete
`HTTPAdapter` instances. Asking for callers of a concrete override returns
callers written against the concrete type. Defensible, arguably correct, and
not what "who calls this" sounds like.

Note also that the structural tier resolves no receiver calls in any language;
`plugins list` reports `receiver_calls` per plugin, and **TypeScript is the
only one that declares `unresolved`** — go, rust and python resolve them
through the semantic tier.

### `get_file_outline` is paginated, so an outline can be a page

Measured on ripgrep: `get_file_outline("crates/searcher/src/sink.rs")` returns
`hasMore: true` with 20 rows. "The file's symbols" is what fits, not what is
there, and a caller reading the outline to pick the next symbol to query can
be choosing from a prefix. Outline rows also carry no `filePath` — the file
was the argument — so they are not interchangeable with rows from the other
tools.

### `search_code` always returns rows

It is similarity-ranked, not a resolved query, and it has no empty answer:
"nothing in this index matches" and "here are twenty ranked guesses" are the
same response. Calibrated against both TypeScript corpora
(`g-mesh-bench/docs/results/v0.21.0-semantic-threshold-calibration.md`):

- **5 of 26 right answers are not findable at any threshold.** The achievable
  recall ceiling is 81%; the 0.60 cutoff keeps 20 of those 21.
- A package specifier scored **0.699** on a name it has no business matching,
  and the same string scored **0.566 against an index where that package does
  not exist at all**. Only declarations' doc comments and signatures are
  embedded, so a specifier has nothing to match and similarity is computed
  against unrelated text.
- `resolvedBy: "semanticNeighbours"` is the weakest result the ladder
  produces — nothing structural matched. A closely-related-but-wrong
  declaration can score as high as the right one (`AppState` returns
  `createAppState` at 0.845).

Once a hit's `qualifiedName`/`kind`/`filePath` plausibly match, one confirming
read settles it. Re-issuing reworded queries hunting for a better match is the
expensive habit here.

---

## 3. Known-wrong answers

Each is measured, each names the query that produces it, each has an open task.

### `get_dependencies` Incoming answers a well-formed zero outside TypeScript — GM-356

    get_dependencies("src/requests/adapters.py", Incoming)  ->  [], truncated: false
    get_dependencies("requests.adapters",        Incoming)  ->  4 correct rows

Same on Go (`render/render.go` → 0) and Rust
(`crates/searcher/src/sink.rs` → 0, `grep_searcher::sink` → 6). Outside
TypeScript the import graph's nodes are modules, not files — visible in any
Outgoing result as `kind: "Module"`, `filePath: null`. A file-path anchor
resolves literally to a file node, which has no incoming IMPORTS edge, and the
walk completes having found nothing. In TypeScript a module *is* a file, so
the two coincide.

The tool takes only `file_path`; passing a module path in it works. The
shipped guidance's claim that an Incoming walk "already answers every file
that imports this" is therefore TypeScript-only, and it also tells the agent
not to verify it with grep.

### A fully static `from <pkg> import <submodule>` builds no IMPORTS edge — GM-358

    src/requests/__init__.py:158    from . import packages, utils
    get_dependencies("requests.packages", Incoming)  ->  [], truncated: false
    find_references("requests.packages")             ->  src/requests/__init__.py

Found twice: `tests/test_utils.py`'s `from requests import compat` is likewise
the one file absent from `requests.compat`'s otherwise correct 13-file answer.
The statement is parsed — `find_references` sees it — and the IMPORTS edge is
not built from it. This contradicts the documented single exception, that only
a specifier no static fold can compute may be missing.

### Rust: a bare name resolves to a test fixture, a qualified name resolves to nothing — GM-360

`RegexMatcher` is declared four times in ripgrep — two production matchers,
two `pub(crate)` test helpers. `find_definition("RegexMatcher")` returns
`resolvedBy: "qualifiedName"`, **no `ambiguous` flag**, pointing at
`crates/matcher/tests/util.rs:8`. The others carry module-qualified names, so
the bare query matched the only declaration whose `qualifiedName` *is* the bare
string. `find_definition("matcher::RegexMatcher")` falls to
`semanticNeighbours`.

The control is Go: gin's `Binding`, declared twice behind build tags, returns
`ambiguous: true` with both candidates. Ambiguity detection works; Rust's
naming scheme slips past it.

### Rust: `find_implementations` omits blanket impls the index holds — GM-361

`find_implementations("Sink")` returns 12 rows, `hasMore: false`, describing 7
distinct implementors out of 9. Both blanket impls are missing; four rows are
exact duplicates; one row is a module. The edges exist —
`find_callers("sink::Sink::matched")` returns
`sink::<&'a mut S as Sink>::matched` and `sink::<Box as Sink>::matched`.

### Go: the interface is returned as its own first implementor — GM-362

`find_implementations("Render")` on gin v1.12.0 returns 19 rows; the first has
`implementingSymbolId` equal to the anchor's own `id`. TypeScript does not do
this — `CompletionVerifier` and `BudgetEstimator` each return implementors
only — so the control already exists.

### `startLine` is zero-based and nothing says so — GM-363

Consistent across all four languages, and the response proves it against
itself: `find_definition` returns `"startLine": 8` beside
`"source": {"firstLine": 9}` for the same declaration. One field is an index,
the field next to it is the line a human would cite, and their names do not
distinguish them.

### An index older than 2026-09-15 cannot be opened at all — GM-357

Not a tool answer, but the same shape one layer down. `schema::ensure_current`
applies the new DDL *before* reading `schema_version`, so
`CREATE INDEX ... ON nodes(language, container)` fails against a pre-schema-8
`nodes` table and the `reset()` written for exactly this case is never reached.
The daemon then cannot start for that project. `g-mesh clean` is the remedy and
the error message names neither it nor the cause — it prints forty lines of DDL.

---

## Why this keeps happening

Every entry in §3 is a *correct-looking* answer. None is an error, a
truncation, or a refusal. The tool surface is careful about saying when it is
incomplete — `truncated`, `hasMore`, `allUnresolved`, `excludedReferences`,
`resolvedFrom` all exist for that — and each defect above is a path where the
answer is wrong without reaching any of them.

Two habits follow, and they are cheap:

**A guarantee measured on TypeScript is a guarantee about TypeScript.** Until
this week every corpus here was TypeScript, and every defect above holds for
TypeScript and fails elsewhere. New language, new measurement.

**An empty result deserves the same suspicion as an error.** `[]` with
`truncated: false` is the most confident thing this server can say, and it is
what three of the six entries above return. When a query that should find
something finds nothing, the next step is to ask the same question a second
way — a module path instead of a file path, `find_references` instead of
`find_callers` — before concluding the answer is zero.
