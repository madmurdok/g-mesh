# Architecture Decision Records

This directory is the index and home for g-mesh's architecture decisions.

## Template

New decisions get their own file: `docs/adr/NNNN-<slug>.md` (four-digit,
zero-padded, incrementing — the next free number is `0046`). Use this
template:

```markdown
# NNNN. <Title>

## Status
Proposed | Accepted | Superseded by NNNN | Deprecated

## Context
What problem forced a decision. Constraints, forces, prior attempts.

## Decision
What was chosen, stated as a decision ("We will ..."), not a discussion.

## Consequences
What this makes easier or harder, going forward. Follow-on work it implies.
```

Keep it short — a screen or two. Long design exploration (options
considered, data flow, failure modes) belongs in `docs/architecture/`, not
in the ADR; the ADR records the decision itself and links out to the design
doc for the reasoning behind it.

## Index

### Existing design docs (`docs/architecture/`)

The seven docs below predate this directory and are indexed here, not
rewritten: one row per doc, plus one row per numbered decision for the docs
that already number their decisions individually. Everything else in them
(options considered, data flow, failure modes, measurement plans) stays in
place — read the doc itself for that detail.

| # | Decision | Doc |
|---|----------|-----|
| — | g-mesh v1: overall architecture (index/query pipeline, data model, MCP interface) | [`g-mesh-v1.md`](../architecture/g-mesh-v1.md#g-mesh-v1--architecture) |
| — | Multi-language plugins: Go and Rust first, plugin protocol and SDK, without paying again for language N+1 | [`multi-language-plugins.md`](../architecture/multi-language-plugins.md#multi-language-plugins-go-and-rust-first-without-paying-again-for-language-n1) |
| — | Modular multi-language plugin system (plugin boundary, components, data model) | [`plugin-modularity.md`](../architecture/plugin-modularity.md#modular-multi-language-plugin-system) |
| — | Plugin lifetime: plugins die with their daemon (GM-397) | [`plugin-lifetime.md`](../architecture/plugin-lifetime.md#plugin-lifetime-plugins-die-with-their-daemon-gm-397) |
| — | Symbol resolution: a ladder inside the tool, not rules outside it | [`symbol-resolution-ladder.md`](../architecture/symbol-resolution-ladder.md#symbol-resolution-a-ladder-inside-the-tool-not-rules-outside-it) |
| — | A qualifiedName-suffix rung in the resolution ladder (GM-469) | [`gm-469-qualified-name-suffix.md`](../architecture/gm-469-qualified-name-suffix.md#gm-469-a-qualifiedname-suffix-rung-in-the-resolution-ladder) |
| — | A type member and a same-named free fn in one module: the linker keeps the free fn (GM-470) | [`gm-470-member-free-fn-collision.md`](../architecture/gm-470-member-free-fn-collision.md#recommendation-fix-it-in-core-as-a-tie-break) |
| — | Pushed context: an Aider-style repo map for g-mesh | [`pushed-context-repo-map.md`](../architecture/pushed-context-repo-map.md#pushed-context-an-aider-style-repo-map-for-g-mesh) |
| — | Lazy indexing (GM-395): overall doc — see D1-D14 below for the individual decisions | [`lazy-indexing.md`](../architecture/lazy-indexing.md#lazy-indexing-gm-395) |
| D1 | Where laziness lives: the daemon starts idle; the shim is unchanged in when it spawns | [`lazy-indexing.md#d1`](../architecture/lazy-indexing.md#d1-where-laziness-lives-the-daemon-starts-idle-the-shim-is-unchanged-in-when-it-spawns) |
| D2 | Activation: any index-needing tool call triggers it; it runs once, independently of the caller; failure is reported, not fatal | [`lazy-indexing.md#d2`](../architecture/lazy-indexing.md#d2-activation-any-index-needing-tool-call-triggers-it-it-runs-once-independently-of-the-caller-failure-is-reported-not-fatal) |
| D3 | Two-phase readiness; embeddings leave the walk and become a separate pass | [`lazy-indexing.md#d3`](../architecture/lazy-indexing.md#d3-two-phase-readiness-embeddings-leave-the-walk-and-become-a-separate-pass) |
| D4 | `search_code` while embeddings are running: it waits (with progress and the D7 cap) | [`lazy-indexing.md#d4`](../architecture/lazy-indexing.md#d4-search_code-while-embeddings-are-running-it-waits-with-progress-and-the-d7-cap) |
| D5 | When the embedding pass starts: right after the structural phase and the semantic pass, as part of the same activation | [`lazy-indexing.md#d5`](../architecture/lazy-indexing.md#d5-when-the-embedding-pass-starts-right-after-the-structural-phase-and-the-semantic-pass-as-part-of-the-same-activation) |
| D6 | Progress notifications: a heartbeat while a call waits, only when the request carries a token | [`lazy-indexing.md#d6`](../architecture/lazy-indexing.md#d6-progress-notifications-a-heartbeat-while-a-call-waits-only-when-the-request-carries-a-token) |
| D7 | Wait cap and the "still indexing" answer | [`lazy-indexing.md#d7`](../architecture/lazy-indexing.md#d7-wait-cap-and-the-still-indexing-answer) |
| D8 | The watcher | [`lazy-indexing.md#d8`](../architecture/lazy-indexing.md#d8-the-watcher) |
| D9 | Reusing an existing index | [`lazy-indexing.md#d9`](../architecture/lazy-indexing.md#d9-reusing-an-existing-index) |
| D10 | Multi-project detection (cheap, bounded, marker-based) | [`lazy-indexing.md#d10`](../architecture/lazy-indexing.md#d10-multi-project-detection-cheap-bounded-marker-based) |
| D11 | Multi-project roots: a front daemon plus a session switch in the shim | [`lazy-indexing.md#d11`](../architecture/lazy-indexing.md#d11-multi-project-roots-a-front-daemon-plus-a-session-switch-in-the-shim) |
| D12 | Instructions text and the byte budget | [`lazy-indexing.md#d12`](../architecture/lazy-indexing.md#d12-instructions-text-and-the-byte-budget) |
| D13 | CLI and other paths | [`lazy-indexing.md#d13`](../architecture/lazy-indexing.md#d13-cli-and-other-paths) |
| D14 | Test-suite migration | [`lazy-indexing.md#d14`](../architecture/lazy-indexing.md#d14-test-suite-migration) |

### New ADRs (`docs/adr/NNNN-<slug>.md`)

Each decision made from here on gets its own file, added as a row here.

| # | Title | Status |
|---|-------|--------|
| 0001 | [IndexStore: one owner for the SQLite connection and its lock policy](0001-index-store.md) | Accepted |
| 0002 | [Bulk walk: one one-shot process per language, and one failure fails the walk](0002-bulk-walk.md) | Accepted; decision 2 superseded by 0021 |
| 0003 | [MCP prompt text: instructions rendered from the index's languages, terse tool schemas](0003-mcp-instructions-rendering.md) | Accepted |
| 0004 | [Daemon lifecycle: startup order, the singleton lock, two idle timers and the orphan exit](0004-daemon-lifecycle.md) | Accepted |
| 0005 | [Plugin manifest: read once, fail hard, resolve paths at read time](0005-plugin-manifest.md) | Accepted |
| 0006 | [Language server scan scope: pyright gets the walker's exclude](0006-language-server-scan-scope.md) | Accepted |
| 0007 | [Embedding cache: machine-wide, keyed by the embedded text and the model's bytes](0007-embedding-cache.md) | Accepted |
| 0008 | [Workspace reindex: walk into a staging index, swap in only the difference](0008-workspace-reindex-staging-swap.md) | Accepted |
| 0009 | [Semantic pending: say which files a running post-swap semantic pass has not reached](0009-semantic-pending.md) | Accepted |
| 0010 | [search_code: a below-floor name query is told `noMatch`, a below-floor prose query `lowSimilarity`](0010-search-code-low-similarity-on-prose.md) | Accepted |
| 0011 | [Embedding model: switch to jina-v2-base-code int8](0011-embedding-model-int8.md) | Accepted |
| 0012 | [Embedded text: the doc comment trimmed to its prose outline](0012-embedded-text-structured.md) | Accepted |
| 0013 | [Score cursor: the score travels as its f64 bits](0013-score-cursor-bits.md) | Accepted |
| 0014 | [A switched session's tool results name the project that answered](0014-answering-project-stamp.md) | Accepted |
| 0015 | [qualifiedName is plugin-segmented; core never parses separators](0015-qualified-name-segments.md) | Accepted |
| 0016 | [search_code: a cross-encoder reorders the top 30, the verdict stays the embedding's](0016-cross-encoder-rerank.md) | Accepted |
| 0017 | [The semantic rung embeds off the async workers; plain store reads stay on them](0017-semantic-rung-off-the-worker.md) | Accepted |
| 0018 | [Plugins declare the query shapes that are never their symbols](0018-non-symbol-query-shapes.md) | Accepted |
| 0019 | [Plugins declare the prefixes that, stripped, leave one of their symbols](0019-symbol-query-prefixes.md) | Accepted |
| 0020 | [Plugins declare whether a named re-export shadows a glob](0020-named-reexport-shadows-glob.md) | Accepted |
| 0021 | [Bulk walk: one language's failure costs only that language, and the index says which](0021-per-language-bulk-outcome.md) | Accepted |
| 0022 | [Instructions say which languages are covered; per-answer facts move to the answer](0022-instructions-coverage-states.md) | Accepted |
| 0023 | [The project model tracks file presence on `fileChanged`; resolution configs are watch files](0023-project-model-tracks-file-presence.md) | Accepted |
| 0024 | [A semantic tier refines an edge by binding a declaration, all or nothing per edge](0024-semantic-tier-refines-by-binding-a-declaration.md) | Accepted |
| 0025 | [Project walks follow symlinks; a file's identity is its real spelling when the plain walk reaches it](0025-project-walk-follows-symlinks.md) | Accepted |
| 0026 | [Created files of one batch reach the plugin as a `filesCreated` notification](0026-batch-created-files-notification.md) | Accepted |
| 0027 | [Plugin fetch verifies checksums in Rust, a third implementation of the install rule](0027-plugin-fetch-checksums-in-rust.md) | Accepted |
| 0028 | [Anchored responses rank by structure and answer before evidence](0028-anchored-responses-rank-and-answer-first.md) | Accepted |
| 0029 | [Core ships its link result to the semantic tier, and the tier decides agreement with it](0029-core-ships-its-link-result-to-the-semantic-tier.md) | Accepted |
| 0030 | [The test suite runs as named sections, defined in one script](0030-test-sections.md) | Accepted |
| 0031 | [Local test runs: lib tests in one process, heavy tests at batch end](0031-local-test-runs.md) | Accepted |
| 0032 | [Semantic tiers execute no project code](0032-semantic-tiers-execute-no-project-code.md) | Accepted |
| 0033 | [Semantic tiers reach no network and write nothing under the project root](0033-semantic-tiers-reach-no-network-and-write-nothing.md) | Accepted |
| 0034 | [Semantic exact answers of CALLS and REFERENCES bypass the linker's visibility check](0034-semantic-answers-bypass-visibility.md) | Accepted |
| 0035 | [Engine CALLS answers link to functions, variables and types; the bridge drops enclosing-node landings](0035-engine-calls-answers-kind-rule.md) | Accepted |
| 0036 | [A call names its project; a contested selection refuses calls that do not](0036-per-call-project-routing.md) | Accepted |
| 0037 | [The rust tier refuses a cargo config `[env]` that sets a dynamic-loader variable](0037-rust-tier-refuses-cargo-env-loader-vars.md) | Accepted |
| 0038 | [Rust enum variants are nodes, of the kind each shape is in Rust's value namespace](0038-rust-enum-variants-are-nodes.md) | Accepted |
| 0039 | [The rust server runs under an OS sandbox that denies mapping and exec of project code](0039-rust-server-runs-under-an-os-sandbox.md) | Accepted |
| 0040 | [The rust server's sandbox denies network and writes outside its temp dir and the cargo caches](0040-rust-sandbox-denies-network-and-writes.md) | Accepted |
| 0041 | [`g-mesh deps` reads the index directly after a daemon readiness wait](0041-deps-cli-reads-the-index-after-a-daemon-readiness-wait.md) | Accepted |
| 0042 | [The cross-encoder reads an enriched text: enclosing, path words and a 48-token body](0042-enriched-reranker-text.md) | Accepted |
| 0043 | [The rerank runs the int8 cross-encoder one pair per run, and skips an exact-name window](0043-int8-rerank-one-pair-per-run.md) | Accepted |
| 0044 | [The rerank model is a selectable variant](0044-qat-reranker-variant.md) | Proposed |
| 0045 | [The embedding model is a selectable variant, with its own floors and blend weights](0045-embedding-model-variant.md) | Proposed |
| 0046 | [Language servers are provisioned by g-mesh on a person's command](0046-language-servers-provisioned-on-command.md) | Accepted |
| 0047 | [A container scope is resolved through an ancestor's re-export when the plugin sends its segments](0047-scope-resolved-through-ancestor-reexport.md) | Accepted |
| 0048 | [A prose query's low-similarity sentence comes from a learned model on the fitted stack; a name query keeps the floors](0048-learned-prose-verdict.md) | Accepted |
| 0049 | [TypeScript's semantic tier runs the native server first, told apart from vtsls by its probe, and binds overloads through `signatureHelp`](0049-typescript-native-server-first.md) | Accepted |
| 0050 | [An on-demand server's empty answer is deferred by the edit clock, not by its progress](0050-on-demand-deferral-reads-the-edit-clock.md) | Accepted |
| 0051 | [The language router is immutable for a daemon run; routing exclusions stay in the registry](0051-immutable-language-router.md) | Accepted |
