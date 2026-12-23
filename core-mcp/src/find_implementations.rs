//! Real logic behind the `find_implementations` MCP tool. Same shape as
//! `find_references`: anchor lookup, then a single-direction `paginate_edges`
//! walk over one edge kind. The only two things that differ are the edge kind
//! (`SUPERTYPE_OF` instead of `REFERENCES`) and which end of that edge is "the
//! anchor" - `SUPERTYPE_OF` edges point subtype -> supertype (fromId is the
//! implementing/extending type, toId is the interface/base type it points
//! at), so "who implements this interface" is the `Incoming` direction,
//! resolving each edge's `from_id`. Single-hop by default: a class extending
//! a class that implements the anchor interface does NOT show up in the
//! default response, only the direct implementor/extender does - that is a
//! deliberate, cheap default, not a limitation nothing can see past. An agent
//! that genuinely needs the whole hierarchy (root-caused via a real
//! g-mesh-bench run: a task asked for implementors "including classes that
//! only get it indirectly by extending another implementation", and a session
//! that trusted a single-hop `hasMore: false` page as complete missed two of
//! them) can opt in with `transitive: true`, which walks the same
//! `SUPERTYPE_OF` edges transitively via `graph::traversal` - see
//! [`dispatch`] and [`from_root`].

use std::collections::{HashMap, HashSet};

use anyhow::Context;
use rmcp::ErrorData;
use rusqlite::Connection;
use serde::Serialize;

use crate::response_bound;
use g_mesh_index::graph::pagination;
use g_mesh_index::graph::queries;
use g_mesh_index::graph::resume_token::{self, ResumeState, VisitedNode};
use g_mesh_index::graph::traversal::{self, ReachedNode, TraversalOptions, TraversalResult, TruncatedBy};
use g_mesh_index::graph::Direction;
use g_mesh_index::model::{EdgeRecord, NodeRecord};
use g_mesh_index::plugin_manifest::Capabilities;

use super::context::QueryCtx;
use super::not_indexed::{self, NotIndexed};
use super::query::{ToolAnswer, WirePage};
use super::session_hints::{self, HintKey, SessionHints};
use super::tool_result::internal_error;
use super::{anchor, find_definition, provenance, FindImplementationsParams, SymbolQueryParams};

/// The one edge kind both the single-hop and transitive walks follow -
/// pulled out for the transitive path's own `TraversalOptions`/`ResumeState`
/// construction; the single-hop path below still spells it as a literal in
/// `list_implementations`'s `paginate_edges` call, which predates this
/// constant and has its own passing test suite - not worth touching for a
/// rename with zero behavior change.
const SUPERTYPE_EDGE: &str = "SUPERTYPE_OF";

/// One implementing/extending type on the other end of an inbound
/// `SUPERTYPE_OF` edge.
///
/// No `name` field: it never carries information `qualifiedName` doesn't
/// already have. `qualifiedName`/`startLine`/`startCol` are `None` - omitted
/// from the wire JSON entirely, never emitted as `null` or `0` - exactly
/// when `kind` is [`pagination::FILE_KIND`]; see that constant's doc comment
/// for why both are pure redundancy on a `File`-kind row.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ImplementationSite {
    implementing_symbol_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    qualified_name: Option<String>,
    kind: String,
    file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_col: Option<i64>,
    resolved: bool,
}

/// The standard cursor-pagination envelope, serialized: `Page<T>` itself
/// isn't `Serialize` since it's shared by every list-shaped tool and none of
/// them agree on an item type.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImplementationPage {
    /// See `anchor::AnchorInfo` - what `symbol_id`/`symbol_name` resolved to,
    /// so a caller asking about usages "elsewhere" doesn't need a separate
    /// `find_definition` call just to learn the anchor's own file/line.
    anchor: anchor::AnchorInfo,
    results: Vec<ImplementationSite>,
    has_more: bool,
    next_cursor: Option<String>,
    /// See `Page::all_unresolved` - true when every implementor in `results`
    /// came from an edge the linker couldn't confirm.
    all_unresolved: bool,
    /// `anchor::file_anchor_hint`, then `session_hints::ALL_UNRESOLVED` when
    /// `all_unresolved`, then the once-per-session sentences its rows trigger and
    /// `provenance::hint_sentences`; absent (not `null`) when none applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    /// See `super::provenance` - present only when the anchor's language
    /// declares a semantic tier that has not completed for this project, so
    /// this answer came from its structural tier alone. Absent (not `null`,
    /// not an "everything is fine" object) on every healthy response, which
    /// is nearly all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    provenance: Option<provenance::Provenance>,
    /// See `super::not_indexed::group` - the `file_paths` entries in a
    /// language with no indexed files (plugin absent or failed), one entry
    /// per language. Absent when the filter is omitted or fully covered.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    not_indexed: Vec<NotIndexed>,
}

