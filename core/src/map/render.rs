//! Textual and JSON rendering of a [`select::RepoMap`] - the last stage of
//! the pushed-context repo map pipeline (`rank` -> `select` -> `render`).
//! See docs/architecture/pushed-context-repo-map.md, "Interfaces > Rendered
//! format" for the illustrative sketch this follows structurally, and
//! constraint C3 for why the disclaimer text below is non-negotiable.
//!
//! Two public entry points, one per consumer named in the task:
//!
//! - [`render_text`] - the marker-block body `cli::agent_instructions`
//!   (task #180, sibling) writes into `AGENTS.md`, and what `g-mesh map`
//!   (no `--format json`) prints to stdout.
//! - [`render_json`] / [`to_json_string`] - the structured shape
//!   `g-mesh map --format json` (sibling CLI task) emits. Follows this
//!   codebase's own convention (see `mcp/find_definition.rs`,
//!   `mcp/get_file_outline.rs`): a dedicated `#[derive(Serialize)]` DTO with
//!   `#[serde(rename_all = "camelCase")]`, built from the domain type via
//!   `From`, rather than deriving `Serialize` on `RepoMap`/`SymbolRank`
//!   themselves (which live in `rank`/`select` and stay presentation-free).
//!
//! Neither function knows about the `<!-- g-mesh:repo-map:begin -->` /
//! `:end` markers - those belong to `cli::agent_instructions`, per the
//! design doc's component table ("`map::render` (new) - Formats the
//! selected symbols as the textual map, including the routing footer").
//!
//! # Where "files indexed" comes from
//!
//! The doc's sketch header reads `1024 tokens, 659 files indexed` - 659
//! being C4's *total* project file count, not the (typically much smaller)
//! set of files that made it into the map. `RepoMap` itself carries no such
//! total: it only knows about files that earned at least one ranked symbol
//! (`files.len() + truncated_files`), which can be a strict subset of every
//! file the index actually covers (a file with no cross-file references
//! earns no redistributed rank at all - see `rank::compute`'s module doc -
//! and never becomes a ranking candidate to begin with). Only the caller
//! (which has the open `index.db` connection) can know the real total, so
//! both render functions take it as an explicit `total_files_indexed`
//! parameter rather than guessing at a number `RepoMap` can't supply.

use serde::Serialize;

use crate::map::rank::SymbolRank;
use crate::map::select::{MapFile, RepoMap};

/// The C3 disclaimer. MUST be present, verbatim, in *every* [`render_text`]
/// output - see the module doc and the design doc's constraint C3: the map
/// must never be renderable in a form that could be mistaken for the
/// completeness/resolution guarantees the MCP tools make. Exposed as a
/// `pub const` (rather than inlined) so the disclaimer-presence tests below
/// assert against the same string the renderer actually emits, and so a
/// future caller (e.g. the CLI) can check for it too without duplicating the
/// text.
pub const DISCLAIMER: &str = "This is an orientation aid, not an answer: it lists what is central, not what is complete. \
For exact callers, references, or implementations, query the g-mesh tools \u{2014} their results carry per-call-site \
resolution this list does not.";

/// Renders `map` as the text block described in the design doc's "Rendered
/// format" sketch: a header (token count + `total_files_indexed`), the
/// [`DISCLAIMER`], a per-file signature-level symbol listing (ordered
/// exactly as `map.files`/`file.symbols` already are - both come pre-sorted
/// by rank out of `select::select`), and a footer noting
/// `map.truncated_files` when nonzero.
///
/// Never panics and never omits the disclaimer, including on a default/empty
/// `RepoMap` (see the `disclaimer_survives_an_empty_repo_map` test) - a
/// degenerate map is exactly the case C3 cares about most, since an empty
/// listing with no disclaimer would read as "nothing here" rather than "this
/// view is incomplete by construction."
pub fn render_text(map: &RepoMap, total_files_indexed: usize) -> String {
    let mut out = String::new();

    out.push_str(&format!(
        "## Repo map (g-mesh, {} tokens, {} files indexed)\n\n",
        map.est_tokens, total_files_indexed
    ));
    out.push_str(DISCLAIMER);
    out.push_str("\n\n");

    for file in &map.files {
        out.push_str(&file.path);
        out.push('\n');
        for symbol in &file.symbols {
            out.push_str("  ");
            out.push_str(&symbol_line(symbol));
            out.push('\n');
        }
        out.push('\n');
    }

    if map.truncated_files > 0 {
        out.push_str(&format!("... {} more files omitted (budget)\n", map.truncated_files));
    }

    out
}

