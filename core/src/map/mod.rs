//! Repo-map generation: turning the resolved edge graph already sitting in
//! `index.db` into a ranked, token-budgeted textual summary that gets pushed
//! into `AGENTS.md` - see docs/architecture/pushed-context-repo-map.md for
//! the full design (Data Model, "Ranking, concretely", and constraint C2 on
//! why this has to be query-independent and prefix-stable).
//!
//! Three pieces, landing as separate tasks and slotting in here side by
//! side:
//!
//! - [`rank`] - builds the file-level weighted digraph from
//!   `storage::edges`, runs PageRank over it, and redistributes file rank
//!   down to individual symbols. Pure function of the DB: one read
//!   transaction, no other I/O, no mutation.
//! - [`select`] - takes `rank`'s output plus a token budget and
//!   returns the subset of symbols that fits.
//! - [`render`] - formats a selection as text and JSON, including the
//!   routing disclaimer that points back at the MCP tools (C3).
pub mod rank;
pub mod render;
pub mod select;
