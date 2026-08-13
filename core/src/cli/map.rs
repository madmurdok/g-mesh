//! `g-mesh map`: thin CLI glue over the repo-map pipeline
//! (`map::rank` -> `map::select` -> `map::render`), per
//! docs/architecture/pushed-context-repo-map.md's "Interfaces > CLI".
//!
//! This module owns none of the map's own logic - ranking, budget selection
//! and rendering all live in `crate::map` (tasks #177/#178/#179), and the
//! `AGENTS.md` write lives in `cli::agent_instructions` (task #180). What
//! this file adds is: resolving the current project, checking the one
//! precondition every reader of the index has to check first (has it been
//! indexed at all?), and turning the result into either stdout output or a
//! file write, matching every other human-facing subcommand's shape
//! (`cli::status`, `cli::reindex`).
//!
//! # Reusing the "still indexing" convention
//!
//! The MCP tools' answer to "the index isn't ready yet" is
//! [`crate::mcp::STILL_INDEXING`] - a fixed constant, deliberately shared
//! across all eight tools (see its own doc comment) so an agent's next move
//! does not depend on which tool it happened to ask. This command reuses the
//! exact same text rather than inventing CLI-specific wording, for the same
//! reason: a person reading `g-mesh map`'s failure and an agent reading a
//! tool's failure should recognize them as the same condition.
//!
//! What differs is *how* the condition is detected. The MCP tools ask a live
//! daemon's in-memory [`crate::daemon::indexing_status::IndexingStatus`],
//! which only exists inside a running daemon process. This command has no
//! daemon connection at all - like `cli::status`, it reads `index.db`
//! directly off disk - so it checks the same durable fact `cli::status`
//! already checks for its own "never fully walked" line:
//! [`schema::bulk_index_completed`]. That is the on-disk record the daemon
//! itself consults to decide whether the in-memory flag should even start
//! out set (see `daemon::mod`'s cold-start branch), so the two checks agree
//! by construction: a project this command calls "still building" is exactly
//! a project whose next daemon start would begin a cold-start walk.
//!
//! No index file on disk at all - a project nothing has ever indexed - is
//! folded into the same case rather than given its own message: there is no
//! meaningful difference, from a caller's point of view, between "never
//! walked" and "walked, but the file is gone", and `cli::status` makes the
//! same call for its own "never fully walked" line.
//!
//! # Reusing the file-count convention
//!
//! `total_files_indexed` (what `render_text`/`render_json` print in their
//! header - see `map::render`'s own doc comment on why the caller has to
//! supply it) is counted the same way `cli::status::index_status` already
//! counts "how many files does the graph actually cover": one `File` node
//! per file the plugin parsed (`SELECT ... FROM nodes WHERE kind = 'File'`).
//! `status`'s own version cross-references that count against a fresh disk
//! walk to compute coverage; this command has no need for the disk side of
//! that comparison; just the index's own count, so the query here is a
//! plain aggregate rather than a copy of `status`'s heavier structure.

use std::path::Path;

use anyhow::{Context, Result};
use clap::ValueEnum;
use rusqlite::{Connection, OpenFlags};

use crate::cli::agent_instructions;
use crate::map::{rank, render, select};
use crate::mcp::STILL_INDEXING;
use crate::storage::{connection, schema};

/// `--tokens`'s default budget - matches Aider's own default and the design
/// doc's "Interfaces > CLI" section.
pub const DEFAULT_TOKENS: usize = 1000;

/// `map::select::select`'s `generation` parameter has no real counter behind
/// it yet (see that module's own doc comment on `RepoMap::generation`) - `0`
/// is the documented placeholder every caller passes until one exists.
const NO_GENERATION: u64 = 0;

/// `--format`'s two shapes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// `map::render::render_text` - the same block body written into
    /// `AGENTS.md`.
    Text,
    /// `map::render::render_json` - the structured rendering.
    Json,
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Format::Text => "text",
            Format::Json => "json",
        })
    }
}

/// Runs `g-mesh map` against the current directory's project, per the flags
/// `cli::mod`'s `Command::Map` parsed.
pub fn run(tokens: usize, format: Format, write: bool) -> Result<()> {
    let project_root =
        std::env::current_dir().context("failed to resolve the current directory")?;
    run_for_project(&project_root, tokens, format, write)
}