/// One symbol's rendered line, sans indent: `name signature` when a
/// signature is available, else the bare `name`. Deliberately the same shape
/// as `select::symbol_line` (private to that module, so not reused
/// directly) - keeping the two in lockstep is what makes `select`'s
/// `est_tokens` a meaningful estimate of *this* function's actual output,
/// per `select`'s own module doc ("a same-order-of-magnitude stand-in for
///... what the design doc's own 'Rendered format' sketch shows").
fn symbol_line(symbol: &SymbolRank) -> String {
    match &symbol.signature {
        Some(sig) => format!("{} {sig}", symbol.name),
        None => symbol.name.clone(),
    }
}

/// A rendered symbol, JSON shape. Mirrors [`SymbolRank`]'s fields; see the
/// module doc for why this is a separate DTO rather than `SymbolRank`
/// deriving `Serialize` itself.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedSymbol {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub signature: Option<String>,
    pub rank: f64,
    pub inbound: u32,
}

impl From<&SymbolRank> for RenderedSymbol {
    fn from(s: &SymbolRank) -> Self {
        Self { id: s.id.clone(), name: s.name.clone(), kind: s.kind.clone(), signature: s.signature.clone(), rank: s.rank, inbound: s.inbound }
    }
}

/// A rendered file entry, JSON shape. Mirrors [`MapFile`].
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedFile {
    pub path: String,
    pub rank: f64,
    pub symbols: Vec<RenderedSymbol>,
}

impl From<&MapFile> for RenderedFile {
    fn from(f: &MapFile) -> Self {
        Self { path: f.path.clone(), rank: f.rank, symbols: f.symbols.iter().map(RenderedSymbol::from).collect() }
    }
}

/// The full JSON rendering of a [`RepoMap`] - what `g-mesh map --format
/// json` (sibling CLI task) emits. Carries the same data as the text
/// rendering (files, symbols, `est_tokens`, `truncated_files`) in structured
/// form, plus `totalFilesIndexed` (see the module doc) and `disclaimer` (the
/// same [`DISCLAIMER`] text `render_text` embeds - included here too since
/// `--format json` output can still end up printed for a human to read, and
/// C3's "must never claim completeness" is a property of the map, not just
/// of one rendering of it).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedMap {
    pub est_tokens: usize,
    pub total_files_indexed: usize,
    pub truncated_files: usize,
    pub generation: u64,
    pub disclaimer: String,
    pub files: Vec<RenderedFile>,
}

/// Builds the JSON-serializable structure for `map`. See [`RenderedMap`].
pub fn render_json(map: &RepoMap, total_files_indexed: usize) -> RenderedMap {
    RenderedMap {
        est_tokens: map.est_tokens,
        total_files_indexed,
        truncated_files: map.truncated_files,
        generation: map.generation,
        disclaimer: DISCLAIMER.to_string(),
        files: map.files.iter().map(RenderedFile::from).collect(),
    }
}

