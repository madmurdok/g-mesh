//! Auto-installs the cross-tool project-instruction files that
//! `g-mesh init --agent <tool>...` writes, instead of asking a person to
//! hand-copy the snippet README.md documents.
//!
//! # Design: one shared file plus small bridges, not one file per tool
//!
//! `AGENTS.md` is the real 2026 cross-tool convention - Cursor, Windsurf,
//! GitHub Copilot, OpenAI Codex CLI, Kimi Code CLI, Aider and others all read
//! it natively, so writing it once already covers most of that list with
//! nothing tool-specific. Only two tools need anything extra, because they
//! read a differently-named file instead of `AGENTS.md`: Claude Code reads
//! `CLAUDE.md`, and Gemini CLI defaults to `GEMINI.md`. Both happen to
//! support the same `@path` import syntax, so the "extra" work for either is
//! one line - `@AGENTS.md` as the file's first line - rather than a second
//! copy of the whole snippet that could quietly drift from the first. That
//! is why [`apply`] always ensures `AGENTS.md` exists whenever any target was
//! named (every bridge depends on it) and only writes a bridge file for the
//! specific tool(s) actually requested.
//!
//! # Idempotence
//!
//! Both [`ensure_agents_md`] and [`ensure_bridge_file`] are safe to run
//! repeatedly, and safe to run against a file a person has already started
//! editing by hand:
//!
//! - [`ensure_agents_md`] wraps its injected block in
//!   `<!-- g-mesh:agents-md:begin -->` / `<!-- g-mesh:agents-md:end -->`
//!   marker comments. A second run checks for the marker's presence, not for
//!   the exact snippet text, so hand-written content elsewhere in the file is
//!   never touched and a second `init` never appends a second copy.
//! - [`ensure_bridge_file`] checks whether the file's first line already
//!   reads `@AGENTS.md`. No marker is needed there because the only thing
//!   this function ever writes is that one line, prepended once.
//!
//! # A second, independent block: the repo map (task #180)
//!
//! [`ensure_repo_map_block`] adds a *second* marker-delimited block to the
//! same `AGENTS.md`, wrapped in its own `<!-- g-mesh:repo-map:begin -->` /
//! `<!-- g-mesh:repo-map:end -->` markers - see
//! `docs/architecture/pushed-context-repo-map.md`, "Interfaces > Rendered
//! format". It follows [`ensure_agents_md`]'s write contract (marker-scoped
//! replace, append when the marker is absent, hand-written content and the
//! *other* block both left untouched) with one deliberate difference: the
//! repo map's content is expected to change over the life of a project (the
//! map is regenerated whenever the index's source changes - see the design
//! doc's "Data Flow"), so this function always replaces the block's body
//! in place rather than treating "marker present" as "nothing to do".
//! Idempotence instead comes from content equality: if the freshly rendered
//! block would produce byte-identical file contents, no write happens and
//! `Ok(false)` is returned.
//!
//! It also differs from [`ensure_agents_md`] in one more way, and this one
//! is not a style choice: per the design doc's Failure Modes table ("No
//! `AGENTS.md`, or the map markers are absent" -> "No-op ... g-mesh does not
//! create the file for this feature alone"), [`ensure_repo_map_block`] never
//! creates `AGENTS.md`. If the file does not exist yet, it is a pure no-op.
//! [`ensure_agents_md`] itself *does* create the file when absent (see
//! above) - `g-mesh init --agent` remains the only entry point that creates
//! `AGENTS.md` for the repo map to land in later.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

use crate::cli::AgentTarget;

const BEGIN_MARKER: &str = "<!-- g-mesh:agents-md:begin -->";
const END_MARKER: &str = "<!-- g-mesh:agents-md:end -->";
const BRIDGE_LINE: &str = "@AGENTS.md";

/// Markers wrapping the repo-map block - see [`ensure_repo_map_block`] and
/// the module doc's "A second, independent block" section. Distinct from
/// [`BEGIN_MARKER`]/[`END_MARKER`] so the two blocks can be found, replaced,
/// and removed independently of one another.
const REPO_MAP_BEGIN_MARKER: &str = "<!-- g-mesh:repo-map:begin -->";
const REPO_MAP_END_MARKER: &str = "<!-- g-mesh:repo-map:end -->";

