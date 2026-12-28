# 0051. The language router is immutable for a daemon run; routing exclusions stay in the registry

## Status
Accepted (GM-714). Design:
[`GM-714-plugin-host-split.md`](../design/GM-714-plugin-host-split.md),
section 3.

## Context
`PluginRegistry` answered two kinds of questions with one type: which plugin
claims a path (extension routing, `exclude_dirs`, workspace `watch_files`,
manifest capabilities), and what the running plugins are doing (spawning,
dispatch, failed languages, deferred un-ignored files). The routing answers
depend only on plugin discovery, which runs once per daemon start: a plugin
install takes effect on the next start (ADR 0005). Some routing decisions
also depend on state that changes while the daemon runs: a language whose
bulk walk failed is not routed (ADR 0021), and files a large `.gitignore`
edit un-ignored are held back (`GITIGNORE_REINDEX_GUARD`).

## Decision
`plugin_host::router::LanguageRouter` holds only discovery's result and the
canonical project root. It is built once in `PluginRegistry::new`, takes no
lock, reads no index and owns nothing mutable. Every pure routing and
manifest question is answered by the router, and callers ask it through
`PluginRegistry::router()`; the registry keeps no delegating copy.

The mutable exclusions stay in the registry: the failed-language set, the
deferred un-ignored files and the once-per-extension notice set. A router
method whose answer depends on one of them takes it as a parameter
(`is_failed: impl Fn(&str) -> bool`, the stored watch-path rows), so the
registry keeps one lock per set, as before.

## Consequences
- Routing is testable with a `DiscoveredPlugins` value and a closure, with no
  registry, index or plugin process.
- If plugins ever become hot-reloadable, the reload builds a new router and
  swaps it whole (an `ArcSwap<LanguageRouter>` field); no router method has
  to learn about change. Until then nothing rebuilds it.
- A new routing question goes on the router if it depends on discovery
  alone, and on the registry if it depends on running state, which it passes
  into the router.
