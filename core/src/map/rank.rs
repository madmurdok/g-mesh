//! PageRank over the resolved edge graph - the ranking substrate for the
//! pushed repo map (docs/architecture/pushed-context-repo-map.md, "Ranking,
//! concretely" and constraint C2).
//!
//! [`compute`] is a pure function of the DB: one read transaction, no other
//! I/O, no mutation, no new external dependency (the power iteration below
//! is the doc's own ~50-line estimate - small enough that pulling in a graph
//! crate for it would cost more than it saves). It must stay that way -
//! `map::select`/`map::render` (sibling, not-yet-built modules) are what
//! turn this into something written to disk, and the whole point of keeping
//! the map prefix-stable (C2) is that regeneration only ever happens on a
//! source-change debounce, never on a request path.
//!
//! # Graph construction
//!
//! Nodes are files (`nodes.filePath`). An edge contributes to the graph only
//! when `resolved = 1` and `kind` is one of `CALLS`, `REFERENCES`, `IMPORTS`
//! - `DEFINES`/`EXPORTS` are structural facts about what a file contains,
//! not a dependency signal, and an unresolved edge is exactly the kind of
//! unconfirmed guess this design exists to avoid importing (see the design
//! doc's "Why not embeddings" for the same argument applied to a different
//! substrate). An edge whose source and target share a file is dropped
//! before it reaches the graph at all: rank is meant to flow *between*
//! files, and counting a file's own internal call graph would reward files
//! with a lot of internal plumbing rather than files the rest of the repo
//! actually depends on.
//!
//! # Weights
//!
//! Mirrors Aider's shape (`aider/repomap.py`) with every heuristic that only
//! existed to paper over unresolved string-matched identifiers dropped, per
//! the design doc's weight table:
//!
//! - Base weight 1.0.
//! - Repeated edges between the same referencing file and the same target
//!   symbol are collapsed into one weight, damped as `sqrt(count)` rather
//!   than counted linearly - Aider's `num_refs = math.sqrt(num_refs)`,
//!   adapted from its per-identifier tally to g-mesh's actual per-call-site
//!   edges.
//! - A target with `exported = 1` is boosted (`EXPORTED_BOOST`) - g-mesh's
//!   exact replacement for Aider's "long camel/snake identifier" proxy for
//!   "this is probably a real API symbol": g-mesh knows this exactly instead
//!   of guessing it from name shape.
//! - A target whose name is `_`-prefixed is penalised (`UNDERSCORE_PENALTY`)
//!   - same intent and magnitude as Aider's `mul *= 0.1`, driven by the
//!     same name check rather than reimplemented as string matching against
//!     the edge instead of the symbol.
//!
//! Deliberately absent: Aider's chat-mentioned-identifier (`×10`) and
//! chat-file (`×50`) multipliers, and its ">5 defining files" collision
//! damper. The first two need a per-turn query this ranking must never see
//! (C2); the third exists only to blunt Aider's name-collision graph, which
//! g-mesh's per-call-site resolution doesn't have.
//!
//! # PageRank and redistribution
//!
//! Standard power-iteration PageRank (damping 0.85, dangling mass
//! redistributed uniformly - the same behaviour `networkx.pagerank` falls
//! back to with no personalization vector, which this ranking never
//! supplies, again per C2) over the file-level weighted digraph.
//!
//! File rank is then redistributed onto individual symbols: for every
//! qualifying edge from file `F`, the destination symbol receives
//! `rank(F) * edge_weight / total_outgoing_weight(F)` - Aider's own
//! `data["rank"] = src_rank * data["weight"] / total_weight`, accumulated
//! per destination. The one real adaptation is *what* gets credited: Aider
//! only has `(file, identifier)` pairs to redistribute onto, because its
//! graph is string-matched; g-mesh's edges already resolve to one exact
//! destination node, so credit lands on that node directly rather than on
//! every same-named candidate in the target file.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result};
use rusqlite::Connection;

/// Edge kinds that carry dependency signal for ranking. `DEFINES`/`EXPORTS`
/// are excluded on purpose - see the module doc.
const RANKED_EDGE_KINDS: [&str; 3] = ["CALLS", "REFERENCES", "IMPORTS"];

