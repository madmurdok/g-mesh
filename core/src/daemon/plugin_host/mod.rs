//! The plugin host: everything the daemon needs to run language plugins.
//!
//! - [`process`]: one plugin process and its JSON-RPC round trips.
//! - [`supervisor`]: one plugin's idle sleep, dirty-file queue, memory limit
//!   and crash recovery.
//! - [`registry`]: the daemon's per-language supervisors and the index
//!   reconciliation over them. Its module doc holds the lock order.
//! - [`memory`]: the process-tree memory sample the supervisor checks.

pub(crate) mod memory;
pub(crate) mod process;
pub(crate) mod registry;
pub(crate) mod supervisor;

pub(crate) use process::{PluginProcess, RoundTripTimeouts};
pub(crate) use registry::PluginRegistry;
pub(crate) use supervisor::{AwakeHold, PluginSupervisor};
