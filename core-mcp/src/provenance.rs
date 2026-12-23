//! Per-response tier provenance (GM-382): which language plugin answered a
//! query, and - when that plugin's semantic tier did not contribute - the
//! fact that it did not.
//!
//! # The defect this closes
//!
//! The four bundled plugins have honestly different capabilities.
//! TypeScript carries a real type checker. Go uses `go/types`. Rust reaches
//! `rust-analyzer` *if it is installed*; Python reaches `pyright` *if it is
//! installed*. A plugin whose semantic tier is absent still answers -
//! structurally - and until this module existed the response was shaped
//! identically either way: `find_callers` on a Rust receiver call with
//! `rust-analyzer` on `PATH`, and the same call without it, returned the
//! same field set, the same `resolved: true` rows, and meant different
//! things. Nothing in the response said which tier had produced it, and the
//! shipped guidance (`mcp::instructions`' paragraph 2, and the `AGENTS.md`
//! snippet `cli::agent_instructions` installs) tells a caller not to
//! re-verify a page that looks complete.
//!
//! That is the root under a family of defects, not one defect: GM-356,
//! GM-358, GM-360, GM-361 and GM-362 were each the same sentence - a
//! guarantee true in TypeScript and false somewhere else, asserted by a
//! response that never said which language or tier it was measured on. Both
//! benchmark corpora were TypeScript until 2026-09-16, which is why the
//! class went unnoticed rather than why it was rare. Fixing instances does
//! not stop the next instance; saying which tier answered does, because the
//! guarantee stops being stated unconditionally.
//!
//! # What this says, and the much larger thing it refuses to say
//!
//! [`Provenance`] carries three facts and no fourth: the language that
//! answered, that its semantic tier is absent from this answer, and why -
//! `reason` is [`RUNNING_REASON`] while the pass is owed with no failure
//! recorded (ask again later), or the failure `language_state.semanticPassError`
//! recorded, remedy included (waiting will not help). The page's `hint` is
//! worded by that cause ([`hint_sentences`]), and an empty page says on every
//! call that empty is not "none". It does **not** estimate what the missing
//! tier would have found.
//!
//! That refusal is the whole design, so it is worth stating why rather than
//! leaving it as an omission somebody helpfully corrects later. "The
//! semantic tier was unavailable" is knowable and cheap. "...and it would
//! have found three more callers" is not knowable: a plugin with no semantic
//! engine has, by construction, not run the analysis that would have found
//! them. The tempting near-miss is that a count *is* available - a
//! structural tier records open receiver-call sites it could not resolve
//! (Go's `go/parser` tier does exactly this, GM-281) - so a response could
//! honestly report "41 unresolved call sites in this project". It must not,
//! because that number answers a different question than the one it will be
//! read as answering. Those 41 sites are calls whose *target* is unknown;
//! they are an upper bound on the whole project, not on this anchor. A
//! caller who reads `find_callers(Square::perimeter)` and sees `41` will act
//! on "41 more callers of `perimeter`", which is a number nothing computed.
//! A manufactured number a caller acts on is strictly worse than silence,
//! because silence is visibly silence. So: the tier is named absent, and
//! what it would have found is left unsaid.
//!
//! `untypedReceiverCalls` (`super::untyped`) does not break this refusal: it
//! is not a project-wide count. It counts only functions that call a method
//! of the anchor's bare name through an untyped receiver and have no edge to
//! the anchor yet, and it says those calls *may* reach it. This block stays
//! as it is.
//!
//! # Why the disclosure is conditional, and scoped to four tools
//!
//! A disclosure that fires everywhere is noise, and noise is how a real
//! signal stops being read. Two rules keep this one rare enough to mean
//! something:
//!
//! 1. **Only the four edge-walking tools carry it.** The semantic tier's
//!    contribution to this index is *edges* - receiver calls resolved to a
//!    callee, `SUPERTYPE_OF` edges for trait impls, cross-crate targets. It
//!    is not declarations and not import specifiers. So `get_file_outline`,
//!    `find_definition`, `get_dependencies` and `search_code` answer exactly
//!    as well without it, and must stay silent: `get_file_outline` on a Go
//!    file does not become less trustworthy because `pyright` is missing.
//!    `find_references`, `find_callers`, `find_callees` and
//!    `find_implementations` are the four whose completeness the missing
//!    tier actually changes, and the four the defect family above landed on.
//! 2. **Only when a tier that would have mattered is actually absent.** A
//!    language whose semantic pass has completed says nothing - that is the
//!    healthy case and it is nearly every case, so paying bytes for it on
//!    every response would spend the budget where there is nothing to
//!    report. A language whose plugin declares no semantic tier at all
//!    ([`Capabilities::semantic_pass`] `= false`) also says nothing: that is
//!    a permanent property of the plugin, `mcp::instructions` already states
//!    it once per session, and repeating a session-level constant on every
//!    response is the definition of noise.
//!
//! [`resolve`] is where both rules live, and the second one is why it
//! returns an `Option`.
//!
//! # Anchor language, not row languages
//!
//! The language named is the **anchor's** (`nodes.language` on the node the
//! query resolved to), not a union computed over the rows. That is not the
//! cheaper choice standing in for the better one; it is the correct one, and
//! for a reason worth keeping written down:
//!
//! - A union over rows is computed from the rows that *exist*. The rows this
//!   module exists to warn about are the ones that do not - the receiver
//!   calls the absent tier never resolved. A Rust page that lost every one
//!   of its rows to a missing `rust-analyzer` would, under row-union
//!   scoping, name no language at all and disclose nothing, which is exactly
//!   backwards.
//! - The anchor is always present (a page with no anchor is not a page this
//!   module annotates), so the disclosure cannot go missing with the rows.
//! - It costs nothing: `graph::queries::map_node_row` already reads
//!   `nodes.language` into `NodeRecord.language` on the `SELECT *` every one
//!   of these handlers already runs to resolve its anchor.
//!
//! For the four tools here the distinction is almost always academic anyway,
//! since a `CALLS` or `SUPERTYPE_OF` edge joins two declarations in the same
//! language. But "almost always" is the kind of premise this codebase has
//! been bitten by, so the rule is stated by what it guarantees rather than
//! by what usually happens.
//!
//! # Why not `edges.source`/`edges.engine`, which look like the obvious answer
//!
//! Every edge in the index already carries real tier provenance:
//! `edges.source` is `'syntactic' | 'semantic'` and `edges.engine` is the
//! engine's own label (`"tree-sitter"`, `"rust-analyzer"`, `"pyright"`,
//! `"go-types"`). Both are loaded into `storage::write::EdgeRecord` by
//! `graph::queries::map_edge_row` and carried through
//! `graph::pagination::ScoredEdge` to every row-building site in these four
//! tools - they are in scope, for free, one field away from the wire.
//!
//! They are still the wrong instrument, and it is worth being explicit
//! because they are what the next person will reach for. A per-row
//! `source: "syntactic"` describes the edge that *is* there. The question
//! this module answers is about the edges that are *not* there, and no
//! property of a returned row can answer it. Annotating rows with their tier
//! would also repeat a property of the whole call once per row: measured on
//! excalidraw's `pointFrom` at `limit: 200` - 51 rows, the established worst
//! case - a per-row tier annotation costs 51 copies of a fact that is true
//! of the call, against one copy for the block below. The per-row fields
//! remain genuinely useful for a *different* future question ("which engine
//! resolved this particular edge"), and this module deliberately does not
//! spend them on this one.
//!
//! # Pending: a semantic pass catching up after a workspace reindex
//!
//! A workspace reindex (ADR 0008) swaps a language in and then runs its
//! whole-project semantic pass against live. Until that pass completes, the
//! files the swap changed have structural edges only, and unchanged call
//! sites may still point where the old dependency graph resolved them. That
//! is not `absent` - the tier is running, and every unchanged node's
//! semantic edges are still served - so it gets its own value,
//! [`SemanticTier::Pending`], with two facts beside it: `since` (when the
//! swap made the pass owed) and `pendingFiles` (which of the files this
//! response names the pass has not reached). Design:
//! [ADR 0009](../../docs/adr/0009-semantic-pending.md).
//!
//! The pending state lives in `semantic_pending`/`semantic_pending_files`,
//! written by the swap. A completed pass clears both. A failed, incomplete
//! or not-run pass clears only the `semantic_pending` row, and the language
//! falls back to `absent`: no pass is working on those files any more. The
//! list is bounded by the response's own files and by [`MAX_PENDING_FILES`];
//! `pendingFilesOmitted` is an exact count of the response's pending files
//! the cap left out, never an estimate of what the pass would change.
//!
//! # Stale: no pass re-checked what a workspace reindex changed
//!
//! The file rows a failed, incomplete or not-run pass leaves behind are the
//! files whose edges the reindex changed and no semantic pass has re-checked:
//! a semantic edge of an unchanged node there may still point where the old
//! configuration resolved it. An `absent` block lists the response's files
//! among them as `staleFiles` (`staleFilesOmitted` past the cap), bounded
//! exactly as `pendingFiles`. They go with a completed whole-project pass, a
//! complete per-file pass of the file, or a wipe.
//!
//! # Cost
//!
//! One object, on four tools, only in the degraded case. While running it is
//! `,"provenance":{"language":"rust","semanticTier":"absent","reason":"running"}`,
//! 82 bytes at its widest for a bundled language; a recorded failure adds at
//! most [`REASON_MAX_BYTES`]. What a degraded response
//! holds back from its page budget is that `reason`, the [`hint_sentences`]
//! that may ride with it and its `pendingFiles` or `staleFiles` list, which
//! [`PENDING_FILES_MAX_BYTES`] caps ([`Resolved::page_reserve`]). A response
//! with no `provenance` pages exactly as before.