/// The canonical cross-tool project-instruction snippet.
///
/// Copied from README.md's "Reducing self-verification cost" section and the
/// user's own `~/.claude/CLAUDE.md` "Code search" section, and mirrored in
/// g-mesh-bench's `GMESH_CONFIGURED_CLAUDE_MD` - all three must be kept in
/// sync by hand if this ever changes.
pub const AGENTS_MD_SNIPPET: &str = r#"# Code search (TypeScript/JavaScript projects)

- In TS/JS projects, prefer g-mesh (`mcp__g-mesh__*`) for cross-file impact analysis, ambiguous naming (same symbol name declared in different scopes/files), and call-graph/multi-hop questions (callers, implementations, transitive dependencies) — grep can't resolve these reliably and has real unbounded cost (many round-trips, occasionally very expensive) when it tries. For simple, unambiguous single-symbol lookups, grep/`Explore`/manual reading is often just as fast and cheaper — g-mesh's tool schema adds fixed overhead per turn that doesn't pay for itself on easy questions (measured: g-mesh costs *more* tokens than grep on simple lookups, both isolated and in a long session — see `g-mesh-bench/docs/results/v0.2.0-session-economy-findings.md`). Fall back to grep when g-mesh returns no result, errors, or the target isn't something it tracks (non-code files, config, CSS, etc.).
- No manual indexing command exists or is needed. The g-mesh daemon bootstraps and indexes a project automatically on its first tool call in that project's directory. On first use in a new project, just issue any g-mesh call (e.g. `get_file_outline` on a source file) to trigger indexing, then proceed.
- How to use the tools:
  - `get_file_outline(file_path)` — list a file's top-level symbols before reading it in full, or to find the right symbol name to query next.
  - `find_definition(symbol_name)` or `find_definition(file_path, position)` — resolve a symbol to its definition and get its `symbol_id`. Not required before the tools below — they accept `symbol_name` directly and skip this call when the name is likely unambiguous, saving a round-trip. Call `find_definition` first only when you already expect ambiguity or need the declaration site itself.
  - `find_references(symbol_name or symbol_id)` — every usage of a symbol across the project; use before renaming or removing something.
  - `find_callers(symbol_name or symbol_id)` / `find_callees(...)` — walk the call graph up or down from a function.
  - `find_implementations(symbol_name or symbol_id)` — concrete types implementing an interface/abstract class.
  - `get_dependencies(file_path, direction: Outgoing|Incoming)` — walk the import graph (what a file imports / what imports it); use for impact analysis before changing a shared module.
  - `search_code(query)` — free-text semantic search over doc comments and signatures, ranked by similarity. Default to this as your *first* move on a "find the function/bug that does X" prompt when no symbol name is given — not something to reach for only after Grep has already failed a few times. Measured: on a bug-hunt task with no named symbol, reps that called `search_code` first converged in 8-11 turns; the one rep that skipped it and grep-guessed regex patterns from turn 1 took 15 turns for the same final answer (g-mesh-bench, `ex-implement-mutateelement-elbow-zero-position`). Skip it only for a symbol whose name you already know — `find_definition`/`find_references` are cheaper and exact there. Needs the project's embedding model available; if it errors saying semantic search is unavailable, fall back to grep or the structural tools instead.
  - If a `symbol_name` turns out ambiguous, the result carries `ambiguous: true` with a ranked candidate list — re-query using a candidate's `id` as `symbol_id`, not its `qualifiedName` (the same qualifiedName can name more than one declaration).