/// What `find_implementations` answers: the direct page, or the transitive
/// walk. Serialized as the inner value alone.
#[derive(Serialize)]
#[serde(untagged)]
pub enum ImplementationAnswer {
    Direct(ImplementationPage),
    Transitive(TransitiveImplementationWalk),
}

impl WirePage for ImplementationAnswer {}

impl WirePage for TransitiveImplementationWalk {}

/// Paginates the incoming `SUPERTYPE_OF` edges for `anchor_id` and resolves
/// each one to the implementing/extending node, cut so that the response
/// `response_len` measures for a candidate page fits
/// `response_bound::MAX_RESPONSE_BYTES`. Split out from `handle` so tests can
/// drive it with a small `page_size` without needing a page-size field on
/// the public tool parameters.
fn list_implementations(
    conn: &Connection,
    anchor_id: &str,
    anchor_file_path: &str,
    file_paths: &[&str],
    page_size: usize,
    cursor: Option<&str>,
    response_len: impl FnMut(&pagination::Page<ImplementationSite>) -> usize,
) -> anyhow::Result<pagination::Page<ImplementationSite>> {
    let page = pagination::paginate_edges(
        conn,
        anchor_id,
        Direction::Incoming,
        &["SUPERTYPE_OF"],
        file_paths,
        anchor_file_path,
        // "Who implements this" has one answer per implementing type, and
        // an implementor both tiers found holds two edges - see
        // `Distinctness` (GM-361).
        pagination::Distinctness::OtherEndpoint,
        page_size,
        cursor,
    )
    .context("failed to paginate SUPERTYPE_OF edges")?;

    let mut rows = Vec::with_capacity(page.results.len());
    for pagination::ScoredEdge { edge, rank } in page.results {
        let implementing = queries::get_node(conn, &edge.from_id)
            .context("failed to resolve implementing node")?
            .with_context(|| format!("edge {} points at missing node {}", edge.id, edge.from_id))?;
        let is_file = implementing.kind == pagination::FILE_KIND;
        rows.push(pagination::EdgeRow {
            rank,
            item: ImplementationSite {
                implementing_symbol_id: implementing.id,
                qualified_name: (!is_file).then_some(implementing.qualified_name),
                kind: implementing.kind,
                file_path: implementing.file_path,
                start_line: (!is_file).then_some(implementing.start_line),
                start_col: (!is_file).then_some(implementing.start_col),
                resolved: edge.resolved,
            },
        });
    }

    Ok(response_bound::bound_page_in_response(rows, page.has_more, page.next_cursor, response_len))
}