use std::collections::HashMap;

use rusqlite::Connection;
use serde::Serialize;

use crate::response_bound;
use g_mesh_index::plugin_manifest::Capabilities;
use g_mesh_index::storage::schema;

use super::session_hints::{self, HintKey, SessionHints};

/// At most this many files in `pendingFiles`, and at most
/// [`PENDING_FILES_MAX_BYTES`] of them; the rest are counted in
/// `pendingFilesOmitted`.
pub(super) const MAX_PENDING_FILES: usize = 25;

/// Ceiling on `pendingFiles` in serialized bytes: [`MAX_PENDING_FILES`] paths
/// at ~60 bytes each.
pub(super) const PENDING_FILES_MAX_BYTES: usize = 1_500;

/// Which language plugin answered, and what its semantic tier contributed.
///
/// Serialized as the response-level `provenance` object on the four
/// edge-walking tools, and **only** when there is something to disclose -
/// see [`resolve`]. Response-level rather than per-row for the reason
/// `find_callers_callees::ExcludedReferences` and `all_unresolved` are:
/// it is a property of the call, and a property of the call repeated once
/// per row is both wrong in shape and paid for per row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Provenance {
    /// The manifest's own `language` id (`"rust"`, `"python"`, ...), spelled
    /// exactly as `nodes.language` and `plugin_manifest` spell it - the
    /// same rule `mcp::instructions` follows and for the same reason: an
    /// agent cross-referencing the two must never meet two spellings of one
    /// language.
    pub(super) language: String,
    /// What this language's semantic tier contributed to this answer.
    pub(super) semantic_tier: SemanticTier,
    /// With `absent` only: why the tier is missing - [`RUNNING_REASON`] while
    /// its pass is owed with no failure recorded, otherwise the recorded
    /// failure, shortened to [`REASON_MAX_BYTES`] with its remedy (the tail)
    /// kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
    /// With `pending` only: when the reindex swap made the pass owed, RFC
    /// 3339 UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) since: Option<String>,
    /// With `pending` only: the files this response names whose edges the
    /// pass has not refreshed yet - the anchor's file first when it is one,
    /// the rest sorted. Absent, never `[]`, when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) pending_files: Vec<String>,
    /// With `pending` only, and only when [`MAX_PENDING_FILES`] cut the list:
    /// how many more of this response's files are pending.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) pending_files_omitted: Option<usize>,
    /// With `absent` only: the files this response names that a workspace
    /// reindex changed and no semantic pass has re-checked since, ordered and
    /// capped as `pending_files`. Absent, never `[]`, when there are none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) stale_files: Vec<String>,
    /// With `absent` only, and only when [`MAX_PENDING_FILES`] cut the list:
    /// how many more of this response's files are stale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) stale_files_omitted: Option<usize>,
}

