//! Token-budgeted selection over [`rank::compute`]'s output - see
//! docs/architecture/pushed-context-repo-map.md's "Data Model" and "Budget"
//! sections (the latter describes Aider's binary-search-to-budget approach
//! as precedent, not a spec to copy exactly). Pure, in-memory: no I/O, no DB
//! access - `rank::compute` already did the one read transaction this
//! pipeline needs, and [`select`] only ever reads its output.
//!
//! # Budget search
//!
//! Mirrors Aider's own strategy (`aider/repomap.py`): binary search on how
//! many top-ranked symbols to include, checked against an *estimated* token
//! count rather than an exact one - the design doc cites Aider's own
//! `ok_err = 0.15` tolerance as precedent for accepting some estimation
//! error, not a number this has to hit exactly. `rank::compute`'s
//! `RankedGraph::symbols` are already sorted rank-descending (id ascending
//! on ties - see its own doc comment), so "top-k" is simply `symbols[..k]`;
//! no re-sorting happens here.
//!
//! Unlike Aider, the final grouping does not follow symbol-rank order. The
//! design doc requires `RepoMap::files` ordered by descending *file* rank
//! (`RankedGraph::files`, not re-derived from whichever symbols happened to
//! get picked), so the algorithm is: binary-search the top-k symbol cut
//! first, group the surviving symbols by file, then order those files by
//! `FileRank::rank` (also already sorted, so this is a filter, not a sort).
//!
//! # Token estimation
//!
//! No existing chars->tokens estimator was found in this codebase to reuse.
//! The closest hit, `graph::pagination::{MAX_RESPONSE_BYTES,
//! longest_prefix_fitting}`, binary-searches a *byte* budget against
//! serialized JSON for MCP transport limits - a real precedent for "binary
//! search the longest prefix that fits a budget" (the shape [`select`]
//! reuses below), but not a token estimator: it never converts to a
//! model-visible token count. Every other `token` hit under `core/src` is an
//! unrelated resume/pagination token (`graph::resume_token`,
//! `find_implementations`/`get_dependencies`'s `continued(token)`). So
//! [`estimate_tokens`] is a new, simple chars/4 heuristic - consistent with
//! the design doc's own "a simple chars/4 or similar heuristic is fine"
//! suggestion, and in the same spirit as Aider's own sampled/extrapolated
//! token counting (it doesn't tokenize exactly either).
//!
//! It deliberately does not try to match `map::render`'s eventual output
//! byte-for-byte - that module doesn't exist yet (task #179). It only needs
//! to be a same-order-of-magnitude stand-in for "one file-path header line,
//! plus one `name signature` line per symbol", which is what the design
//! doc's own "Rendered format" sketch shows.

use std::collections::{HashMap, HashSet};

use crate::map::rank::{FileRank, RankedGraph, SymbolRank};

/// Characters per token, for [`estimate_tokens`]. A rough, widely-used
/// ballpark for English/code text (not calibrated per-model) - see the
/// module doc for why nothing more precise was reused or attempted.
const CHARS_PER_TOKEN: usize = 4;

/// Rough token count of `text`, rounding up so a non-empty string never
/// estimates to zero tokens (which would let the budget search treat it as
/// free).
fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(CHARS_PER_TOKEN)
}

/// One file in a [`RepoMap`]: its path, its own file-level rank (carried
/// through from [`FileRank`] so a caller/renderer doesn't have to re-look it
/// up), and the symbols from it that made the budget cut.
///
/// `symbols` is ordered by rank descending - a stable subsequence of
/// `RankedGraph::symbols` (itself rank-descending), so this falls out of the
/// selection algorithm rather than needing its own sort.
#[derive(Debug, Clone, PartialEq)]
pub struct MapFile {
    pub path: String,
    pub rank: f64,
    pub symbols: Vec<SymbolRank>,
}

/// What [`select`] returns: a budget-respecting, file-grouped selection over
/// a [`RankedGraph`] - see the design doc's Data Model.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RepoMap {
    /// Ordered by descending file rank (`FileRank::rank`).
    pub files: Vec<MapFile>,
    /// Estimated rendered token count of `files`'s contents - see the
    /// module doc on why this is an estimate, not an exact count.
    pub est_tokens: usize,
    /// Files that had at least one ranked symbol (i.e. were real
    /// candidates) but got none of them included because the budget ran
    /// out first. Never counts a file with zero ranked symbols to begin
    /// with - such a file was never a candidate for the map regardless of
    /// budget size.
    pub truncated_files: usize,
    /// The index write generation this selection was built from - see the
    /// design doc's Data Model comment on `RepoMap::generation`. `select`
    /// has no way to derive this itself: `RankedGraph` carries no such
    /// field (nothing in `storage::schema` tracks a write-generation
    /// counter today - the closest concept, `daemon::registry`'s
    /// generation string, names the *extractor/plugin build* an index was
    /// produced by, not "which write this snapshot reflects"), so it is
    /// simply threaded through from the caller. Passing `0` is a
    /// reasonable placeholder until a real counter exists - see this
    /// module's own tests and the task report for detail.
    pub generation: u64,
}

