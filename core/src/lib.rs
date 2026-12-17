pub use g_mesh_base::{
    config, control, fsutil, indexing_status, ipc, knobs, log, paths, process, project_walk, protocol,
};
pub use g_mesh_base::{log_line, log_role, log_timing};

pub mod cli;
pub mod daemon;
pub mod embedding;
pub mod gc;
pub mod graph;
pub mod index_health;
pub mod ingest;
pub mod languages;
pub mod link;
pub mod mcp;
pub mod model;
pub mod plugin_manifest;
pub mod project_detect;
pub mod shim;
pub mod storage;
/// A fake, protocol-speaking plugin for unit tests that need two languages.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub mod test_plugin;
pub mod watcher;