impl Provenance {
    fn absent(language: &str) -> Self {
        Provenance {
            language: language.to_string(),
            semantic_tier: SemanticTier::Absent,
            reason: None,
            since: None,
            pending_files: Vec::new(),
            pending_files_omitted: None,
            stale_files: Vec::new(),
            stale_files_omitted: None,
        }
    }

    /// Whether `reason` is a recorded failure: waiting will not bring the
    /// tier.
    pub(super) fn is_unavailable(&self) -> bool {
        self.reason.as_deref().is_some_and(|reason| reason != RUNNING_REASON)
    }
}

/// `reason` of an `absent` block whose pass is owed with no failure recorded,
/// or whose plugin was asleep ([`schema::NOT_RUN_REASON`]): asking again
/// later may find it done.
pub(super) const RUNNING_REASON: &str = "running";

/// Ceiling on a failure `reason`, in bytes before JSON escaping.
pub(super) const REASON_MAX_BYTES: usize = 400;

/// Bytes of a cut reason kept from its start; the rest of
/// [`REASON_MAX_BYTES`] goes to its end, where a plugin states the remedy.
const REASON_HEAD_BYTES: usize = 120;

const REASON_ELISION: &str = " ... ";

/// `error` cut to [`REASON_MAX_BYTES`]: its first [`REASON_HEAD_BYTES`] and
/// its end, joined by [`REASON_ELISION`], on char boundaries.
fn short_reason(error: &str) -> String {
    if error.len() <= REASON_MAX_BYTES {
        return error.to_string();
    }
    let mut head = REASON_HEAD_BYTES;
    while !error.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = error.len() - (REASON_MAX_BYTES - REASON_HEAD_BYTES - REASON_ELISION.len());
    while !error.is_char_boundary(tail) {
        tail += 1;
    }
    format!("{}{REASON_ELISION}{}", &error[..head], &error[tail..])
}

/// Bytes `text` takes as a JSON string, quotes included.
fn wire_len(text: &str) -> usize {
    serde_json::to_string(text).map_or(text.len() + 2, |quoted| quoted.len())
}

/// The `hint` sentences a page carrying `provenance` adds, in order: the
/// sentence for its cause once per session ([`session_hints::PROVENANCE`]
/// while running or pending, [`session_hints::PROVENANCE_UNAVAILABLE`] for a
/// recorded failure, each under its own key); for a recorded failure with
/// `staleFiles`, [`session_hints::PROVENANCE_STALE`] once per session (the
/// running sentence already explains `staleFiles`); then on an `empty` page
/// [`session_hints::PROVENANCE_EMPTY`] on every call. `send` spends the
/// once-per-session sentences; without it they are only peeked.
pub(super) fn hint_sentences(
    provenance: Option<&Provenance>,
    empty: bool,
    hints: &SessionHints,
    send: bool,
) -> [Option<&'static str>; 3] {
    let Some(provenance) = provenance else { return [None, None, None] };
    let unavailable = provenance.is_unavailable();
    let cause = if unavailable {
        hints.offer(send, true, HintKey::SemanticTierUnavailable, session_hints::PROVENANCE_UNAVAILABLE)
    } else {
        hints.offer(send, true, HintKey::SemanticTier, session_hints::PROVENANCE)
    };
    let stale = hints.offer(
        send,
        unavailable && !provenance.stale_files.is_empty(),
        HintKey::StaleFiles,
        session_hints::PROVENANCE_STALE,
    );
    [cause, stale, empty.then_some(session_hints::PROVENANCE_EMPTY)]
}

/// What a language's semantic tier contributed to one response.
///
/// A closed set rather than a `bool`, so each state a caller acts on
/// differently has its own value: the tier is missing from this answer
/// (`absent`, whose `reason` says whether to wait or to fix something) versus
/// a pass catching up after a reindex (`pending`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum SemanticTier {
    /// This language's plugin declares a semantic tier, and it has not
    /// completed for this project - so this answer came from the structural
    /// tier alone. Says nothing about what the semantic tier would have
    /// added, on purpose: see this module's doc comment.
    Absent,
    /// This language's whole-project semantic pass is owed after a workspace
    /// reindex and has neither completed nor failed. Unchanged nodes keep
    /// their semantic edges; the files the reindex changed have structural
    /// edges until the pass reaches them.
    Pending,
}

/// What [`resolve`] found for one language, before the response's own files
/// are known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Resolved {
    /// Nothing to disclose: no semantic tier declared, or its pass is done.
    Silent,
    /// The declared semantic tier has not completed, no failure is recorded
    /// (or only [`schema::NOT_RUN_REASON`]) and no pass is pending.
    Absent,
    /// The declared semantic tier has not completed and its last pass failed
    /// with `reason`, already shortened for the wire.
    Failed { reason: String },
    /// A pass is owed after a reindex swapped the language in at `since`.
    Pending { since: String },
}