- Typical flow: call `find_references`/`find_callers`/`find_callees`/`find_implementations` directly with `symbol_name` when it's likely unique; only call `find_definition` first if you expect ambiguity or need the declaration site itself. Use `get_file_outline` first if you don't already know the right symbol name.
- A `find_references`/`find_callers`/`find_callees`/`find_implementations` result is complete for the question it answers when: it was anchored by `symbol_id` or an unambiguous `symbol_name` (same guarantee either way), every row shows `resolved: true`, and the response has no `allUnresolved: true` flag — don't re-verify that with grep/Read. As of g-mesh 0.8.x, `resolved: false` is a narrow, accurate signal (only edges whose target is in another file g-mesh couldn't confirm — same-file edges are always `resolved: true`, matched against declarations actually in scope), not a blanket disclaimer, so still check: a row that shows `resolved: false` (check that row, not the whole list), a response with `allUnresolved: true` (the whole page is unconfirmed), or anything the result doesn't claim to cover at all — e.g. whether other, similarly-named symbols exist elsewhere, or a method call reached through a variable receiver (`x.foo()`, which produces no edge by design). Measured on real g-mesh-bench runs after the 0.8.x same-file-resolution fix: mean cost dropped ~38% and mean turns ~35% on the task this was tested on, with the remaining tool calls answering things g-mesh genuinely doesn't cover rather than re-checking it (see g-mesh's README "Reducing self-verification cost" section) — but grep/Read still earn their keep on the cases above, so don't suppress those.
- `find_callers`/`find_callees` only ever walk `CALLS` edges, and a `CALLS` edge only exists when the call site sits lexically inside a *named, tracked* function or method. A call written at a file's top level, or inside an anonymous/inline callback that isn't itself extracted as its own symbol (exactly the shape of `it("...", () => { requireTask(...) })` in a test file), gets a `REFERENCES` edge instead — which `find_callers` never sees, even on an otherwise complete, `resolved: true`, `hasMore: false` page. That's not a hole in its own guarantee (it's complete for `CALLS` edges specifically), but it's narrower than "every place this is called" when the prompt implies that — use `find_references` instead of (or in addition to) `find_callers` whenever the task needs an exhaustive caller list (before a rename/removal, or anything that should include test files).
- A `get_dependencies` result's completeness is signaled by `truncated`/`truncatedBy`, not a per-row `resolved` flag — there isn't one; a multi-hop path can't be summarized by one boolean the way a single edge can. `truncated: false` means the walk reached everything within its depth/fanout bounds — trust it fully, don't re-verify with grep. `truncated: true` needs a follow-up keyed off `truncatedBy`, not a blanket re-query: on `maxDepth`, re-call anchored on the returned `frontierNodes` to go further; on `maxFanout`, that one node had more imports/importers than the fanout cap, so re-query just that node with the single-hop tools' own pagination; on `explorationBudget`/`responseSize`, call again with the returned `resumeToken`. The default `max_depth` is only 2 (shallower than a single-hop tool's own completeness bar), so a `get_dependencies` call is commonly truncated by default — check `truncated` before treating a shallow result as the whole dependency tree.
- `search_code` is similarity-ranked, not a resolved graph query — its top hit isn't automatically "the answer" the way a `find_definition` hit is. But once a hit's `qualifiedName`/`kind`/`filePath` plausibly match what the prompt describes, one targeted confirming read (the exact lines, or `get_file_outline`) is enough — check the doc comment/signature there, then stop. Don't keep re-issuing `search_code` with reworded queries hunting for a "better" match, and don't follow a confirmed hit with a broad grep sweep across the repo "just in case" — that's the same wasted re-verification the bullet above warns against for the structural tools, just dressed up as more searching instead of more reading.
- `find_implementations` only returns direct implementors/extenders by default — a class extending a class that implements the anchor interface won't show up in a `hasMore: false` page. For the whole hierarchy, re-call with `transitive: true` (walks the same edges transitively, up to a bounded depth, resumable via `resume_token`).
"#;

/// What [`apply`] actually wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Outcome {
    /// Whether `AGENTS.md` was created or appended to. `false` means the
    /// marker was already present and nothing changed.
    pub agents_md_written: bool,
    /// Whether `CLAUDE.md` was created or given the bridge line. `false`
    /// (with `AgentTarget::Claude` requested) means it already bridged.
    pub claude_md_written: bool,
    /// Whether `GEMINI.md` was created or given the bridge line. `false`
    /// (with `AgentTarget::Gemini` requested) means it already bridged.
    pub gemini_md_written: bool,
}