/// Standard PageRank damping factor: the probability a random walk follows
/// an edge rather than teleporting. `networkx.pagerank`'s own default, which
/// is what Aider leaves it at.
const DAMPING: f64 = 0.85;
/// Generous upper bound - the graph this runs on (thousands of files, tens
/// of thousands of edges, per C4) converges to [`CONVERGENCE_TOLERANCE`]
/// long before this many iterations on any real project.
const MAX_ITERATIONS: u32 = 100;
/// Converged once one iteration's total (L1) rank change drops below this.
/// Tight enough that redistributed symbol ranks are stable to well beyond
/// any precision the map's rendering will ever show.
const CONVERGENCE_TOLERANCE: f64 = 1e-10;

/// Multiplier for an edge whose target is `exported = 1` - see the module
/// doc. Same magnitude as the Aider heuristic it replaces.
const EXPORTED_BOOST: f64 = 10.0;
/// Multiplier for an edge whose target's name is `_`-prefixed - mirrors
/// Aider's `mul *= 0.1` for the same identifiers, same magnitude.
const UNDERSCORE_PENALTY: f64 = 0.1;

/// A file node in the ranking graph. `id` is the underlying `File` node's
/// own id when one exists in `nodes` (true for every real project, per C4);
/// falls back to `path` itself so a fixture or partial index missing a
/// `File` row still ranks instead of losing the file silently.
#[derive(Debug, Clone, PartialEq)]
pub struct FileRank {
    pub id: String,
    pub path: String,
    pub rank: f64,
}

/// One symbol that received rank through an incoming resolved edge.
/// `inbound` is the count of *distinct referencing files* - kept separate
/// from `rank` deliberately, as a tie-break signal only (see the doc's Data
/// Model comment): the file-spread of who references a symbol is a useful
/// secondary sort key, but the primary ranking is `rank` itself, which
/// already accounts for how important each referencer is, not just how many
/// there are.
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolRank {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file_path: String,
    pub signature: Option<String>,
    pub rank: f64,
    pub inbound: u32,
}

/// The full ranked graph `map::select` builds a budgeted map from. Nothing
/// here is persisted - see the module doc.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RankedGraph {
    /// Ordered by rank descending, path ascending on ties.
    pub files: Vec<FileRank>,
    /// Ordered by rank descending, id ascending on ties.
    pub symbols: Vec<SymbolRank>,
}

/// A `nodes` row, projected down to what ranking needs.
struct NodeMeta {
    file_path: String,
    exported: bool,
    name: String,
    kind: String,
    signature: Option<String>,
}