/// The provenance state of an answer anchored in `language`, in this order:
/// no semantic tier declared -> [`Resolved::Silent`]; pass done ->
/// [`Resolved::Silent`] (so a stale pending row or error can never speak); a
/// recorded `semanticPassError` other than [`schema::NOT_RUN_REASON`] ->
/// [`Resolved::Failed`]; a `semantic_pending` row -> [`Resolved::Pending`];
/// otherwise [`Resolved::Absent`].
///
/// `Silent` - the common case, and the case that costs zero bytes - covers
/// both halves of this module's second rule:
///
/// - the language's semantic pass has completed, so the answer had the
///   plugin's best tier behind it and a disclosure would be false; or
/// - the language's plugin declares no semantic tier at all
///   ([`Capabilities::semantic_pass`] `= false`, which is also the default
///   for a language present in the index whose plugin has since been
///   removed, by the same conservative "says nothing, assumed to do the
///   least" rule `mcp::instructions::present_languages` applies). Nothing is
///   absent that was ever going to be there, and `mcp::instructions` already
///   says so once per session.
///
/// A failed read of `language_state`'s `semanticPassAt` also yields `Silent`
/// rather than an error, and a failed read of its `semanticPassError` or of
/// `semantic_pending` yields `Absent`. The caller
/// asked a structural question the index could answer, and refusing it
/// because a *footnote* could not be computed would turn an unreadable row
/// into a dead tool surface - the same rule
/// `find_callers_callees::excluded_references` already applies to its own
/// best-effort tally. The direction of that failure is the safe one in only
/// one sense and it is worth being honest about which: it under-warns rather
/// than over-warns. It is accepted because a `SELECT` against a small table
/// on a connection the handler is already holding does not fail for reasons
/// that leave the rest of the response trustworthy.
pub(super) fn resolve(
    conn: &Connection,
    capabilities: &HashMap<String, Capabilities>,
    language: &str,
) -> Resolved {
    if !capabilities.get(language).copied().unwrap_or_default().semantic_pass {
        return Resolved::Silent;
    }
    match schema::language_semantic_pass_done(conn, language) {
        Ok(false) => {}
        Ok(true) | Err(_) => return Resolved::Silent,
    }
    if let Ok(Some(error)) = schema::semantic_pass_error(conn, language) {
        if error != schema::NOT_RUN_REASON {
            return Resolved::Failed { reason: short_reason(&error) };
        }
    }
    match schema::semantic_pending_since(conn, language) {
        Ok(Some(since)) => Resolved::Pending { since },
        Ok(None) | Err(_) => Resolved::Absent,
    }
}

impl Resolved {
    /// Bytes the response's page must hold back for this block in
    /// `language`: the block itself (`,"provenance":` and its object with
    /// every field but the file list, the omitted count at its widest), its
    /// file list's key, and the list, capped at [`PENDING_FILES_MAX_BYTES`].
    /// Either block may bring [`hint_sentences`] into the page's `hint` (ADR
    /// 0022), so the longest set of them, the key and the joining spaces are
    /// held back too.
    pub(super) fn page_reserve(&self, language: &str) -> usize {
        let mut shell = Provenance::absent(language);
        match self {
            Resolved::Silent => return 0,
            Resolved::Absent => shell.reason = Some(RUNNING_REASON.to_string()),
            Resolved::Failed { reason } => shell.reason = Some(reason.clone()),
            Resolved::Pending { since } => {
                shell.semantic_tier = SemanticTier::Pending;
                shell.since = Some(since.clone());
            }
        }
        shell.pending_files_omitted = Some(usize::MAX);
        shell.stale_files_omitted = Some(usize::MAX);
        let block = r#","provenance":"#.len()
            + serde_json::to_string(&shell).map_or(0, |json| json.len())
            + r#","pendingFiles":"#.len();
        let unavailable =
            wire_len(session_hints::PROVENANCE_UNAVAILABLE) + wire_len(session_hints::PROVENANCE_STALE);
        let cause = wire_len(session_hints::PROVENANCE).max(unavailable);
        let hint = cause + wire_len(session_hints::PROVENANCE_EMPTY) + r#","hint":"#.len() + 2;
        PENDING_FILES_MAX_BYTES + block + hint
    }

