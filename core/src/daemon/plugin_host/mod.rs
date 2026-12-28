//! The plugin host: everything the daemon needs to run language plugins.
//!
//! - [`process`]: one plugin process and its JSON-RPC round trips.
//! - [`supervisor`]: one plugin's idle sleep, dirty-file queue, memory limit
//!   and crash recovery.
//! - [`registry`]: the daemon's per-language supervisors, spawned on first
//!   use, and the dispatch of file changes to them. Its module doc holds the
//!   lock order.
//! - [`router`]: which plugin claims a path, from discovery alone.
//! - `reconcile`: the registry's `.gitignore` gate and its reconciliation of
//!   the index with the disk.
//! - [`memory`]: the process-tree memory sample the supervisor checks.

pub(crate) mod memory;
pub(crate) mod process;
mod reconcile;
pub(crate) mod registry;
pub(crate) mod router;
pub(crate) mod supervisor;

pub(crate) use process::{PluginProcess, RoundTripTimeouts};
#[cfg(test)]
pub(crate) use reconcile::GITIGNORE_REINDEX_GUARD;
pub(crate) use reconcile::{ReconcileMode, ReconcileScope};
pub(crate) use registry::PluginRegistry;
pub(crate) use router::LanguageRouter;
pub(crate) use supervisor::{AwakeHold, PluginSupervisor};