/// [`run`]'s real work, taking `project_root` explicitly rather than reading
/// the process's cwd - split out the same way `cli::reindex::reindex` and
/// `cli::status::collect` are, so tests exercise a real temporary project
/// root instead of mutating global process state.
///
/// `--write` takes over entirely: it never prints the rendered map to
/// stdout (only a short confirmation line), per the acceptance criterion
/// that a full write shouldn't also dump the map to the terminal. Without
/// it, `--format` decides what gets printed.
fn run_for_project(project_root: &Path, tokens: usize, format: Format, write: bool) -> Result<()> {
    let (map, total_files_indexed) = generate(project_root, tokens)?;

    if write {
        let rendered = render::render_text(&map, total_files_indexed);
        let agents_md = project_root.join("AGENTS.md");
        let existed_before = agents_md.exists();
        let written = agent_instructions::ensure_repo_map_block(project_root, &rendered)
            .context("failed to write the repo map into AGENTS.md")?;
        if written {
            println!("g-mesh: repo map written to AGENTS.md");
        } else if !existed_before {
            // `ensure_repo_map_block` never creates AGENTS.md on its own -
            // see its doc comment - so a project with none gets told why
            // nothing happened rather than a silent no-op.
            println!(
                "g-mesh: no AGENTS.md found - run `g-mesh init --agent <tool>` first, \
                 then `g-mesh map --write` again"
            );
        } else {
            println!("g-mesh: AGENTS.md's repo map is already up to date");
        }
        return Ok(());
    }

    match format {
        Format::Text => print!("{}", render::render_text(&map, total_files_indexed)),
        Format::Json => {
            let json = render::to_json_string(&map, total_files_indexed)
                .context("failed to render the repo map as JSON")?;
            println!("{json}");
        }
    }
    Ok(())
}

/// Ranks, selects and returns the map for `project_root`, plus the total
/// number of files the index covers - everything both `--format` branches
/// and `--write` need. Split out from [`run`] so it can be exercised against
/// a temporary project root without taking over the process's real cwd.
///
/// Fails with [`STILL_INDEXING`] - see the module doc's "Reusing the 'still
/// indexing' convention" - when the project has no index yet or its
/// cold-start walk has never completed.
pub fn generate(project_root: &Path, tokens: usize) -> Result<(select::RepoMap, usize)> {
    let Some(conn) = open_index_read_only(project_root)? else {
        anyhow::bail!("{STILL_INDEXING}");
    };
    if !schema::bulk_index_completed(&conn)
        .context("failed to check whether the project has been indexed")?
    {
        anyhow::bail!("{STILL_INDEXING}");
    }

    let graph =
        rank::compute(&conn).context("failed to rank the project's resolved edge graph")?;
    let map = select::select(&graph, tokens, NO_GENERATION);
    let total_files_indexed = count_indexed_files(&conn)?;

    Ok((map, total_files_indexed))
}

/// Opens `project_root`'s `index.db` read-write-without-create - the same
/// flags and the same "an abandoned daemon may have left a WAL that needs
/// recovery" reasoning `cli::status::index_status` uses - and returns `None`
/// rather than erroring when no index exists yet, which the caller folds
/// into the same "still building" answer as an incomplete walk.
fn open_index_read_only(project_root: &Path) -> Result<Option<Connection>> {
    let db_path = connection::project_dir(project_root)
        .context("failed to resolve the project's state directory")?
        .join("index.db");
    if !db_path.exists() {
        return Ok(None);
    }
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_URI,
    )
    .with_context(|| format!("failed to open the project index at {}", db_path.display()))?;
    Ok(Some(conn))
}

