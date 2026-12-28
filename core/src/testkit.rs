//! The one door from core's integration tests (`core/tests/it`,
//! `core/tests/scripts`) into the library: the crate's modules are
//! `pub(crate)`, and every item a test needs is re-exported here.
//!
//! Core's own modules are re-exported item by item, flattened to one level
//! per module, so moving an item inside core changes its line here and no
//! test. The modules of the crates split out of core are re-exported whole:
//! their paths are those crates' public API, not core internals.

pub use g_mesh_base::log_line;
pub use g_mesh_base::{config, control, indexing_status, ipc, knobs, log, paths, process, protocol};
pub use g_mesh_embed as embedding;
#[cfg(any(test, feature = "testkit"))]
pub use g_mesh_index::test_plugin;
pub use g_mesh_index::{gc, graph, languages, model, plugin_manifest, storage};
pub use g_mesh_mcp as mcp;

pub mod daemon {
    pub use crate::daemon::front::FRONT_IDLE_ENV;
    pub use crate::daemon::lifecycle::{CORE_IDLE_ENV, LIFELINE_PID_ENV, PLUGIN_IDLE_ENV};
    pub use crate::daemon::plugin_host::memory::process_tree_sample;
    pub use crate::daemon::plugin_host::process::{fingerprint, PluginProcess, BUNDLED_LANGUAGE};
    pub use crate::daemon::plugin_host::registry::{indexer_version, PluginRegistry};
    pub use crate::daemon::plugin_host::supervisor::PluginSupervisor;
    pub use crate::daemon::{
        inspect_daemon_lock, is_process_alive, read_pid_file, rebuild_in_progress, write_pid_file, DaemonLock,
    };

    pub mod build_stamp {
        pub use crate::daemon::build_stamp::{read, write};
    }
}

pub mod bulk_index {
    pub use crate::daemon::bulk_index::{run, ABSENT_COUNT_OFF_ENV, HOLD_LOCK_FILE_ENV, WALK_HOLD_FILE_ENV};
}

pub mod ingest {
    pub use crate::ingest::apply::{apply_semantic_pass, HOLD_COMPUTE_FILE_ENV};
    pub use crate::ingest::staleness::StalenessOutcome;
}

pub mod shim {
    pub use crate::shim::{DAEMON_LOG_ENV, DAEMON_LOG_FILE, PROJECT_DIR_ENV};
}

pub mod cli {
    pub use crate::cli::agent_instructions::AGENTS_MD_SNIPPET;
    pub use crate::cli::servers::PINS;

    pub mod status {
        pub use crate::cli::status::{collect, render, CoreState, Mode};
    }
}

pub mod language_servers {
    pub use crate::language_servers::ts_native_platform;
}
