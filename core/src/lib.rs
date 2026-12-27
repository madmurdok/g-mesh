//! Core's own modules are crate-private: the binary reaches them through
//! [`run`] and [`exit_code`], the integration tests through the doc-hidden
//! [`testkit`]. The modules of the crates split out of core stay re-exported
//! as `crate::X`, the paths core's own code names them by.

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

pub(crate) mod cli;
pub(crate) mod daemon;
pub(crate) mod ingest;
pub(crate) mod language_servers;
pub(crate) mod shim;
#[doc(hidden)]
pub mod testkit;
pub(crate) mod watcher;

pub use cli::{exit_code, run};