/// Selects a [`RepoMap`] from `graph` that fits within `budget_tokens`
/// (estimated - see the module doc), grouped by file and ordered by
/// descending file rank. `generation` is passed straight through into the
/// result; see [`RepoMap::generation`].
///
/// Symbols are chosen highest-rank-first (top-k prefix of
/// `graph.symbols`), via a binary search on `k` against
/// [`estimate_tokens`] - see the module doc's "Budget search". A `budget_tokens`
/// of `0` (or a `graph` with no ranked symbols at all) yields an empty
/// selection; every file that had at least one ranked symbol still counts
/// toward `truncated_files` in that case, since those files *did* rank in,
/// they just had no budget left.
pub fn select(graph: &RankedGraph, budget_tokens: usize, generation: u64) -> RepoMap {
    // Every file that has at least one ranked symbol - the universe of
    // "files that ranked in" `truncated_files` is measured against. A file
    // with zero symbols never earned any rank redistribution (see
    // `rank::compute`'s module doc) and was never going to appear in a
    // symbol-grouped map regardless of budget, so it's excluded from this
    // count entirely rather than always counting as "truncated".
    let mut candidate_paths: HashSet<&str> = HashSet::new();
    for s in &graph.symbols {
        candidate_paths.insert(s.file_path.as_str());
    }
    // `graph.files` is already rank-descending, path-ascending on ties (see
    // `FileRank`'s own doc comment) - filtering it preserves that order
    // rather than re-deriving it.
    let candidate_files: Vec<&FileRank> =
        graph.files.iter().filter(|f| candidate_paths.contains(f.path.as_str())).collect();

    let k = max_prefix_within_budget(&graph.symbols, budget_tokens);
    let selected = &graph.symbols[..k];
    let est_tokens = estimated_cost(selected);

    // Group the selected symbols by file, preserving each group's
    // rank-descending order (a stable subsequence of an already-sorted
    // slice stays sorted).
    let mut by_file: HashMap<&str, Vec<SymbolRank>> = HashMap::new();
    for s in selected {
        by_file.entry(s.file_path.as_str()).or_default().push(s.clone());
    }

    let mut files: Vec<MapFile> = Vec::new();
    for f in &candidate_files {
        if let Some(symbols) = by_file.remove(f.path.as_str()) {
            files.push(MapFile { path: f.path.clone(), rank: f.rank, symbols });
        }
    }

    let truncated_files = candidate_files.len() - files.len();

    RepoMap { files, est_tokens, truncated_files, generation }
}