/// Builds the file-level weighted digraph from `storage`'s `edges` table and
/// ranks it - see the module doc for the graph/weight/redistribution rules.
/// Pure function of `conn`: reads inside one transaction, never writes.
///
/// Runs in milliseconds against an index the scale of C4 (~660 files, ~27k
/// edges) - the whole pipeline is a handful of linear scans over rows
/// already pulled into memory, plus power iteration over a file-count-sized
/// vector.
pub fn compute(conn: &Connection) -> Result<RankedGraph> {
    let tx = conn.unchecked_transaction().context("failed to start read transaction")?;

    let nodes = load_nodes(&tx)?;
    let edge_rows = load_ranked_edges(&tx)?;
    // Read-only; nothing to commit. Left to roll back on drop rather than
    // calling `commit()`, so this stays honest about never writing.

    // File node ids by path, for `FileRank::id` - see its own doc comment.
    let mut file_id_by_path: HashMap<String, String> = HashMap::new();
    for (id, meta) in &nodes {
        if meta.kind == "File" {
            file_id_by_path.insert(meta.file_path.clone(), id.clone());
        }
    }

    // Group qualifying edges by (referencing file, destination symbol) - the
    // unit both the sqrt-of-count damping and the exported/underscore
    // weight adjustments apply to. A `BTreeMap` here (and everywhere else an
    // accumulation feeds a float sum below) rather than a `HashMap`: sums
    // over an unordered iteration are not guaranteed to associate the same
    // way twice, and this pipeline has to be reproducible run to run
    // regardless of hash-seed - see the determinism test.
    let mut group_counts: BTreeMap<(String, String), u32> = BTreeMap::new();
    for (from_id, to_id) in &edge_rows {
        let (Some(from_meta), Some(to_meta)) = (nodes.get(from_id), nodes.get(to_id)) else {
            // A dangling id shouldn't happen against a consistent index, but
            // the read is defensive rather than panicking on one.
            continue;
        };
        if from_meta.file_path == to_meta.file_path {
            // Intra-file edges never reach the ranking graph - see the
            // module doc.
            continue;
        }
        *group_counts.entry((from_meta.file_path.clone(), to_id.clone())).or_insert(0) += 1;
    }

    // (referencing file, destination symbol) -> damped, weighted edge
    // weight.
    let mut symbol_edge_weight: BTreeMap<(String, String), f64> = BTreeMap::new();
    for ((from_file, to_id), count) in &group_counts {
        let to_meta = &nodes[to_id];
        let weight = edge_weight(*count, to_meta.exported, &to_meta.name);
        symbol_edge_weight.insert((from_file.clone(), to_id.clone()), weight);
    }

    // File universe: every `File` node's path, plus (defensively) any path
    // a ranked edge touches but that has no `File` row of its own.
    let mut file_paths: Vec<String> = file_id_by_path.keys().cloned().collect();
    let mut file_set: HashSet<String> = file_paths.iter().cloned().collect();
    for (from_file, to_id) in symbol_edge_weight.keys() {
        if file_set.insert(from_file.clone()) {
            file_paths.push(from_file.clone());
        }
        let to_file = &nodes[to_id].file_path;
        if file_set.insert(to_file.clone()) {
            file_paths.push(to_file.clone());
        }
    }
    file_paths.sort();
    let index_of: HashMap<&str, usize> =
        file_paths.iter().enumerate().map(|(i, p)| (p.as_str(), i)).collect();
    let n = file_paths.len();

    // Aggregate symbol-level weights up to file-level edges for PageRank,
    // while keeping the per-symbol breakdown for the redistribution step.
    let mut file_edge_weight: BTreeMap<(usize, usize), f64> = BTreeMap::new();
    let mut file_to_symbol_weight: Vec<(usize, String, f64)> = Vec::new();
    for ((from_file, to_id), weight) in &symbol_edge_weight {
        let from_idx = index_of[from_file.as_str()];
        let to_file = &nodes[to_id].file_path;
        let to_idx = index_of[to_file.as_str()];
        *file_edge_weight.entry((from_idx, to_idx)).or_insert(0.0) += weight;
        file_to_symbol_weight.push((from_idx, to_id.clone(), *weight));
    }

    let mut outgoing: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    let mut out_weight = vec![0.0; n];
    for (&(from_idx, to_idx), &weight) in &file_edge_weight {
        outgoing[from_idx].push((to_idx, weight));
        out_weight[from_idx] += weight;
    }

    let ranks = pagerank(n, &outgoing, &out_weight);

    let mut files: Vec<FileRank> = file_paths
        .iter()
        .enumerate()
        .map(|(i, path)| FileRank {
            id: file_id_by_path.get(path).cloned().unwrap_or_else(|| path.clone()),
            path: path.clone(),
            rank: ranks[i],
        })
        .collect();
    files.sort_by(|a, b| b.rank.total_cmp(&a.rank).then_with(|| a.path.cmp(&b.path)));

    // Redistribute each referencing file's rank onto the symbols its edges
    // point at - see the module doc.
    let mut symbol_rank: BTreeMap<String, f64> = BTreeMap::new();
    let mut symbol_inbound_files: HashMap<String, HashSet<usize>> = HashMap::new();
    for (from_idx, to_id, weight) in &file_to_symbol_weight {
        let total = out_weight[*from_idx];
        if total <= 0.0 {
            continue;
        }
        let credit = ranks[*from_idx] * weight / total;
        *symbol_rank.entry(to_id.clone()).or_insert(0.0) += credit;
        symbol_inbound_files.entry(to_id.clone()).or_default().insert(*from_idx);
    }

    let mut symbols: Vec<SymbolRank> = symbol_rank
        .into_iter()
        .map(|(id, rank)| {
            let meta = &nodes[&id];
            let inbound = symbol_inbound_files.get(&id).map(|s| s.len() as u32).unwrap_or(0);
            SymbolRank {
                name: meta.name.clone(),
                kind: meta.kind.clone(),
                file_path: meta.file_path.clone(),
                signature: meta.signature.clone(),
                rank,
                inbound,
                id,
            }
        })
        .collect();
    symbols.sort_by(|a, b| b.rank.total_cmp(&a.rank).then_with(|| a.id.cmp(&b.id)));

    Ok(RankedGraph { files, symbols })
}