/// The single-hop walk, one pass - see [`find_definition::SemanticRung`].
/// `ctx.uncovered`: the `file_paths` entries whose language is not indexed,
/// named in the answer's `notIndexed` (`not_indexed::group`).
fn handle(
    ctx: &QueryCtx,
    semantic: &find_definition::SemanticRung<'_>,
    params: SymbolQueryParams,
) -> Result<ToolAnswer<ImplementationAnswer>, ErrorData> {
    let QueryCtx { store, capabilities, hints, uncovered, .. } = ctx;
    let conn = store.read();

    let resolved = match anchor::resolve(&conn, semantic, &params)? {
        Ok(resolved) => resolved,
        Err(finished) => return Ok(finished.widen()),
    };
    // Destructured here so everything below still reads the node directly,
    // while `resolved.by` stays available for the response's `resolvedBy`.
    let resolved_by = resolved.by;
    let queried_as = resolved.queried_as;
    let anchor = resolved.node;
    let hint = anchor::file_anchor_hint(&anchor);
    let anchor_info = anchor::AnchorInfo::with_rung(&anchor, resolved_by, queried_as);

    let page_size = pagination::resolve_page_size(params.limit);
    let file_paths: Vec<&str> = params.file_paths.iter().flatten().map(String::as_str).collect();
    let tier = provenance::resolve(&conn, capabilities, &anchor.language);
    let not_indexed = not_indexed::group(&conn, uncovered)?;
    // A page's `hint` and `provenance`; `send` spends once-per-session hints,
    // without it they are only peeked, for measuring.
    let disclosures = |page: &pagination::Page<ImplementationSite>, send: bool| {
        let touched = page.results.iter().map(|row| row.file_path.as_str());
        let provenance = tier.clone().disclose(&conn, &anchor.language, Some(&anchor.file_path), touched);
        let [tier_cause, tier_stale, tier_empty] =
            provenance::hint_sentences(provenance.as_ref(), page.results.is_empty(), hints, send);
        let hint = session_hints::join([
            hint,
            page.all_unresolved.then_some(session_hints::ALL_UNRESOLVED),
            hints.offer(
                send,
                !page.all_unresolved && page.results.iter().any(|row| !row.resolved),
                HintKey::UnresolvedRow,
                session_hints::UNRESOLVED_ROW,
            ),
            tier_cause,
            tier_stale,
            tier_empty,
        ]);
        (hint, provenance)
    };
    let page = list_implementations(
        &conn,
        &anchor.id,
        &anchor.file_path,
        &file_paths,
        page_size,
        params.cursor.as_deref(),
        |candidate| {
            let (hint, provenance) = disclosures(candidate, false);
            response_bound::wire_len(&ImplementationPage {
                anchor: anchor_info.clone(),
                results: candidate.results.clone(),
                has_more: candidate.has_more,
                next_cursor: candidate.next_cursor.clone(),
                all_unresolved: candidate.all_unresolved,
                hint,
                provenance,
                not_indexed: not_indexed.clone(),
            })
        },
    )
    .map_err(|e| internal_error("failed to find implementations", e))?;
    let (hint, provenance) = disclosures(&page, true);

    Ok(ToolAnswer::Page(ImplementationAnswer::Direct(ImplementationPage {
        anchor: anchor_info,
        results: page.results,
        has_more: page.has_more,
        next_cursor: page.next_cursor,
        all_unresolved: page.all_unresolved,
        hint,
        provenance,
        not_indexed,
    })))
}

/// One implementing/extending type reached by the transitive walk, at the
/// hop count it was reached at rather than a `resolved` flag - a multi-hop
/// path can't honestly carry one boolean the way a direct edge's
/// [`ImplementationSite::resolved`] can; see `get_dependencies.rs`'s
/// `DependencyNode` doc comment, which explains the identical omission for
/// its own transitive rows.
///
/// `qualifiedName`/`startLine`/`startCol` follow the exact same
/// File-kind-omits-them rule as `ImplementationSite`; in practice a
/// `SUPERTYPE_OF` edge's `fromId` is never a `File` node, but the row shape
/// doesn't special-case that away, matching `ImplementationSite`'s own
/// doc comment.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransitiveImplementationSite {
    implementing_symbol_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    qualified_name: Option<String>,
    kind: String,
    file_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_line: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start_col: Option<i64>,
    /// `SUPERTYPE_OF` hops from the anchor interface/base type. Always >= 1:
    /// the anchor itself is the walk's depth-0 node and is not reported back
    /// to the caller who named it, same convention as `get_dependencies`.
    depth: u32,
}

impl From<ReachedNode> for TransitiveImplementationSite {
    fn from(r: ReachedNode) -> Self {
        let is_file = r.node.kind == pagination::FILE_KIND;
        Self {
            implementing_symbol_id: r.node.id,
            qualified_name: (!is_file).then_some(r.node.qualified_name),
            kind: r.node.kind,
            file_path: r.node.file_path,
            start_line: (!is_file).then_some(r.node.start_line),
            start_col: (!is_file).then_some(r.node.start_col),
            depth: r.depth,
        }
    }
}