/// The total number of files the index has a `File` node for - see the
/// module doc's "Reusing the file-count convention".
fn count_indexed_files(conn: &Connection) -> Result<usize> {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM nodes WHERE kind = 'File'", [], |row| row.get(0))
        .context("failed to count the project's indexed files")?;
    Ok(count as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema;
    use crate::storage::write::{self, Diff, EdgeRecord, NodeRecord};

    fn project() -> tempfile::TempDir {
        tempfile::tempdir().expect("failed to create a temp project root")
    }

    /// Opens (and schema-initializes) the index a real daemon would have
    /// left behind for `project_root`, without going through a live daemon
    /// or plugin - the same shortcut `cli::status`'s own fixtures use.
    fn indexed_project() -> tempfile::TempDir {
        let project = project();
        let mut conn = connection::open(project.path()).expect("failed to open a fresh index");
        // `ensure_current`, not bare `apply`: the latter only runs the DDL
        // and leaves no `meta` row at all, which would make
        // `record_bulk_index`'s `UPDATE ... WHERE id = 1` a silent no-op -
        // `cli::status`'s own fixtures hit this same requirement.
        schema::ensure_current(&conn, "test").expect("failed to initialize the schema");

        // A minimal two-file graph, just enough for `rank::compute` to
        // produce a non-empty `RankedGraph` - mirrors `map::rank`'s own test
        // fixtures.
        write::apply_diff(
            &mut conn,
            &Diff {
                upsert_nodes: vec![
                    NodeRecord::new("fileA", "File", "a.ts", "a.ts", "a.ts", "typescript"),
                    NodeRecord::new("fileB", "File", "b.ts", "b.ts", "b.ts", "typescript"),
                    {
                        let mut n = NodeRecord::new(
                            "a_fn",
                            "Function",
                            "a_fn",
                            "a.ts::a_fn",
                            "a.ts",
                            "typescript",
                        );
                        n.exported = true;
                        n.signature = Some("a_fn(): void".to_string());
                        n
                    },
                    {
                        let mut n = NodeRecord::new(
                            "b_fn",
                            "Function",
                            "b_fn",
                            "b.ts::b_fn",
                            "b.ts",
                            "typescript",
                        );
                        n.exported = true;
                        n.signature = Some("b_fn(): void".to_string());
                        n
                    },
                ],
                upsert_edges: vec![EdgeRecord::new(
                    "e1",
                    "a_fn",
                    "b_fn",
                    "CALLS",
                    "ts-compiler",
                    true,
                )],
                ..Default::default()
            },
        )
        .expect("failed to write the fixture graph");
        schema::record_bulk_index(&conn).expect("failed to mark the fixture as fully walked");

        project
    }

    #[test]
    fn generate_fails_with_the_still_indexing_message_when_no_index_exists() {
        let project = project();

        let err = generate(project.path(), DEFAULT_TOKENS).unwrap_err();

        assert!(
            err.to_string().contains(STILL_INDEXING),
            "expected the shared still-indexing message, got: {err}"
        );
    }

    #[test]
    fn generate_fails_with_the_still_indexing_message_when_the_walk_never_completed() {
        let project = project();
        // A schema-initialized index that has never recorded a completed
        // walk - the state a daemon mid-cold-start (or one that crashed
        // partway through) leaves behind.
        let conn = connection::open(project.path()).expect("failed to open a fresh index");
        schema::ensure_current(&conn, "test").expect("failed to initialize the schema");

        let err = generate(project.path(), DEFAULT_TOKENS).unwrap_err();

        assert!(
            err.to_string().contains(STILL_INDEXING),
            "expected the shared still-indexing message, got: {err}"
        );
    }

    #[test]
    fn generate_returns_a_ranked_map_and_the_total_indexed_file_count() {
        let project = indexed_project();

        let (map, total_files_indexed) = generate(project.path(), DEFAULT_TOKENS).unwrap();

        assert_eq!(total_files_indexed, 2, "the fixture has two File nodes");
        assert!(!map.files.is_empty(), "the two-file, one-edge fixture must produce a ranked map");
    }

    #[test]
    fn tokens_budget_changes_the_resulting_map_size() {
        let project = indexed_project();

        let (unbudgeted, _) = generate(project.path(), usize::MAX / 2).unwrap();
        let (tight, _) = generate(project.path(), 0).unwrap();

        assert!(!unbudgeted.files.is_empty());
        assert!(tight.files.is_empty(), "a zero-token budget must select nothing");
        assert_ne!(unbudgeted.est_tokens, tight.est_tokens);
    }

    #[test]
    fn run_writes_the_agents_md_block_and_prints_only_a_confirmation() {
        let project = indexed_project();
        agent_instructions::ensure_agents_md(project.path())
            .expect("failed to seed AGENTS.md for the write test");

        run_for_project(project.path(), DEFAULT_TOKENS, Format::Text, true)
            .expect("`g-mesh map --write` must succeed against an indexed project");

        let agents_md = std::fs::read_to_string(project.path().join("AGENTS.md"))
            .expect("AGENTS.md must exist after --write");
        assert!(agents_md.contains("<!-- g-mesh:repo-map:begin -->"), "{agents_md}");
        // Only `b.ts` shows up: `b_fn` is the edge's *destination*, the only
        // symbol that earns redistributed rank (see `rank::compute`'s own
        // module doc) - `a.ts` never becomes a map entry because it has no
        // ranked symbol of its own to list.
        assert!(agents_md.contains("b.ts"), "{agents_md}");
    }

    #[test]
    fn run_write_without_an_agents_md_is_a_no_op_that_still_succeeds() {
        let project = indexed_project();

        run_for_project(project.path(), DEFAULT_TOKENS, Format::Text, true)
            .expect("`g-mesh map --write` must not fail just because AGENTS.md is absent");

        assert!(
            !project.path().join("AGENTS.md").exists(),
            "map --write must never create AGENTS.md on its own"
        );
    }
}