/// Ensures `project_root/AGENTS.md` contains [`AGENTS_MD_SNIPPET`].
///
/// If the file does not exist, it is created with the snippet wrapped in the
/// `g-mesh:agents-md` marker comments. If it exists but lacks the begin
/// marker, the marker-wrapped block is appended after a blank-line separator,
/// so existing content is never overwritten. If the begin marker is already
/// present, this is a no-op.
///
/// Returns `true` if the file was created or appended to, `false` if it was
/// already set up.
pub fn ensure_agents_md(project_root: &Path) -> Result<bool> {
    let path = project_root.join("AGENTS.md");
    let existing = fs::read_to_string(&path).ok();

    if let Some(contents) = &existing {
        if contents.contains(BEGIN_MARKER) {
            return Ok(false);
        }
    }

    let block = format!("{BEGIN_MARKER}\n{AGENTS_MD_SNIPPET}{END_MARKER}\n");
    let new_contents = match existing {
        None => block,
        Some(mut contents) => {
            if !contents.ends_with('\n') {
                contents.push('\n');
            }
            contents.push('\n');
            contents.push_str(&block);
            contents
        }
    };

    fs::write(&path, new_contents).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

/// Ensures `project_root/<filename>` bridges to `AGENTS.md` via Claude
/// Code's and Gemini CLI's shared `@path` import syntax: a file whose first
/// line is `@AGENTS.md` imports the whole file, so neither tool needs its own
/// copy of the snippet.
///
/// If the file does not exist, it is created with just the bridge line. If
/// it exists and its first line is not already the bridge line, the bridge
/// line is prepended (with a blank-line separator) and the rest of the file
/// is preserved untouched below it. If the first line already is the bridge
/// line, this is a no-op.
///
/// Returns `true` if the file was created or given the bridge line, `false`
/// if it already had it.
pub fn ensure_bridge_file(project_root: &Path, filename: &str) -> Result<bool> {
    let path = project_root.join(filename);
    let existing = fs::read_to_string(&path).ok();

    if let Some(contents) = &existing {
        if contents.lines().next() == Some(BRIDGE_LINE) {
            return Ok(false);
        }
    }

    let new_contents = match existing {
        None => format!("{BRIDGE_LINE}\n"),
        Some(contents) => format!("{BRIDGE_LINE}\n\n{contents}"),
    };

    fs::write(&path, new_contents).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

/// Ensures `project_root/AGENTS.md` contains `rendered_map` wrapped in the
/// `g-mesh:repo-map` marker comments, in place of whatever the block
/// currently holds.
///
/// Three cases, matching the design doc's "Rendered format" / Failure Modes
/// sections and mirroring [`ensure_agents_md`]'s marker-scoped contract:
///
/// - **No `AGENTS.md`.** No-op: returns `Ok(false)` without creating the
///   file. Unlike [`ensure_agents_md`], this function never creates
///   `AGENTS.md` - `g-mesh init --agent` remains the only thing that does,
///   per the design doc's Failure Modes table.
/// - **`AGENTS.md` exists but has no repo-map block yet** (whether or not it
///   has the unrelated routing-snippet block, or any hand-written content).
///   The block is appended after a blank-line separator, exactly like
///   [`ensure_agents_md`]'s append path. Everything already in the file,
///   including the other block, is preserved byte-for-byte above it.
/// - **`AGENTS.md` already has a repo-map block.** Only the span between
///   (and including) the two markers is replaced; content outside that span
///   - hand-written or the other block - is untouched.
///
/// In every case, if the resulting file contents would be byte-identical to
/// what's already on disk, nothing is written and `Ok(false)` is returned;
/// otherwise the file is written and `Ok(true)` is returned. That equality
/// check is what makes repeated calls with an unchanged `rendered_map`
/// idempotent (byte-identical output) even though - unlike
/// [`ensure_agents_md`]'s static snippet - this block's content is expected
/// to change across calls as the index changes.
pub fn ensure_repo_map_block(project_root: &Path, rendered_map: &str) -> Result<bool> {
    let path = project_root.join("AGENTS.md");
    let Some(contents) = fs::read_to_string(&path).ok() else {
        return Ok(false);
    };

    let block = format!(
        "{REPO_MAP_BEGIN_MARKER}\n{}\n{REPO_MAP_END_MARKER}\n",
        rendered_map.trim_end_matches('\n')
    );

    let new_contents = match (contents.find(REPO_MAP_BEGIN_MARKER), contents.find(REPO_MAP_END_MARKER)) {
        (Some(start), Some(end_marker_start)) if end_marker_start > start => {
            let mut end = end_marker_start + REPO_MAP_END_MARKER.len();
            if contents[end..].starts_with('\n') {
                end += 1;
            }
            format!("{}{}{}", &contents[..start], block, &contents[end..])
        }
        _ => {
            let mut new_contents = contents.clone();
            if !new_contents.ends_with('\n') {
                new_contents.push('\n');
            }
            new_contents.push('\n');
            new_contents.push_str(&block);
            new_contents
        }
    };

    if new_contents == contents {
        return Ok(false);
    }

    fs::write(&path, &new_contents).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

/// Ensures every project-instruction file `agents` names exists.
///
/// An empty `agents` slice does nothing and returns immediately - `init`
/// without `--agent` must behave exactly as it always has. Otherwise
/// `AGENTS.md` is ensured once regardless of which specific targets were
/// given, since every bridge file depends on it existing; then a bridge file
/// is ensured for each of `AgentTarget::Claude` / `AgentTarget::Gemini`
/// present in `agents`. `AgentTarget::AgentsMd` needs nothing further beyond
/// the `AGENTS.md` write already done.
pub fn apply(project_root: &Path, agents: &[AgentTarget]) -> Result<Outcome> {
    if agents.is_empty() {
        return Ok(Outcome::default());
    }

    let agents_md_written = ensure_agents_md(project_root)?;
    let mut outcome = Outcome { agents_md_written, ..Outcome::default() };

    for agent in agents {
        match agent {
            AgentTarget::AgentsMd => {}
            AgentTarget::Claude => {
                outcome.claude_md_written = ensure_bridge_file(project_root, "CLAUDE.md")?;
            }
            AgentTarget::Gemini => {
                outcome.gemini_md_written = ensure_bridge_file(project_root, "GEMINI.md")?;
            }
        }
    }

    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        tempfile::tempdir().expect("failed to create a temp project root")
    }

    #[test]
    fn ensure_agents_md_creates_a_marker_wrapped_file_when_absent() {
        let project = project();

        let written = ensure_agents_md(project.path()).unwrap();

        assert!(written);
        let contents = fs::read_to_string(project.path().join("AGENTS.md")).unwrap();
        assert!(contents.contains(BEGIN_MARKER), "{contents}");
        assert!(contents.contains(END_MARKER), "{contents}");
        assert!(contents.contains("Code search (TypeScript/JavaScript projects)"), "{contents}");
    }

    #[test]
    fn ensure_agents_md_is_a_noop_once_the_marker_is_present() {
        let project = project();
        assert!(ensure_agents_md(project.path()).unwrap());

        let written_again = ensure_agents_md(project.path()).unwrap();

        assert!(!written_again, "a second run must not report a write");
        let contents = fs::read_to_string(project.path().join("AGENTS.md")).unwrap();
        assert_eq!(contents.matches(BEGIN_MARKER).count(), 1, "the block must not be duplicated");
    }

    #[test]
    fn ensure_agents_md_appends_after_pre_existing_content_without_touching_it() {
        let project = project();
        let path = project.path().join("AGENTS.md");
        fs::write(&path, "# My project\n\nSome hand-written notes.\n").unwrap();

        let written = ensure_agents_md(project.path()).unwrap();

        assert!(written);
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with("# My project\n\nSome hand-written notes.\n"), "{contents}");
        assert!(contents.contains(BEGIN_MARKER), "{contents}");
    }

    #[test]
    fn ensure_bridge_file_creates_just_the_bridge_line_when_absent() {
        let project = project();

        let written = ensure_bridge_file(project.path(), "CLAUDE.md").unwrap();

        assert!(written);
        let contents = fs::read_to_string(project.path().join("CLAUDE.md")).unwrap();
        assert_eq!(contents, "@AGENTS.md\n");
    }

    #[test]
    fn ensure_bridge_file_is_a_noop_when_already_bridging() {
        let project = project();
        let path = project.path().join("CLAUDE.md");
        fs::write(&path, "@AGENTS.md\n\nSome other instructions.\n").unwrap();

        let written = ensure_bridge_file(project.path(), "CLAUDE.md").unwrap();

        assert!(!written);
        let contents = fs::read_to_string(&path).unwrap();
        assert_eq!(contents, "@AGENTS.md\n\nSome other instructions.\n", "unchanged content is untouched");
    }

    #[test]
    fn ensure_bridge_file_prepends_the_bridge_line_and_preserves_existing_content() {
        let project = project();
        let path = project.path().join("CLAUDE.md");
        fs::write(&path, "# Existing instructions\n\nDo not break the build.\n").unwrap();

        let written = ensure_bridge_file(project.path(), "CLAUDE.md").unwrap();

        assert!(written);
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with("@AGENTS.md\n\n"), "{contents}");
        assert!(contents.contains("# Existing instructions\n\nDo not break the build.\n"), "{contents}");
    }

    #[test]
    fn apply_with_no_targets_does_nothing() {
        let project = project();

        let outcome = apply(project.path(), &[]).unwrap();

        assert_eq!(outcome, Outcome::default());
        assert!(!project.path().join("AGENTS.md").exists());
    }

    #[test]
    fn apply_with_agents_md_only_writes_agents_md_and_no_bridge_files() {
        let project = project();

        let outcome = apply(project.path(), &[AgentTarget::AgentsMd]).unwrap();

        assert!(outcome.agents_md_written);
        assert!(!outcome.claude_md_written);
        assert!(!outcome.gemini_md_written);
        assert!(project.path().join("AGENTS.md").exists());
        assert!(!project.path().join("CLAUDE.md").exists());
        assert!(!project.path().join("GEMINI.md").exists());
    }

    #[test]
    fn apply_with_claude_and_gemini_writes_agents_md_once_plus_both_bridges() {
        let project = project();

        let outcome =
            apply(project.path(), &[AgentTarget::Claude, AgentTarget::Gemini]).unwrap();

        assert!(outcome.agents_md_written);
        assert!(outcome.claude_md_written);
        assert!(outcome.gemini_md_written);
        assert!(project.path().join("AGENTS.md").exists());

        let claude = fs::read_to_string(project.path().join("CLAUDE.md")).unwrap();
        assert!(claude.starts_with("@AGENTS.md"), "{claude}");
        let gemini = fs::read_to_string(project.path().join("GEMINI.md")).unwrap();
        assert!(gemini.starts_with("@AGENTS.md"), "{gemini}");
    }

    #[test]
    fn apply_run_twice_is_fully_idempotent() {
        let project = project();
        apply(project.path(), &[AgentTarget::Claude, AgentTarget::Gemini]).unwrap();

        let outcome =
            apply(project.path(), &[AgentTarget::Claude, AgentTarget::Gemini]).unwrap();

        assert!(!outcome.agents_md_written);
        assert!(!outcome.claude_md_written);
        assert!(!outcome.gemini_md_written);
    }

    #[test]
    fn ensure_repo_map_block_is_a_noop_when_agents_md_does_not_exist() {
        let project = project();

        let written = ensure_repo_map_block(project.path(), "## Repo map (g-mesh, 10 tokens, 1 files indexed)\n").unwrap();

        assert!(!written, "must not create AGENTS.md for the repo map alone");
        assert!(!project.path().join("AGENTS.md").exists());
    }

    #[test]
    fn ensure_repo_map_block_writing_twice_with_unchanged_input_is_byte_identical() {
        let project = project();
        let path = project.path().join("AGENTS.md");
        fs::write(&path, "# My project\n").unwrap();
        let map_text = "## Repo map (g-mesh, 10 tokens, 1 files indexed)\n\nsome disclaimer\n\nsrc/lib.rs\n  pub fn foo()\n";

        let first_written = ensure_repo_map_block(project.path(), map_text).unwrap();
        let after_first = fs::read_to_string(&path).unwrap();
        let second_written = ensure_repo_map_block(project.path(), map_text).unwrap();
        let after_second = fs::read_to_string(&path).unwrap();

        assert!(first_written);
        assert!(!second_written, "unchanged input must not report a write");
        assert_eq!(after_first, after_second, "second write must be byte-identical");
    }

    #[test]
    fn ensure_repo_map_block_leaves_the_routing_snippet_block_untouched() {
        let project = project();
        ensure_agents_md(project.path()).unwrap();
        let before = fs::read_to_string(project.path().join("AGENTS.md")).unwrap();

        ensure_repo_map_block(project.path(), "## Repo map (g-mesh, 10 tokens, 1 files indexed)\n").unwrap();

        let after = fs::read_to_string(project.path().join("AGENTS.md")).unwrap();
        assert!(after.contains(&before), "routing-snippet block must survive byte-for-byte: {after}");
        assert!(after.contains(REPO_MAP_BEGIN_MARKER), "{after}");
        assert!(after.contains(REPO_MAP_END_MARKER), "{after}");
    }

    #[test]
    fn ensure_agents_md_leaves_the_repo_map_block_untouched() {
        let project = project();
        let path = project.path().join("AGENTS.md");
        fs::write(&path, "# My project\n").unwrap();
        ensure_repo_map_block(project.path(), "## Repo map (g-mesh, 10 tokens, 1 files indexed)\n").unwrap();
        let before = fs::read_to_string(&path).unwrap();

        let written = ensure_agents_md(project.path()).unwrap();

        assert!(written);
        let after = fs::read_to_string(&path).unwrap();
        assert!(after.contains(&before), "repo-map block must survive byte-for-byte: {after}");
        assert!(after.contains(BEGIN_MARKER), "{after}");
    }

    #[test]
    fn ensure_repo_map_block_appends_without_disturbing_hand_written_content_when_no_marker_block_present() {
        let project = project();
        let path = project.path().join("AGENTS.md");
        fs::write(&path, "# My project\n\nSome hand-written notes.\n").unwrap();

        let written = ensure_repo_map_block(project.path(), "## Repo map (g-mesh, 10 tokens, 1 files indexed)\n").unwrap();

        assert!(written);
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with("# My project\n\nSome hand-written notes.\n"), "{contents}");
        assert!(contents.contains(REPO_MAP_BEGIN_MARKER), "{contents}");
        assert!(contents.contains(REPO_MAP_END_MARKER), "{contents}");
    }

    #[test]
    fn ensure_repo_map_block_replaces_only_its_own_span_when_content_changes() {
        let project = project();
        let path = project.path().join("AGENTS.md");
        fs::write(&path, "# My project\n\nSome hand-written notes.\n").unwrap();
        ensure_repo_map_block(project.path(), "## Repo map (g-mesh, 10 tokens, 1 files indexed)\n\nold content\n").unwrap();

        let written = ensure_repo_map_block(
            project.path(),
            "## Repo map (g-mesh, 20 tokens, 2 files indexed)\n\nnew content\n",
        )
        .unwrap();

        assert!(written);
        let contents = fs::read_to_string(&path).unwrap();
        assert!(contents.starts_with("# My project\n\nSome hand-written notes.\n"), "{contents}");
        assert!(!contents.contains("old content"), "{contents}");
        assert!(contents.contains("new content"), "{contents}");
        assert_eq!(contents.matches(REPO_MAP_BEGIN_MARKER).count(), 1, "the block must not be duplicated");
    }
}