/// The transitive walk's own response envelope - not the single-hop
/// `ImplementationPage`'s `results`/`hasMore`/`nextCursor` shape, which has
/// no depth semantics to express. Mirrors `get_dependencies.rs`'s
/// `DependencyWalk` field-for-field (see that struct's own doc comment for
/// why `frontierNodes`/`resumeToken` are each populated only by their own
/// truncation cause), plus the one field this tool's single-hop response
/// already has that a fresh walk can still need: `hint`, present only when
/// the anchor resolved to a `File` node (see `anchor::file_anchor_hint`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransitiveImplementationWalk {
    /// See `anchor::AnchorInfo`. Present only on a fresh walk (`from_root`),
    /// absent (not `null`) on a resumed one - same "only when this call
    /// actually resolved an anchor" convention `hint` below already follows:
    /// a resumed call's caller already saw this on the response that handed
    /// it the token, so re-fetching the node just to repeat it would spend a
    /// query on information already delivered.
    #[serde(skip_serializing_if = "Option::is_none")]
    anchor: Option<anchor::AnchorInfo>,
    results: Vec<TransitiveImplementationSite>,
    truncated: bool,
    truncated_by: Option<&'static str>,
    frontier_nodes: Vec<String>,
    resume_token: Option<String>,
    /// The anchor's `anchor::file_anchor_hint`, then `session_hints::truncated_by`
    /// for a truncated walk, then `provenance::hint_sentences` when
    /// `provenance` is set; absent (not `null`) when none applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<String>,
    /// See `super::provenance`. Present on a fresh walk under exactly the
    /// same condition the single-hop page carries it. A *resumed* page
    /// resolves no anchor and carries only a `pending` block, when its rows'
    /// language is pending, so a later page naming a pending file is not
    /// silent; an `absent` block was already delivered with the token.
    #[serde(skip_serializing_if = "Option::is_none")]
    provenance: Option<provenance::Provenance>,
}

/// The wire spelling of each truncation cause - identical mapping to
/// `get_dependencies.rs`'s own `wire_name`, plus this function's own
/// `"responseSize"` for the same reason: fixed by
/// `docs/architecture/g-mesh-v1.md`'s truncation contract, not a per-tool
/// choice.
fn wire_name(cause: TruncatedBy) -> &'static str {
    match cause {
        TruncatedBy::MaxDepth => "maxDepth",
        TruncatedBy::MaxFanout => "maxFanout",
        TruncatedBy::ExplorationBudget => "explorationBudget",
    }
}

/// Everything a transitive page says about *itself* rather than about its
/// rows, in one argument.
///
/// They travel together: a fresh walk ([`from_root`]) has both to give, a
/// resumed one ([`continued`]) has neither. `reserve` is the bytes the page
/// holds back for the `provenance` block its caller attaches after the cut
/// (`provenance::Resolved::page_reserve`).
struct WalkFraming {
    anchor: Option<anchor::AnchorInfo>,
    hint: Option<&'static str>,
    reserve: usize,
}

/// The second, byte-budget cut of a transitive walk, the same pattern as
/// `get_dependencies.rs`'s `bound_walk` against this tool's row and
/// response types. The walk is always `Incoming` over `SUPERTYPE_OF`, so the
/// `ResumeState` of a cut page is built with those fixed.
///
/// The whole page is measured, never estimated ([`response_bound::fit_budget_within`]):
/// its `anchor`, `hint` and `resumeToken` count against
/// `MAX_RESPONSE_BYTES - reserve` together with its rows, on the uncut page
/// as on a cut one. A cut page's token grows with the rows it keeps and with
/// the history of the resume chain, so only measuring it bounds it.
fn bound_walk(
    result: TraversalResult,
    max_depth: u32,
    max_fanout: u32,
    framing: WalkFraming,
    prior_visited: Vec<VisitedNode>,
    prior_walked: Vec<String>,
) -> TransitiveImplementationWalk {
    let WalkFraming { anchor, hint, reserve } = framing;
    // Present only on a fresh walk: a resumed call's `nodes` excludes
    // already-visited nodes (the anchor included), so `prior_visited` already
    // carries it forward instead.
    let anchor_id = result.nodes.first().filter(|n| n.depth == 0).map(|n| n.node.id.clone());
    let TraversalResult { nodes, edges, truncated, truncated_by, frontier_nodes, resume_token, .. } = result;
    let rows: Vec<TransitiveImplementationSite> =
        nodes.into_iter().filter(|node| node.depth > 0).map(TransitiveImplementationSite::from).collect();

    let pages = WalkPages {
        anchor,
        hint,
        anchor_id,
        rows,
        edges,
        truncated,
        truncated_by: truncated_by.map(wire_name),
        frontier_nodes,
        resume_token,
        max_depth,
        max_fanout,
        prior_visited,
        prior_walked,
    };
    let mut measured = None;
    let budget = response_bound::fit_budget_within(
        response_bound::MAX_RESPONSE_BYTES.saturating_sub(reserve),
        |budget| {
            let walk = pages.page(budget);
            let sizes = (response_bound::wire_len(&walk.results), response_bound::wire_len(&walk));
            measured = Some(walk);
            sizes
        },
    );
    // `fit_budget_within` returns the budget of its last measurement.
    measured.unwrap_or_else(|| pages.page(budget))
}