    /// The `provenance` block for a response in `language` naming `touched`
    /// files, `anchor_file` among them first when the response has an anchor.
    /// The response's files with `semantic_pending_files` rows are listed as
    /// `pendingFiles` when pending and as `staleFiles` when absent. A failed
    /// read of those rows leaves an absent block without `staleFiles`, and
    /// turns a pending one into a running `absent`.
    pub(super) fn disclose<'a>(
        self,
        conn: &Connection,
        language: &str,
        anchor_file: Option<&'a str>,
        touched: impl IntoIterator<Item = &'a str>,
    ) -> Option<Provenance> {
        let (since, reason) = match self {
            Resolved::Silent => return None,
            Resolved::Absent => (None, RUNNING_REASON.to_string()),
            Resolved::Failed { reason } => (None, reason),
            Resolved::Pending { since } => (Some(since), RUNNING_REASON.to_string()),
        };
        let mut files: Vec<&str> = anchor_file.into_iter().chain(touched).collect();
        files.sort_unstable();
        files.dedup();
        let mut provenance = Provenance::absent(language);
        provenance.reason = Some(reason);
        let Ok(mut pending) = schema::semantic_pending_files_among(conn, language, &files) else {
            return Some(provenance);
        };
        pending.sort_unstable();
        if let Some(anchor_file) = anchor_file {
            if let Some(at) = pending.iter().position(|path| path == anchor_file) {
                let anchor = pending.remove(at);
                pending.insert(0, anchor);
            }
        }
        let found = pending.len();
        pending.truncate(MAX_PENDING_FILES);
        response_bound::truncate_to_bytes(&mut pending, PENDING_FILES_MAX_BYTES);
        let omitted = (found > pending.len()).then_some(found - pending.len());
        match since {
            Some(since) => {
                provenance.semantic_tier = SemanticTier::Pending;
                provenance.reason = None;
                provenance.since = Some(since);
                provenance.pending_files = pending;
                provenance.pending_files_omitted = omitted;
            }
            None => {
                provenance.stale_files = pending;
                provenance.stale_files_omitted = omitted;
            }
        }
        Some(provenance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use g_mesh_index::plugin_manifest::ReceiverCallResolution;

    /// A capability map naming one language with a declared semantic tier.
    fn with_semantic_tier(language: &str) -> HashMap<String, Capabilities> {
        HashMap::from([(
            language.to_string(),
            Capabilities {
                semantic_pass: true,
                semantic_sweep: false,
                semantic_prepare: false,
                files_created: false,
                resolution_delta: false,
                receiver_calls: ReceiverCallResolution::Resolved,
                receiver_calls_structural: ReceiverCallResolution::Unresolved,
                member_overrides: g_mesh_index::plugin_manifest::MemberOverrides::None,
            },
        )])
    }

    /// The same language, by a plugin that declares no semantic tier - the
    /// shape [`resolve`] must stay silent about however the index looks.
    fn without_semantic_tier(language: &str) -> HashMap<String, Capabilities> {
        HashMap::from([(language.to_string(), Capabilities::default())])
    }

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        schema::apply(&conn).unwrap();
        conn
    }

    /// `language` pending since `since`, with `files` not yet refreshed - the
    /// rows a workspace reindex swap writes.
    fn mark_pending(conn: &Connection, language: &str, since: &str, files: &[&str]) {
        conn.execute("INSERT INTO semantic_pending (language, since) VALUES (?1, ?2)", [language, since])
            .unwrap();
        for file in files {
            conn.execute(
                "INSERT INTO semantic_pending_files (language, filePath) VALUES (?1, ?2)",
                [language, file],
            )
            .unwrap();
        }
    }

    /// The block of a language whose pass is owed with no failure recorded.
    fn running(language: &str) -> Provenance {
        Provenance { reason: Some(RUNNING_REASON.to_string()), ..Provenance::absent(language) }
    }

    /// The whole disclosure for `language` on a response naming `touched`.
    fn disclosed(
        conn: &Connection,
        capabilities: &HashMap<String, Capabilities>,
        language: &str,
        anchor_file: Option<&str>,
        touched: &[&str],
    ) -> Option<Provenance> {
        resolve(conn, capabilities, language).disclose(conn, language, anchor_file, touched.iter().copied())
    }

    #[test]
    fn a_declared_semantic_tier_that_has_not_run_is_disclosed() {
        let conn = db();

        let provenance = disclosed(&conn, &with_semantic_tier("rust"), "rust", Some("a.rs"), &[]);

        assert_eq!(provenance, Some(running("rust")));
    }

    /// The control for the test above: the *only* thing that changed is that
    /// the pass completed, and the disclosure has to vanish for it. A block
    /// that appeared in both arms would be a permanent footnote, not a
    /// signal - and this is the assertion that tells the two arms apart.
    #[test]
    fn a_completed_semantic_pass_discloses_nothing() {
        let conn = db();
        schema::record_language_semantic_pass(&conn, "rust").unwrap();

        assert_eq!(resolve(&conn, &with_semantic_tier("rust"), "rust"), Resolved::Silent);
    }

    /// Rule 2's second half: a plugin with no semantic tier has nothing
    /// absent, so an index in exactly the state that *would* make a
    /// semantic-capable language disclose must still stay silent for this
    /// one. Same connection state as the disclosing test above; only the
    /// declared capability differs.
    #[test]
    fn a_plugin_declaring_no_semantic_tier_discloses_nothing() {
        let conn = db();

        assert_eq!(resolve(&conn, &without_semantic_tier("rust"), "rust"), Resolved::Silent);
    }

    /// A language present in the index whose plugin was since removed falls
    /// to `Capabilities::default()` - `semantic_pass: false` - and is
    /// therefore silent rather than disclosing a tier nothing declares.
    #[test]
    fn a_language_with_no_discovered_manifest_discloses_nothing() {
        let conn = db();

        assert_eq!(resolve(&conn, &HashMap::new(), "rust"), Resolved::Silent);
    }

    /// Each language's pass is its own fact: Go's having completed says
    /// nothing about Rust's, and a Rust-anchored answer must not be
    /// silenced by a *different* language's healthy tier. This is the
    /// polyglot half of the noise rule - the leak that would otherwise let
    /// one language's state speak for another's.
    #[test]
    fn one_languages_completed_pass_does_not_silence_another() {
        let conn = db();
        schema::record_language_semantic_pass(&conn, "go").unwrap();
        let capabilities: HashMap<String, Capabilities> =
            with_semantic_tier("rust").into_iter().chain(with_semantic_tier("go")).collect();

        assert_eq!(resolve(&conn, &capabilities, "go"), Resolved::Silent);
        assert_eq!(resolve(&conn, &capabilities, "rust"), Resolved::Absent);
    }

    /// `resolve`'s order, one arm per step. The stale-row arm is the one the
    /// order exists for: a pass recorded done must silence a pending row
    /// whose clear failed, and a language whose plugin declares no semantic
    /// tier must stay silent even with a row.
    #[test]
    fn resolve_checks_capability_then_completion_then_pending() {
        let conn = db();
        mark_pending(&conn, "rust", "2026-09-26T10:14:03Z", &[]);
        assert_eq!(
            resolve(&conn, &with_semantic_tier("rust"), "rust"),
            Resolved::Pending { since: "2026-09-26T10:14:03Z".to_string() }
        );
        assert_eq!(resolve(&conn, &without_semantic_tier("rust"), "rust"), Resolved::Silent);

        conn.execute(
            "INSERT INTO language_state (language, semanticPassAt) VALUES ('rust', CURRENT_TIMESTAMP)",
            [],
        )
        .unwrap();
        assert_eq!(
            resolve(&conn, &with_semantic_tier("rust"), "rust"),
            Resolved::Silent,
            "a done pass with a stale pending row discloses nothing"
        );

        assert_eq!(resolve(&conn, &with_semantic_tier("go"), "go"), Resolved::Absent);
    }

    /// A recorded failure ends `pending`: the language reads as failed.
    /// Control: remove the clear from
    /// `schema::record_language_semantic_pass_failure` -> still `Pending`.
    #[test]
    fn a_recorded_failure_turns_pending_back_into_absent() {
        let conn = db();
        mark_pending(&conn, "rust", "2026-09-26T10:14:03Z", &["a.rs"]);

        schema::record_language_semantic_pass_failure(&conn, "rust", "incomplete").unwrap();

        assert_eq!(
            resolve(&conn, &with_semantic_tier("rust"), "rust"),
            Resolved::Failed { reason: "incomplete".to_string() }
        );
    }

    /// Only the touched files that are pending are named, the anchor's file
    /// first, the rest sorted; a pending file the response does not name is
    /// not listed.
    #[test]
    fn a_pending_block_names_only_the_responses_pending_files_anchor_first() {
        let conn = db();
        mark_pending(&conn, "rust", "2026-09-26T10:14:03Z", &["z.rs", "a.rs", "m.rs", "elsewhere.rs"]);

        let provenance = disclosed(
            &conn,
            &with_semantic_tier("rust"),
            "rust",
            Some("z.rs"),
            &["m.rs", "c.rs", "a.rs", "m.rs"],
        )
        .unwrap();

        assert_eq!(provenance.semantic_tier, SemanticTier::Pending);
        assert_eq!(provenance.since.as_deref(), Some("2026-09-26T10:14:03Z"));
        assert_eq!(provenance.pending_files, vec!["z.rs", "a.rs", "m.rs"]);
        assert_eq!(provenance.pending_files_omitted, None);
    }

    /// More pending files than the cap: [`MAX_PENDING_FILES`] listed, the
    /// rest counted exactly.
    #[test]
    fn the_pending_file_list_is_capped_and_the_rest_counted() {
        let conn = db();
        let files: Vec<String> = (0..30).map(|i| format!("src/f{i:02}.rs")).collect();
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        mark_pending(&conn, "rust", "2026-09-26T10:14:03Z", &files);

        let provenance = disclosed(&conn, &with_semantic_tier("rust"), "rust", None, &files).unwrap();

        assert_eq!(provenance.pending_files.len(), MAX_PENDING_FILES);
        assert_eq!(provenance.pending_files_omitted, Some(30 - MAX_PENDING_FILES));
    }

    /// `language`'s file rows left stale: written by a swap, then the
    /// language row cleared by a recorded failure, as a pass that did not run
    /// or failed leaves them.
    fn mark_stale(conn: &Connection, language: &str, files: &[&str]) {
        mark_pending(conn, language, "2026-09-26T10:14:03Z", files);
        schema::record_language_semantic_pass_failure(conn, language, schema::NOT_RUN_REASON).unwrap();
    }

    /// An `absent` answer naming stale files lists exactly those, the
    /// anchor's file first and the rest sorted, and no pending fields; a
    /// stale file the response does not name is not listed.
    ///
    /// Control: make `disclose`'s `Absent` arm return
    /// `Provenance::absent(language)` without reading the rows -> no
    /// `staleFiles`.
    #[test]
    fn an_absent_block_names_only_the_responses_stale_files_anchor_first() {
        let conn = db();
        mark_stale(&conn, "rust", &["z.rs", "a.rs", "m.rs", "elsewhere.rs"]);

        let provenance = disclosed(
            &conn,
            &with_semantic_tier("rust"),
            "rust",
            Some("z.rs"),
            &["m.rs", "c.rs", "a.rs", "m.rs"],
        )
        .unwrap();

        assert_eq!(provenance.semantic_tier, SemanticTier::Absent);
        assert_eq!(provenance.since, None);
        assert_eq!(provenance.stale_files, vec!["z.rs", "a.rs", "m.rs"]);
        assert_eq!(provenance.stale_files_omitted, None);
        assert!(provenance.pending_files.is_empty());
        assert_eq!(provenance.pending_files_omitted, None);
        assert_eq!(
            serde_json::to_string(&provenance).unwrap(),
            r#"{"language":"rust","semanticTier":"absent","reason":"running","staleFiles":["z.rs","a.rs","m.rs"]}"#
        );
    }

    /// More stale files than the cap: [`MAX_PENDING_FILES`] listed, the rest
    /// counted exactly, as `pendingFiles` is.
    #[test]
    fn the_stale_file_list_is_capped_and_the_rest_counted() {
        let conn = db();
        let files: Vec<String> = (0..30).map(|i| format!("src/f{i:02}.rs")).collect();
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        mark_stale(&conn, "rust", &files);

        let provenance = disclosed(&conn, &with_semantic_tier("rust"), "rust", None, &files).unwrap();

        assert_eq!(provenance.semantic_tier, SemanticTier::Absent);
        assert_eq!(provenance.stale_files.len(), MAX_PENDING_FILES);
        assert_eq!(provenance.stale_files_omitted, Some(30 - MAX_PENDING_FILES));
    }

    /// An `absent` answer naming no stale file is plain `absent`: the field
    /// is not serialized, not `[]`.
    #[test]
    fn an_absent_block_naming_no_stale_file_is_plain_absent() {
        let conn = db();
        mark_stale(&conn, "rust", &["elsewhere.rs"]);

        let provenance = disclosed(&conn, &with_semantic_tier("rust"), "rust", Some("a.rs"), &["b.rs"]);

        assert_eq!(provenance, Some(running("rust")));
        assert_eq!(
            serde_json::to_string(&provenance.unwrap()).unwrap(),
            r#"{"language":"rust","semanticTier":"absent","reason":"running"}"#
        );
    }

    /// An `absent` block may carry a file list, so the page holds back room
    /// for it as for a `pending` one.
    #[test]
    fn an_absent_block_reserves_room_for_its_stale_files() {
        let pending = Resolved::Pending { since: "2026-09-26T10:14:03Z".to_string() };

        assert!(Resolved::Absent.page_reserve("rust") >= PENDING_FILES_MAX_BYTES);
        assert!(pending.page_reserve("rust") >= PENDING_FILES_MAX_BYTES);
    }

    /// The wire spelling, pinned here rather than only in the conformance
    /// fixtures: `camelCase` keys, lower-case enum values, `since` and the
    /// file fields only with `pending`, no empty list, and nothing resembling
    /// a count of what the tier would have found - this module's doc comment
    /// says why that field must never exist.
    #[test]
    fn the_serialized_shapes_are_exact() {
        let absent = running("python");
        assert_eq!(
            serde_json::to_string(&absent).unwrap(),
            r#"{"language":"python","semanticTier":"absent","reason":"running"}"#
        );

        let pending_without_files = Provenance {
            language: "rust".to_string(),
            semantic_tier: SemanticTier::Pending,
            reason: None,
            since: Some("2026-09-26T10:14:03Z".to_string()),
            pending_files: Vec::new(),
            pending_files_omitted: None,
            stale_files: Vec::new(),
            stale_files_omitted: None,
        };
        assert_eq!(
            serde_json::to_string(&pending_without_files).unwrap(),
            r#"{"language":"rust","semanticTier":"pending","since":"2026-09-26T10:14:03Z"}"#
        );

        let pending_with_files = Provenance {
            pending_files: vec!["core/src/a.rs".to_string(), "core/src/b.rs".to_string()],
            pending_files_omitted: Some(5),
            ..pending_without_files
        };
        assert_eq!(
            serde_json::to_string(&pending_with_files).unwrap(),
            r#"{"language":"rust","semanticTier":"pending","since":"2026-09-26T10:14:03Z","pendingFiles":["core/src/a.rs","core/src/b.rs"],"pendingFilesOmitted":5}"#
        );
    }

    /// The error a Python plugin with no pyright on `PATH` records, its
    /// remedy at the end.
    const NO_PYRIGHT: &str = "the plugin reported an incomplete whole-project semantic pass: the semantic \
         engine could not be started: no usable pyright: pyright (PATH): could not run pyright: No such \
         file or directory (os error 2). Install it with `npm install -g pyright`";

    /// A block whose `reason` is a recorded failure.
    fn unavailable(language: &str, stale_files: &[&str]) -> Provenance {
        Provenance {
            reason: Some(NO_PYRIGHT.to_string()),
            stale_files: stale_files.iter().map(|file| file.to_string()).collect(),
            ..Provenance::absent(language)
        }
    }

    /// A recorded engine-start failure reads as `absent` with the failure,
    /// remedy included, as its `reason`.
    #[test]
    fn a_recorded_engine_failure_is_disclosed_as_absent_with_its_remedy() {
        let conn = db();
        schema::record_language_semantic_pass_failure(&conn, "python", NO_PYRIGHT).unwrap();

        let provenance =
            disclosed(&conn, &with_semantic_tier("python"), "python", Some("pkg/store.py"), &[]).unwrap();

        assert!(provenance.is_unavailable(), "{provenance:?}");
        assert_eq!(
            serde_json::to_value(&provenance).unwrap(),
            serde_json::json!({ "language": "python", "semanticTier": "absent", "reason": NO_PYRIGHT })
        );
    }

    /// A failure longer than [`REASON_MAX_BYTES`] keeps its start and its
    /// end (the remedy), whichever bytes of a multi-byte character the cut
    /// points fall on.
    #[test]
    fn a_long_failure_keeps_its_start_and_its_remedy_within_the_cap() {
        let remedy = "Install it with `npm install -g pyright`";
        for head_pad in 117..=121 {
            for tail_pad in 0..=2 {
                let error =
                    format!("{}{}{}{remedy}", "h".repeat(head_pad), "é".repeat(600), "t".repeat(tail_pad));
                let conn = db();
                schema::record_language_semantic_pass_failure(&conn, "python", &error).unwrap();

                let Resolved::Failed { reason } = resolve(&conn, &with_semantic_tier("python"), "python")
                else {
                    panic!("a recorded failure resolves as failed")
                };

                assert!(reason.len() <= REASON_MAX_BYTES, "{} bytes: {reason}", reason.len());
                assert!(reason.len() + 4 > REASON_MAX_BYTES, "the cap is used, not undershot: {reason}");
                assert!(reason.starts_with(&error[..117]), "{reason}");
                assert!(reason.contains(" ... "), "{reason}");
                assert!(reason.ends_with(remedy), "{reason}");
            }
        }
    }

    /// The plugin-asleep marker is not a failure: the block reads as running.
    #[test]
    fn a_plugin_that_was_asleep_reads_as_running_not_failed() {
        let conn = db();
        schema::record_language_semantic_pass_failure(&conn, "python", schema::NOT_RUN_REASON).unwrap();

        assert_eq!(resolve(&conn, &with_semantic_tier("python"), "python"), Resolved::Absent);
        let provenance =
            disclosed(&conn, &with_semantic_tier("python"), "python", Some("a.py"), &[]).unwrap();
        assert_eq!(provenance, running("python"));
        assert!(!provenance.is_unavailable());
    }

    /// A completed pass discloses nothing even with a failure still stored
    /// beside it.
    #[test]
    fn a_completed_pass_wins_over_a_recorded_failure() {
        let conn = db();
        schema::record_language_semantic_pass_failure(&conn, "python", NO_PYRIGHT).unwrap();
        conn.execute(
            "UPDATE language_state SET semanticPassAt = CURRENT_TIMESTAMP WHERE language = 'python'",
            [],
        )
        .unwrap();

        assert_eq!(resolve(&conn, &with_semantic_tier("python"), "python"), Resolved::Silent);
    }

    /// The failed-cause sentence says the tier is not available and to grep,
    /// never to wait.
    #[test]
    fn the_unavailable_sentence_says_grep_and_not_wait() {
        let sentence = session_hints::PROVENANCE_UNAVAILABLE;
        assert!(sentence.contains("not available"), "{sentence}");
        assert!(sentence.contains("grep"), "{sentence}");
        assert!(!sentence.to_lowercase().contains("later"), "{sentence}");
    }

    /// A failed block gets the unavailable sentence and a running one the
    /// running sentence, each once per session under its own key: spending
    /// either, in either order, leaves the other to be sent.
    #[test]
    fn the_running_and_the_unavailable_sentences_have_separate_keys() {
        let failed = unavailable("python", &[]);
        let running = running("rust");
        for (first, first_sentence, second, second_sentence) in [
            (&failed, session_hints::PROVENANCE_UNAVAILABLE, &running, session_hints::PROVENANCE),
            (&running, session_hints::PROVENANCE, &failed, session_hints::PROVENANCE_UNAVAILABLE),
        ] {
            let hints = SessionHints::default();
            assert_eq!(hint_sentences(Some(first), false, &hints, true), [Some(first_sentence), None, None]);
            assert_eq!(hint_sentences(Some(first), false, &hints, true), [None, None, None], "sent once");
            assert_eq!(
                hint_sentences(Some(second), false, &hints, true),
                [Some(second_sentence), None, None]
            );
            assert_eq!(hint_sentences(Some(second), false, &hints, true), [None, None, None], "sent once");
        }
    }

    /// The empty-page sentence comes on every empty page, whatever the cause
    /// and whatever the session has already seen, and never on a page with
    /// rows.
    #[test]
    fn the_empty_page_sentence_comes_on_every_empty_page() {
        for block in [running("rust"), unavailable("python", &[])] {
            let hints = SessionHints::default();
            for call in 0..3 {
                let [_, _, empty] = hint_sentences(Some(&block), true, &hints, true);
                assert_eq!(empty, Some(session_hints::PROVENANCE_EMPTY), "call {call}: {block:?}");
                let [_, _, empty] = hint_sentences(Some(&block), false, &hints, true);
                assert_eq!(empty, None, "a page with rows, call {call}: {block:?}");
            }
        }
        assert_eq!(hint_sentences(None, true, &SessionHints::default(), true), [None, None, None]);
    }

    /// A failed block naming `staleFiles` explains them once per session
    /// under its own key; a failed block naming none neither sends nor spends
    /// it.
    #[test]
    fn a_failed_block_with_stale_files_explains_them_once_per_session() {
        let hints = SessionHints::default();
        let plain = unavailable("python", &[]);
        let stale = unavailable("python", &["pkg/store.py"]);

        assert_eq!(
            hint_sentences(Some(&plain), false, &hints, true),
            [Some(session_hints::PROVENANCE_UNAVAILABLE), None, None]
        );
        assert_eq!(
            hint_sentences(Some(&stale), false, &hints, true),
            [None, Some(session_hints::PROVENANCE_STALE), None],
            "not spent by the block without staleFiles"
        );
        assert_eq!(hint_sentences(Some(&stale), false, &hints, true), [None, None, None], "sent once");
    }

    /// The reserve for a failed block holds the worst block it can disclose:
    /// a capped reason made of characters JSON escapes, a stale list at its
    /// byte cap with a count of the rest, and every hint sentence it can
    /// bring.
    #[test]
    fn a_failed_blocks_reserve_holds_its_worst_case_block_and_hints() {
        let conn = db();
        let files: Vec<String> = (0..40)
            .map(|i| format!("src/stale/module_{i:02}/a_fairly_long_implementation_name.py"))
            .collect();
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        mark_pending(&conn, "python", "2026-09-26T10:14:03Z", &files);
        let error = format!("{}Install it with `npm install -g pyright`", "\"\\".repeat(400));
        schema::record_language_semantic_pass_failure(&conn, "python", &error).unwrap();
        let tier = resolve(&conn, &with_semantic_tier("python"), "python");

        let block = tier.clone().disclose(&conn, "python", None, files.iter().copied()).unwrap();

        assert!(block.is_unavailable(), "{block:?}");
        assert!(block.stale_files_omitted.is_some(), "the list is cut: {block:?}");
        let hint = [
            session_hints::PROVENANCE_UNAVAILABLE,
            session_hints::PROVENANCE_STALE,
            session_hints::PROVENANCE_EMPTY,
        ]
        .join(" ");
        let needed = r#","provenance":"#.len()
            + serde_json::to_string(&block).unwrap().len()
            + r#","hint":"#.len()
            + serde_json::to_string(&hint).unwrap().len();
        let reserve = tier.page_reserve("python");
        assert!(reserve >= needed, "reserve {reserve} < {needed} bytes the block and its hints take");
    }
}
