pub use g_mesh_base::{
    config, control, fsutil, indexing_status, ipc, knobs, log, paths, process, project_walk, protocol,
};
pub use g_mesh_base::{log_line, log_role, log_timing};
pub use g_mesh_embed as embedding;
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub use g_mesh_index::test_plugin;
pub use g_mesh_index::{
    gc, graph, index_health, languages, link, model, plugin_manifest, project_detect, storage,
};
pub use g_mesh_mcp as mcp;

pub mod cli;
pub mod daemon;
pub mod ingest;
pub mod language_servers;
pub mod shim;
pub mod watcher;