/// Convenience: `render_json` serialized to a pretty-printed string, for
/// `g-mesh map --format json`'s stdout. A CLI that wants the `Value`/DTO
/// directly (e.g. to embed elsewhere) should call [`render_json`] instead
/// and serialize it itself.
pub fn to_json_string(map: &RepoMap, total_files_indexed: usize) -> serde_json::Result<String> {
    serde_json::to_string_pretty(&render_json(map, total_files_indexed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::rank::{FileRank, RankedGraph};
    use crate::map::select;

    fn file_rank(path: &str, rank: f64) -> FileRank {
        FileRank { id: path.to_string(), path: path.to_string(), rank }
    }

    fn symbol(id: &str, name: &str, file_path: &str, rank: f64, signature: Option<&str>) -> SymbolRank {
        SymbolRank {
            id: id.to_string(),
            name: name.to_string(),
            kind: "Function".to_string(),
            file_path: file_path.to_string(),
            signature: signature.map(str::to_string),
            rank,
            inbound: 1,
        }
    }

    /// Two files, both with symbols, one signature-bearing and one not - a
    /// realistic, non-degenerate map to assert the header/body/footer shape
    /// against.
    fn sample_graph() -> RankedGraph {
        RankedGraph {
            files: vec![file_rank("a.ts", 2.0), file_rank("b.ts", 1.0)],
            symbols: vec![
                symbol("a_fn", "mutateElement", "a.ts", 2.0, Some("(element, updates): ElementUpdate")),
                symbol("b_fn", "helper", "b.ts", 1.0, None),
            ],
        }
    }

    #[test]
    fn text_rendering_matches_the_sketch_structure() {
        let graph = sample_graph();
        let map = select::select(&graph, usize::MAX / 2, 3);

        let text = render_text(&map, 659);

        assert!(text.starts_with(&format!("## Repo map (g-mesh, {} tokens, 659 files indexed)", map.est_tokens)));
        assert!(text.contains(DISCLAIMER), "disclaimer must appear verbatim");
        assert!(text.contains("a.ts"));
        assert!(text.contains("mutateElement (element, updates): ElementUpdate"));
        assert!(text.contains("b.ts"));
        assert!(text.contains("helper"), "a symbol with no signature must still render by name");
        // Header/disclaimer must come before the per-file listing.
        let header_pos = text.find("## Repo map").unwrap();
        let disclaimer_pos = text.find(DISCLAIMER).unwrap();
        let file_pos = text.find("a.ts").unwrap();
        assert!(header_pos < disclaimer_pos);
        assert!(disclaimer_pos < file_pos);
    }

    #[test]
    fn footer_reports_truncated_files_only_when_nonzero() {
        let graph = sample_graph();

        let full = select::select(&graph, usize::MAX / 2, 0);
        let full_text = render_text(&full, 659);
        assert!(!full_text.contains("omitted"), "nothing truncated, so no footer line should appear");

        // A budget that fits only the first (higher-ranked) file/symbol.
        let one_symbol_cost_map = select::select(&graph, 1, 0); // forces a tiny cut.
        let tight_text = render_text(&one_symbol_cost_map, 659);
        if one_symbol_cost_map.truncated_files > 0 {
            assert!(tight_text.contains(&format!("{} more files omitted (budget)", one_symbol_cost_map.truncated_files)));
        }
    }

    #[test]
    fn disclaimer_is_present_in_every_text_rendering() {
        // The hard C3 constraint: assert the exact substring is present
        // across a spread of ordinary inputs, not just one happy-path case.
        let graph = sample_graph();
        for budget in [0usize, 1, 10, 1_000, usize::MAX / 2] {
            let map = select::select(&graph, budget, 0);
            let text = render_text(&map, 659);
            assert!(
                text.contains("orientation aid, not an answer"),
                "disclaimer substring missing at budget={budget}: {text:?}"
            );
            assert!(text.contains(DISCLAIMER));
        }
    }

    /// C3's sharpest edge case: an empty `RepoMap` (zero files, zero budget,
    /// or an index with nothing rankable) is exactly where a renderer might
    /// be tempted to short-circuit to "" or skip the disclaimer since
    /// there's "nothing to disclaim about". That would be wrong - an empty
    /// listing is not evidence of an empty repo, and must not be read that
    /// way.
    #[test]
    fn disclaimer_survives_an_empty_repo_map() {
        let empty = RepoMap::default();
        let text = render_text(&empty, 0);

        assert!(text.contains(DISCLAIMER), "disclaimer must survive a completely empty RepoMap");
        assert!(text.contains("0 tokens, 0 files indexed"));
        assert!(!text.contains("omitted"), "truncated_files is 0, so no footer line");
    }

    #[test]
    fn disclaimer_survives_a_default_ranked_graph_through_the_whole_pipeline() {
        // End-to-end through rank's own default -> select -> render, not
        // just a hand-built RepoMap::default() - proves the disclaimer
        // survives the real empty-index path (see rank::tests::empty_index_ranks_nothing),
        // not only a directly-constructed degenerate struct.
        let graph = RankedGraph::default();
        let map = select::select(&graph, 1_000, 0);
        let text = render_text(&map, 0);
        assert!(text.contains(DISCLAIMER));
    }

    #[test]
    fn json_rendering_carries_the_same_data() {
        let graph = sample_graph();
        let map = select::select(&graph, usize::MAX / 2, 5);

        let rendered = render_json(&map, 659);
        assert_eq!(rendered.est_tokens, map.est_tokens);
        assert_eq!(rendered.total_files_indexed, 659);
        assert_eq!(rendered.truncated_files, map.truncated_files);
        assert_eq!(rendered.generation, 5);
        assert!(rendered.disclaimer.contains("orientation aid"));
        assert_eq!(rendered.files.len(), map.files.len());
        assert_eq!(rendered.files[0].path, map.files[0].path);
        assert_eq!(rendered.files[0].symbols[0].name, map.files[0].symbols[0].name);
        assert_eq!(rendered.files[0].symbols[0].signature, map.files[0].symbols[0].signature);
    }

    #[test]
    fn json_string_round_trips_through_serde_json() {
        let graph = sample_graph();
        let map = select::select(&graph, usize::MAX / 2, 0);

        let json = to_json_string(&map, 659).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(value["estTokens"], map.est_tokens);
        assert_eq!(value["totalFilesIndexed"], 659);
        assert_eq!(value["truncatedFiles"], map.truncated_files);
        assert!(value["disclaimer"].as_str().unwrap().contains("orientation aid"));
        assert!(value["files"].as_array().unwrap().len() == map.files.len());
    }

    #[test]
    fn json_rendering_on_an_empty_map_is_still_well_formed() {
        let empty = RepoMap::default();
        let json = to_json_string(&empty, 0).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();

        assert_eq!(value["files"].as_array().unwrap().len(), 0);
        assert_eq!(value["estTokens"], 0);
        assert!(value["disclaimer"].as_str().unwrap().contains("orientation aid"));
    }
}