fn load_nodes(tx: &rusqlite::Transaction) -> Result<HashMap<String, NodeMeta>> {
    let mut stmt = tx
        .prepare("SELECT id, filePath, exported, name, kind, signature FROM nodes")
        .context("failed to prepare node scan")?;
    let rows = stmt
        .query_map([], |row| {
            let id: String = row.get(0)?;
            Ok((
                id,
                NodeMeta {
                    file_path: row.get(1)?,
                    exported: row.get::<_, i64>(2)? != 0,
                    name: row.get(3)?,
                    kind: row.get(4)?,
                    signature: row.get(5)?,
                },
            ))
        })
        .context("failed to scan nodes")?;

    let mut nodes = HashMap::new();
    for row in rows {
        let (id, meta) = row.context("failed to read a node row")?;
        nodes.insert(id, meta);
    }
    Ok(nodes)
}

/// `(fromId, toId)` for every edge that qualifies for the ranking graph on
/// `resolved`/`kind` alone - the same-file check happens after, once each
/// id has been looked up in `nodes` (see [`compute`]).
fn load_ranked_edges(tx: &rusqlite::Transaction) -> Result<Vec<(String, String)>> {
    let placeholders = RANKED_EDGE_KINDS.iter().map(|_| "?").collect::<Vec<_>>().join(", ");
    let sql = format!("SELECT fromId, toId FROM edges WHERE resolved = 1 AND kind IN ({placeholders})");
    let mut stmt = tx.prepare(&sql).context("failed to prepare edge scan")?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(RANKED_EDGE_KINDS.iter().copied()), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .context("failed to scan edges")?;

    let mut edges = Vec::new();
    for row in rows {
        edges.push(row.context("failed to read an edge row")?);
    }
    Ok(edges)
}

/// The weight one (referencing file, destination symbol) group contributes
/// to the graph: `sqrt(count)`, damping repeated references the way linear
/// counting would over-reward a single hot call site, times the
/// exported/underscore multiplier on the destination symbol. See the module
/// doc for why each factor is there.
fn edge_weight(count: u32, exported: bool, name: &str) -> f64 {
    let num_refs = (count as f64).sqrt();
    let mut mul = 1.0;
    if exported {
        mul *= EXPORTED_BOOST;
    }
    if name.starts_with('_') {
        mul *= UNDERSCORE_PENALTY;
    }
    num_refs * mul
}

