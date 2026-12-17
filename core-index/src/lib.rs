//! The g-mesh data layer: the index model and its SQLite storage, graph read
//! queries, link passes, plugin manifests, the language catalogue, index
//! health and GC. This crate names no g-mesh crate above it; `g-mesh`
//! re-exports its modules from `lib.rs`.

pub mod gc;
pub mod graph;
pub mod index_health;
pub mod languages;
pub mod link;
pub mod model;
pub mod plugin_manifest;
pub mod project_detect;
pub mod storage;
/// A fake, protocol-speaking plugin for unit tests that need two languages.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub mod test_plugin;