/// Largest `k` such that `estimated_cost(&symbols[..k]) <= budget`, found by
/// binary search rather than a linear scan (the same shape as
/// `graph::pagination::longest_prefix_fitting`, adapted from a byte budget
/// on serialized JSON to a token estimate on rendered text). Cost is
/// monotonically non-decreasing in `k` (every extra symbol adds at least
/// its own tokens, and file headers are only ever added once), so the
/// search is valid; `k = 0` always satisfies the budget (cost 0), which is
/// what makes `budget_tokens = 0` and an empty `symbols` fall out of the
/// same code path as every other case rather than needing a special case.
fn max_prefix_within_budget(symbols: &[SymbolRank], budget: usize) -> usize {
    if symbols.is_empty() || estimated_cost(symbols) <= budget {
        return symbols.len();
    }

    let mut lo = 0usize; // estimated_cost(&symbols[..0]) == 0 <= budget, always.
    let mut hi = symbols.len(); // known to exceed budget, from the check above.
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if estimated_cost(&symbols[..mid]) <= budget {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

/// Estimated render cost of `symbols`: one file-path-header line per
/// distinct file among them, plus one `name signature` line per symbol -
/// see the module doc on why this doesn't try to match `map::render`'s
/// eventual exact output.
fn estimated_cost(symbols: &[SymbolRank]) -> usize {
    let mut seen_files: HashSet<&str> = HashSet::new();
    let mut total = 0usize;
    for s in symbols {
        if seen_files.insert(s.file_path.as_str()) {
            total += estimate_tokens(&s.file_path);
        }
        total += estimate_tokens(&symbol_line(s));
    }
    total
}

/// The text whose estimated token cost stands in for one symbol's rendered
/// line - see [`estimated_cost`].
fn symbol_line(symbol: &SymbolRank) -> String {
    match &symbol.signature {
        Some(sig) => format!("{} {sig}", symbol.name),
        None => symbol.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_rank(path: &str, rank: f64) -> FileRank {
        FileRank { id: path.to_string(), path: path.to_string(), rank }
    }

    fn symbol(id: &str, name: &str, file_path: &str, rank: f64, signature: &str) -> SymbolRank {
        SymbolRank {
            id: id.to_string(),
            name: name.to_string(),
            kind: "Function".to_string(),
            file_path: file_path.to_string(),
            signature: Some(signature.to_string()),
            rank,
            inbound: 1,
        }
    }

    /// Three files, three symbols, ranked A > B > C on both the file and
    /// symbol axes (kept aligned deliberately in this fixture; a separate
    /// test below exercises the case where the two axes disagree).
    fn three_file_graph() -> RankedGraph {
        RankedGraph {
            files: vec![file_rank("a.ts", 3.0), file_rank("b.ts", 2.0), file_rank("c.ts", 1.0)],
            symbols: vec![
                symbol("a_fn", "aFn", "a.ts", 3.0, "(): void"),
                symbol("b_fn", "bFn", "b.ts", 2.0, "(): void"),
                symbol("c_fn", "cFn", "c.ts", 1.0, "(): void"),
            ],
        }
    }

    #[test]
    fn budget_zero_yields_an_empty_selection_with_every_ranked_file_counted_truncated() {
        let graph = three_file_graph();
        let map = select(&graph, 0, 7);

        assert!(map.files.is_empty(), "no budget means no file can make the cut");
        assert_eq!(map.est_tokens, 0);
        assert_eq!(map.truncated_files, 3, "all three files ranked in but had no budget left");
        assert_eq!(map.generation, 7, "generation is threaded through unchanged");
    }

    #[test]
    fn budget_zero_does_not_count_files_with_no_ranked_symbols_as_truncated() {
        // A file that earned a `FileRank` (e.g. because some *unresolved*
        // or intra-file-only edge touched it - see rank::compute's own
        // tests) but redistributed no symbol rank at all was never a
        // candidate for the symbol-grouped map, at any budget.
        let mut graph = three_file_graph();
        graph.files.push(file_rank("unreferenced.ts", 0.1));

        let map = select(&graph, 0, 0);
        assert_eq!(map.truncated_files, 3, "the file with zero symbols must not inflate the count");
    }

    #[test]
    fn a_budget_covering_the_whole_map_includes_everything_with_nothing_truncated() {
        let graph = three_file_graph();
        let huge_budget = usize::MAX / 2;
        let map = select(&graph, huge_budget, 1);

        assert_eq!(map.files.len(), 3);
        assert_eq!(map.truncated_files, 0);
        assert!(map.est_tokens <= huge_budget, "est_tokens must respect the budget");
        assert_eq!(
            map.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["a.ts", "b.ts", "c.ts"],
            "files must be ordered by descending file rank"
        );
    }

    #[test]
    fn a_mid_size_budget_forces_partial_inclusion_and_respects_the_budget() {
        let graph = three_file_graph();

        // Discover the real cut points from the estimator itself, so this
        // test doesn't hardcode a token count that silently drifts if the
        // heuristic's constant ever changes.
        let one_symbol_cost = estimated_cost(&graph.symbols[..1]);
        let two_symbol_cost = estimated_cost(&graph.symbols[..2]);
        assert!(two_symbol_cost > one_symbol_cost, "adding a symbol from a new file must cost more");

        let budget = two_symbol_cost; // fits exactly the top 2 symbols/files, not the third.
        let map = select(&graph, budget, 0);

        assert!(map.est_tokens <= budget, "est_tokens must be at or under the budget");
        assert_eq!(
            map.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["a.ts", "b.ts"],
            "only the two highest-ranked files/symbols should fit"
        );
        assert_eq!(map.truncated_files, 1, "c.ts ranked in but had no budget left");
    }

    #[test]
    fn files_are_ordered_by_file_rank_even_when_that_disagrees_with_symbol_rank() {
        // z.ts has the single highest-ranked symbol, but a.ts has the
        // highest *file* rank - exercising the design doc's explicit
        // requirement that `RepoMap::files` follows `FileRank`, not the
        // order symbols happened to be picked in.
        let graph = RankedGraph {
            files: vec![file_rank("a.ts", 10.0), file_rank("z.ts", 1.0)],
            symbols: vec![
                symbol("z_fn", "zFn", "z.ts", 5.0, "(): void"),
                symbol("a_fn", "aFn", "a.ts", 1.0, "(): void"),
            ],
        };

        let map = select(&graph, usize::MAX / 2, 0);

        assert_eq!(
            map.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            vec!["a.ts", "z.ts"],
            "file order must follow descending file rank, not symbol pick order"
        );
    }

    #[test]
    fn symbols_within_a_file_are_ordered_by_symbol_rank_descending() {
        let graph = RankedGraph {
            files: vec![file_rank("a.ts", 1.0)],
            symbols: vec![
                symbol("hi", "highRank", "a.ts", 9.0, "(): void"),
                symbol("lo", "lowRank", "a.ts", 1.0, "(): void"),
            ],
        };

        let map = select(&graph, usize::MAX / 2, 0);
        let file = &map.files[0];
        assert_eq!(
            file.symbols.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec!["hi", "lo"],
            "higher-ranked symbol must come first within its file"
        );
    }

    #[test]
    fn an_empty_ranked_graph_yields_an_empty_map_regardless_of_budget() {
        let graph = RankedGraph::default();
        let map = select(&graph, 1_000, 42);

        assert!(map.files.is_empty());
        assert_eq!(map.est_tokens, 0);
        assert_eq!(map.truncated_files, 0);
        assert_eq!(map.generation, 42);
    }

    #[test]
    fn estimate_tokens_rounds_up_so_short_non_empty_text_never_estimates_to_zero() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1, "a single char must not round down to zero tokens");
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
    }
}