/// What [`bound_walk`] builds a candidate page from, for any rows budget.
struct WalkPages {
    anchor: Option<anchor::AnchorInfo>,
    hint: Option<&'static str>,
    anchor_id: Option<String>,
    rows: Vec<TransitiveImplementationSite>,
    edges: Vec<EdgeRecord>,
    truncated: bool,
    truncated_by: Option<&'static str>,
    frontier_nodes: Vec<String>,
    resume_token: Option<String>,
    max_depth: u32,
    max_fanout: u32,
    prior_visited: Vec<VisitedNode>,
    prior_walked: Vec<String>,
}

impl WalkPages {
    /// The page whose rows are the longest prefix fitting `budget` bytes: the
    /// walk as traversed when every row fits, otherwise a `responseSize` cut
    /// (at least one row) with a token resuming after its last row.
    fn page(&self, budget: usize) -> TransitiveImplementationWalk {
        let Some(cut) = response_bound::longest_prefix_fitting(&self.rows, budget) else {
            return TransitiveImplementationWalk {
                anchor: self.anchor.clone(),
                results: self.rows.clone(),
                truncated: self.truncated,
                truncated_by: self.truncated_by,
                frontier_nodes: self.frontier_nodes.clone(),
                resume_token: self.resume_token.clone(),
                hint: session_hints::join([
                    self.hint,
                    self.truncated_by.and_then(session_hints::truncated_by),
                ]),
                provenance: None,
            };
        };
        let kept = &self.rows[..cut];

        let mut visited = self.prior_visited.clone();
        if let Some(id) = &self.anchor_id {
            visited.push(VisitedNode { id: id.clone(), depth: 0 });
        }
        visited.extend(
            kept.iter().map(|d| VisitedNode { id: d.implementing_symbol_id.clone(), depth: d.depth }),
        );

        let kept_ids: HashSet<&str> = kept.iter().map(|d| d.implementing_symbol_id.as_str()).collect();
        let mut walked = self.prior_walked.clone();
        // `Direction::Incoming`: the child this walk expanded through is always
        // the edge's `from_id` (the implementing/extending type) - see this
        // file's own module doc for the `SUPERTYPE_OF` direction convention.
        walked.extend(
            self.edges.iter().filter(|e| kept_ids.contains(e.from_id.as_str())).map(|e| e.id.clone()),
        );

        let token = resume_token::encode(&ResumeState {
            direction: Direction::Incoming,
            edge_kind: Some(SUPERTYPE_EDGE.to_string()),
            max_depth: self.max_depth,
            max_fanout: self.max_fanout,
            visited,
            walked,
        });

        TransitiveImplementationWalk {
            anchor: self.anchor.clone(),
            results: kept.to_vec(),
            truncated: true,
            truncated_by: Some("responseSize"),
            frontier_nodes: Vec::new(),
            resume_token: Some(token),
            hint: session_hints::join([self.hint, session_hints::truncated_by("responseSize")]),
            provenance: None,
        }
    }
}