/// Power-iteration PageRank over a weighted digraph of `n` nodes.
/// `outgoing[i]` is node `i`'s raw (unnormalized) out-edges as `(j, weight)`
/// pairs; `out_weight[i]` is their sum (0.0 for a dangling node). Dangling
/// mass is redistributed uniformly across every node each iteration - the
/// same fallback `networkx.pagerank` uses with no personalization vector,
/// which this ranking never supplies (C2: no per-turn signal).
fn pagerank(n: usize, outgoing: &[Vec<(usize, f64)>], out_weight: &[f64]) -> Vec<f64> {
    if n == 0 {
        return Vec::new();
    }

    // Invert to incoming edges once, as normalized transition probabilities,
    // so each iteration is a single pass over real edges rather than a scan
    // of every node's out-list per destination.
    let mut incoming: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    for (src, edges) in outgoing.iter().enumerate() {
        let total = out_weight[src];
        if total <= 0.0 {
            continue;
        }
        for &(dst, weight) in edges {
            incoming[dst].push((src, weight / total));
        }
    }
    let dangling: Vec<usize> = (0..n).filter(|&i| out_weight[i] <= 0.0).collect();

    let n_f64 = n as f64;
    let teleport = (1.0 - DAMPING) / n_f64;
    let mut rank = vec![1.0 / n_f64; n];

    for _ in 0..MAX_ITERATIONS {
        let dangling_mass: f64 = dangling.iter().map(|&i| rank[i]).sum();
        let dangling_share = DAMPING * dangling_mass / n_f64;

        let mut next = vec![0.0; n];
        for (v, next_v) in next.iter_mut().enumerate() {
            let inbound: f64 = incoming[v].iter().map(|&(u, prob)| rank[u] * prob).sum();
            *next_v = teleport + dangling_share + DAMPING * inbound;
        }

        let delta: f64 = next.iter().zip(rank.iter()).map(|(a, b)| (a - b).abs()).sum();
        rank = next;
        if delta < CONVERGENCE_TOLERANCE {
            break;
        }
    }

    rank
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::schema;
    use crate::storage::write::{self, Diff, EdgeRecord, NodeRecord};

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        schema::apply(&conn).unwrap();
        conn
    }

    fn file_node(id: &str, path: &str) -> NodeRecord {
        NodeRecord::new(id, "File", path, path, path, "typescript")
    }

    fn symbol_node(id: &str, name: &str, path: &str, exported: bool) -> NodeRecord {
        let mut n = NodeRecord::new(id, "Function", name, format!("{path}::{name}"), path, "typescript");
        n.exported = exported;
        n.signature = Some(format!("{name}(): void"));
        n
    }

    fn call_edge(id: &str, from: &str, to: &str, resolved: bool) -> EdgeRecord {
        EdgeRecord::new(id, from, to, "CALLS", "ts-compiler", resolved)
    }

    fn write_diff(conn: &mut Connection, nodes: Vec<NodeRecord>, edges: Vec<EdgeRecord>) {
        write::apply_diff(conn, &Diff { upsert_nodes: nodes, upsert_edges: edges, ..Default::default() }).unwrap();
    }

    /// A two-file graph, A -> B, with `refs` separate CALLS edges from a
    /// symbol in A to a single symbol `b_fn` in B - enough to exercise
    /// ranking end to end, and to vary `refs` for the damping test.
    fn two_file_graph(conn: &mut Connection, refs: u32, b_exported: bool, b_name: &str) {
        write_diff(
            conn,
            vec![
                file_node("fileA", "a.ts"),
                file_node("fileB", "b.ts"),
                symbol_node("a_fn", "a_fn", "a.ts", true),
                symbol_node("b_fn", b_name, "b.ts", b_exported),
            ],
            (0..refs).map(|i| call_edge(&format!("e{i}"), "a_fn", "b_fn", true)).collect(),
        );
    }

    #[test]
    fn excludes_unresolved_and_non_dependency_edges() {
        let mut baseline = setup();
        two_file_graph(&mut baseline, 1, true, "b_fn");
        let baseline_result = compute(&baseline).unwrap();

        let mut polluted = setup();
        two_file_graph(&mut polluted, 1, true, "b_fn");
        // A second symbol `c_fn`, deliberately placed in the *existing*
        // file B rather than a new file: introducing a third file would
        // change the file count PageRank normalizes over (1-d)/N and the
        // dangling-mass share by, which would legitimately move every
        // file's rank even with zero qualifying edges added - a confound
        // this test must not have. Wiring c_fn into b.ts keeps the file
        // universe (and therefore a.ts/b.ts's ranks) identical between the
        // two runs; only whether the excluded edges reach c_fn's *own*
        // rank is in question.
        write_diff(
            &mut polluted,
            vec![symbol_node("c_fn", "c_fn", "b.ts", true)],
            vec![
                call_edge("unresolved1", "a_fn", "c_fn", false),
                call_edge("unresolved2", "a_fn", "c_fn", false),
                call_edge("unresolved3", "a_fn", "c_fn", false),
                EdgeRecord::new("defines1", "fileB", "c_fn", "DEFINES", "tree-sitter", true),
            ],
        );
        let polluted_result = compute(&polluted).unwrap();

        assert_eq!(
            baseline_result.files, polluted_result.files,
            "unresolved and DEFINES/EXPORTS edges must not change a.ts/b.ts's ranks"
        );
        assert!(
            polluted_result.symbols.iter().all(|s| s.id != "c_fn"),
            "c_fn is reached only through excluded edges, so it must earn no rank at all"
        );
    }

    #[test]
    fn deterministic_output_given_identical_edge_set() {
        let mut conn = setup();
        two_file_graph(&mut conn, 3, true, "b_fn");

        let first = compute(&conn).unwrap();
        let second = compute(&conn).unwrap();

        assert_eq!(first, second, "identical input must produce bit-identical ranks on every run");
    }

    #[test]
    fn sqrt_damping_is_applied_not_linear() {
        // Direct check on the weight function itself: linear counting would
        // give 4x/9x for 4/9 refs. sqrt gives 2x/3x.
        let base = edge_weight(1, false, "fn");
        let quadrupled = edge_weight(4, false, "fn");
        let nonupled = edge_weight(9, false, "fn");

        assert!((quadrupled - 2.0 * base).abs() < 1e-12, "sqrt(4) = 2, not 4");
        assert!((nonupled - 3.0 * base).abs() < 1e-12, "sqrt(9) = 3, not 9");
        assert!(
            (quadrupled - 4.0 * base).abs() > 1e-6,
            "linear damping would give 4x here - the test must be able to fail"
        );
    }

    #[test]
    fn sqrt_damping_shows_up_end_to_end_in_symbol_rank() {
        // A -> b_fn (varied) competes with a fixed, single A -> c_fn edge for
        // a share of fileA's total outgoing weight. A *competing*
        // destination is what makes num_refs visible in the final rank at
        // all: with only one destination, `weight / total_weight` always
        // reduces to 1 regardless of the weight's magnitude - the whole
        // point of that ratio is relative share, which needs something to
        // be relative to.
        fn b_fn_rank(refs: u32) -> f64 {
            let mut conn = setup();
            let mut edges: Vec<EdgeRecord> =
                (0..refs).map(|i| call_edge(&format!("b{i}"), "a_fn", "b_fn", true)).collect();
            edges.push(call_edge("c0", "a_fn", "c_fn", true));
            write_diff(
                &mut conn,
                vec![
                    file_node("fileA", "a.ts"),
                    file_node("fileB", "b.ts"),
                    file_node("fileC", "c.ts"),
                    symbol_node("a_fn", "a_fn", "a.ts", true),
                    symbol_node("b_fn", "b_fn", "b.ts", true),
                    symbol_node("c_fn", "c_fn", "c.ts", true),
                ],
                edges,
            );
            compute(&conn).unwrap().symbols.iter().find(|s| s.id == "b_fn").unwrap().rank
        }

        let once = b_fn_rank(1);
        let four_times = b_fn_rank(4);

        // sqrt(4)=2 against the fixed competitor's weight of 1 moves b_fn's
        // share of fileA's outgoing weight from 1/2 to 2/3 - a ratio of
        // 4/3, nowhere near the 4x (or even the 2x on the weight alone)
        // linear counting would produce.
        let ratio = four_times / once;
        assert!(ratio > 1.0, "more references must still rank b_fn higher, ratio was {ratio}");
        assert!(ratio < 2.0, "sqrt damping means 4 refs must land far below a 4x linear ratio, was {ratio}");
    }

    #[test]
    fn exported_symbol_ranks_above_otherwise_equivalent_underscore_prefixed_one() {
        let mut conn = setup();
        write_diff(
            &mut conn,
            vec![
                file_node("fileA", "a.ts"),
                file_node("fileB", "b.ts"),
                symbol_node("a_fn", "a_fn", "a.ts", true),
                symbol_node("pub_fn", "publicApi", "b.ts", true),
                symbol_node("priv_fn", "_privateHelper", "b.ts", false),
            ],
            vec![call_edge("e1", "a_fn", "pub_fn", true), call_edge("e2", "a_fn", "priv_fn", true)],
        );

        let result = compute(&conn).unwrap();
        let pub_rank = result.symbols.iter().find(|s| s.id == "pub_fn").unwrap().rank;
        let priv_rank = result.symbols.iter().find(|s| s.id == "priv_fn").unwrap().rank;

        assert!(
            pub_rank > priv_rank,
            "exported publicApi ({pub_rank}) must outrank underscore-prefixed, non-exported _privateHelper ({priv_rank})"
        );
    }

    #[test]
    fn empty_index_ranks_nothing() {
        let conn = setup();
        let result = compute(&conn).unwrap();
        assert!(result.files.is_empty());
        assert!(result.symbols.is_empty());
    }

    /// C4's own measured scale (~660 files, ~27k edges, from a live index of
    /// the excalidraw bench corpus) - the size the design doc calls
    /// "trivially small for PageRank... milliseconds, in-process". No
    /// external fixture at this scale exists in `core/tests/` (those are
    /// small TypeScript source trees for the compiler pipeline, not a
    /// pre-built index at this size), so this builds one directly against
    /// `nodes`/`edges` - what `compute` actually reads - rather than through
    /// a real extraction pass.
    #[test]
    fn ranks_a_660_file_27k_edge_project_in_milliseconds() {
        use std::time::Instant;

        const FILE_COUNT: usize = 660;
        const SYMBOLS_PER_FILE: usize = 6;
        const EDGE_COUNT: usize = 27_000;

        let mut conn = setup();

        let mut nodes = Vec::with_capacity(FILE_COUNT * (1 + SYMBOLS_PER_FILE));
        let mut symbol_ids: Vec<String> = Vec::with_capacity(FILE_COUNT * SYMBOLS_PER_FILE);
        for f in 0..FILE_COUNT {
            let path = format!("src/file_{f}.ts");
            nodes.push(file_node(&format!("file_{f}"), &path));
            for s in 0..SYMBOLS_PER_FILE {
                let id = format!("file_{f}_sym_{s}");
                // Every third symbol exported, every eleventh underscore-
                // prefixed - just enough variety to exercise both weight
                // branches at scale, not a correctness assertion on its own.
                let exported = s % 3 == 0;
                let name = if s % 11 == 0 {
                    format!("_helper_{f}_{s}")
                } else {
                    format!("symbol_{f}_{s}")
                };
                nodes.push(symbol_node(&id, &name, &path, exported));
                symbol_ids.push(id);
            }
        }

        // Deterministic LCG - avoids pulling in a `rand` dependency for one
        // reproducible fixture (the purity constraint on `compute` itself
        // applies to production code, not this test, but there is no reason
        // to add the dependency either way).
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next_index = |bound: usize| -> usize {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            ((state >> 33) as usize) % bound
        };

        let mut edges = Vec::with_capacity(EDGE_COUNT);
        let mut i = 0usize;
        while edges.len() < EDGE_COUNT {
            let from = &symbol_ids[next_index(symbol_ids.len())];
            let to = &symbol_ids[next_index(symbol_ids.len())];
            i += 1;
            if from == to {
                continue;
            }
            // Mostly resolved CALLS with a resolved/kind mix thrown in, so
            // the filter this test's timing runs through is doing real work,
            // not scanning a graph that is secretly all-qualifying.
            let (kind, resolved) = match i % 10 {
                0 => ("DEFINES", true),
                1 => ("REFERENCES", false),
                2 => ("IMPORTS", true),
                _ => ("CALLS", true),
            };
            edges.push(EdgeRecord::new(format!("scale_e{i}"), from.clone(), to.clone(), kind, "ts-compiler", resolved));
        }

        write_diff(&mut conn, nodes, edges);

        let start = Instant::now();
        let result = compute(&conn).unwrap();
        let elapsed = start.elapsed();

        assert_eq!(result.files.len(), FILE_COUNT);
        assert!(
            elapsed.as_millis() < 2000,
            "expected milliseconds against {FILE_COUNT} files / {EDGE_COUNT} edges, took {elapsed:?}"
        );
        println!("map::rank::compute on {FILE_COUNT} files / {EDGE_COUNT} edges took {elapsed:?}");
    }

    #[test]
    fn a_file_referencing_itself_earns_no_cross_file_rank() {
        // Same-file edges are excluded entirely (see the module doc), so a
        // file with only internal calls should rank the same as an
        // unconnected file - i.e. at the flat teleport baseline.
        let mut conn = setup();
        write_diff(
            &mut conn,
            vec![
                file_node("fileA", "a.ts"),
                symbol_node("a_fn1", "a_fn1", "a.ts", true),
                symbol_node("a_fn2", "a_fn2", "a.ts", true),
                file_node("fileB", "b.ts"),
            ],
            vec![call_edge("e1", "a_fn1", "a_fn2", true)],
        );

        let result = compute(&conn).unwrap();
        let a_rank = result.files.iter().find(|f| f.path == "a.ts").unwrap().rank;
        let b_rank = result.files.iter().find(|f| f.path == "b.ts").unwrap().rank;
        assert!((a_rank - b_rank).abs() < 1e-9, "an intra-file-only edge must not lift a.ts above an isolated file");
        assert!(result.symbols.is_empty(), "the only edge is intra-file, so no symbol should earn redistributed rank");
    }
}