/// The transitive walk from a resolved anchor node, at
/// `traversal::DEFAULT_MAX_DEPTH` (5) unless the caller narrows it -
/// deliberately NOT `get_dependencies`'s own stricter default (2; see that
/// tool's `DEFAULT_MAX_DEPTH` doc comment for the reasoning behind it). That
/// tighter default exists because an `IMPORTS` walk can fan out from one
/// shared, foundational module across an entire codebase, and that fan-out
/// compounds with every extra hop of depth. A `SUPERTYPE_OF` hierarchy has no
/// equivalent hub: a real class/interface hierarchy is a handful of levels of
/// subclassing or interface implementation at most, nothing in the extractor
/// makes "half the codebase extends this one type" a shape that occurs, so
/// the walk engine's own generic, direction-agnostic default is the right
/// one here rather than a tool-specific tightening.
fn from_root(
    conn: &Connection,
    anchor_node: &NodeRecord,
    resolved_by: find_definition::ResolvedBy,
    queried_as: Option<String>,
    max_depth: Option<u32>,
    capabilities: &HashMap<String, Capabilities>,
    hints: &SessionHints,
) -> Result<TransitiveImplementationWalk, ErrorData> {
    // Carries the rung for the same reason the single-hop path does: a caller
    // must be able to tell an exact resolution from one the ladder suggested,
    // and `transitive: true` is the same query with a deeper walk, not a
    // different kind of answer. Only `continued` legitimately has no rung -
    // a resumed walk carries its anchor rather than resolving one.
    let hint = anchor::file_anchor_hint(anchor_node);
    let anchor_info = anchor::AnchorInfo::with_rung(anchor_node, resolved_by, queried_as);
    let mut options = TraversalOptions::new(anchor_node.id.clone(), Direction::Incoming);
    options.edge_kind = Some(SUPERTYPE_EDGE.to_string());
    if let Some(depth) = max_depth {
        options.max_depth = depth;
    }
    let (max_depth, max_fanout) = (options.max_depth, options.max_fanout);

    let result = traversal::traverse(conn, options)
        .map_err(|e| internal_error("failed to walk the implementation hierarchy", e))?;
    let tier = provenance::resolve(conn, capabilities, &anchor_node.language);
    let framing =
        WalkFraming { anchor: Some(anchor_info), hint, reserve: tier.page_reserve(&anchor_node.language) };
    let mut walk = bound_walk(result, max_depth, max_fanout, framing, Vec::new(), Vec::new());
    let touched = walk.results.iter().map(|row| row.file_path.as_str());
    walk.provenance = tier.disclose(conn, &anchor_node.language, Some(&anchor_node.file_path), touched);
    let [tier_cause, tier_stale, tier_empty] =
        provenance::hint_sentences(walk.provenance.as_ref(), walk.results.is_empty(), hints, true);
    walk.hint = [tier_cause, tier_stale, tier_empty].into_iter().fold(walk.hint, session_hints::append);
    Ok(walk)
}

/// Continues a transitive walk the exploration budget or a prior
/// `responseSize` cut left short. The token carries the anchor, depth/fanout
/// limits and history of the walk it continues, so nothing about its shape is
/// re-read from the parameters here - same contract as
/// `get_dependencies.rs`'s own `continued`.
///
/// `hint` is always `None` here rather than recomputed: it only ever fires
/// for a `File`-kind anchor, and a `File` node has no incoming `SUPERTYPE_OF`
/// edges to walk, so a walk that reached a truncation cause worth resuming
/// could never have started from one - there is no real case this drops.
///
/// Its `provenance` is a `pending` block or nothing: the first of its rows'
/// languages that is pending names the page's pending files. An `absent`
/// block would only repeat what the fresh walk already said.
/// A failed read of the pending files leaves the page silent too.
fn continued(
    conn: &Connection,
    token: &str,
    capabilities: &HashMap<String, Capabilities>,
    hints: &SessionHints,
) -> Result<TransitiveImplementationWalk, ErrorData> {
    let state =
        resume_token::decode(token).map_err(|e| internal_error("failed to decode resume token", e))?;
    let ResumeState { max_depth, max_fanout, visited: prior_visited, walked: prior_walked, .. } = state;

    let result = traversal::resume(conn, token, traversal::DEFAULT_EXPLORATION_BUDGET)
        .map_err(|e| internal_error("failed to resume the implementation walk", e))?;
    let mut languages: Vec<&str> = Vec::new();
    for node in result.nodes.iter().filter(|node| node.depth > 0) {
        if !languages.contains(&node.node.language.as_str()) {
            languages.push(node.node.language.as_str());
        }
    }
    let pending =
        languages.into_iter().find_map(|language| match provenance::resolve(conn, capabilities, language) {
            tier @ provenance::Resolved::Pending { .. } => Some((language.to_string(), tier)),
            provenance::Resolved::Silent
            | provenance::Resolved::Absent
            | provenance::Resolved::Failed { .. } => None,
        });
    let reserve = pending.as_ref().map_or(0, |(language, tier)| tier.page_reserve(language));
    let framing = WalkFraming { anchor: None, hint: None, reserve };
    let mut walk = bound_walk(result, max_depth, max_fanout, framing, prior_visited, prior_walked);
    if let Some((language, tier)) = pending {
        let touched = walk.results.iter().map(|row| row.file_path.as_str());
        walk.provenance = tier
            .disclose(conn, &language, None, touched)
            .filter(|block| block.semantic_tier == provenance::SemanticTier::Pending);
    }
    let [tier_cause, tier_stale, tier_empty] =
        provenance::hint_sentences(walk.provenance.as_ref(), walk.results.is_empty(), hints, true);
    walk.hint = [tier_cause, tier_stale, tier_empty].into_iter().fold(walk.hint, session_hints::append);
    Ok(walk)
}

/// The tool's entry point, one pass of it - see
/// [`find_definition::SemanticRung`]; [`QueryCtx::resolve_lazily`] runs both.
/// Dispatches on `transitive`/`resume_token` and otherwise defers entirely to
/// the single-hop [`handle`], called with a plain [`SymbolQueryParams`] built
/// from this struct's shared fields, so the single-hop response is the same
/// with or without `transitive: false`. Only the direct walk names
/// `ctx.uncovered` (`notIndexed`): the transitive walk and a resumed one
/// ignore `file_paths`, so they ignore `uncovered` too.
pub(crate) fn dispatch(
    ctx: &QueryCtx,
    semantic: &find_definition::SemanticRung<'_>,
    params: FindImplementationsParams,
) -> Result<ToolAnswer<ImplementationAnswer>, ErrorData> {
    let QueryCtx { store, capabilities, hints, .. } = ctx;
    let FindImplementationsParams {
        symbol_id,
        symbol_name,
        cursor,
        limit,
        file_paths,
        transitive,
        max_depth,
        resume_token,
    } = params;

    if let Some(token) = resume_token {
        // An anchor or `transitive` next to a token is a contradiction, not a
        // preference to resolve silently: the token already names the walk
        // it continues - same rule `get_dependencies.rs` applies to
        // `resume_token` alongside `file_path`/`module_id`.
        if symbol_id.is_some() || symbol_name.is_some() || transitive.is_some() {
            return Ok(ToolAnswer::refused(
                "g-mesh: `resume_token` already carries the walk it continues - call it without `symbol_id`/`symbol_name`/`transitive`",
            ));
        }
        let conn = store.read();
        return continued(&conn, &token, capabilities, hints).map(transitive_page);
    }

    let symbol_params = SymbolQueryParams { symbol_id, symbol_name, cursor, limit, file_paths, answer: None };

    if !transitive.unwrap_or(false) {
        return handle(ctx, semantic, symbol_params);
    }

    let conn = store.read();
    let resolved = match anchor::resolve(&conn, semantic, &symbol_params)? {
        Ok(resolved) => resolved,
        Err(finished) => return Ok(finished.widen()),
    };
    let resolved_by = resolved.by;
    let queried_as = resolved.queried_as;
    let anchor = resolved.node;
    from_root(&conn, &anchor, resolved_by, queried_as, max_depth, capabilities, hints).map(transitive_page)
}

fn transitive_page(walk: TransitiveImplementationWalk) -> ToolAnswer<ImplementationAnswer> {
    ToolAnswer::Page(ImplementationAnswer::Transitive(walk))
}

#[cfg(test)]
mod tests;
