//! The plan and the swap of a per-language reindex walked into a staging
//! index: [`plan`] compares the staging file with the live one and records
//! only the difference in staging's own plan tables, without touching live;
//! [`swap`] applies that difference to live in one transaction.
//! Design: [ADR 0008](../../../docs/adr/0008-workspace-reindex-staging-swap.md).
//!
//! Every table keyed by one language's rows appears in both halves: `nodes`,
//! `declarations`, `placeholder_targets`, `qualified_suffixes`,
//! `untyped_calls`, `edges`, `containers` and `vectors`. A table missing from either keeps stale rows
//! after a swap.
//!
//! The unchanged-node rule decides whose edges a node gets. A node is
//! unchanged when it is in both indexes with every `nodes` column equal and
//! its `declarations`, `placeholder_targets`, `qualified_suffixes` and
//! `untyped_calls` rows equal, which is exactly "in both and not in `plan_upsert_nodes`". An unchanged node keeps all of
//! its live outgoing edges, whatever their `source`, and gets none of
//! staging's, so the swap neither downgrades what a semantic pass wrote nor
//! brings back a structural edge the pass retracted. Two exceptions: a live
//! syntactic edge whose staged edge of the same id differs is replaced by
//! it; and a live edge that is dropped is deleted, and the staged edges
//! from that node of the same kind, which live lacks or holds only with a
//! vanished target, are taken in its place. A live edge is dropped when its
//! target does not exist after the swap, or when it is syntactic and staging
//! lacks its id: edge ids include the target, so the walk moved it to
//! another, still existing target (GM-546). Any other edge staging lacks
//! is kept by the target-only rule.
//! Every other node, changed or new, gets exactly staging's outgoing edges;
//! the semantic pass that runs after the swap refines them.
//!
//! A container node is never unchanged, however equal its row: its outgoing
//! edges are core's `DEFINES` membership edges, which no semantic pass
//! writes and which staging's own walk computed completely, so it always
//! gets exactly staging's. Under the unchanged-node rule it would keep the
//! edge to a member that moved to another container while it survived.
//!
//! A live pending-symbol placeholder of the language that staging lacks is
//! kept, not deleted, when the caller says the language's semantic tier is
//! swept (`keep_semantic_placeholders`): a semantic pass adds such nodes under
//! ids no walk emits, so their absence from staging says nothing about them.
//! It stays until something re-sends it or a complete whole-project semantic
//! pass does not (`IndexStore::sweep_unclaimed_nodes`). A kept node survives
//! the swap for its edges exactly as an unchanged node does. Placeholders
//! only: a declaration the walk no longer emits is deleted at the swap.
//!
//! Neither half enables foreign keys or depends on them: the swap deletes
//! edges before nodes and inserts nodes before edges, so it is also valid on
//! a connection that enforces them.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection};

use crate::model::Diff;
use crate::storage::embed_row::{embed_columns, EmbedRow, NodeText};
use crate::storage::schema;
use crate::storage::vectors::VectorWrite;
use g_mesh_wire::native_kind::CONTAINER_NATIVE_KIND;
use g_mesh_wire::native_kind::PENDING_SYMBOL_NATIVE_KIND;

const NODE_COLUMNS: &str = "id, kind, name, qualifiedName, filePath, startLine, startCol, endLine, endCol, \
     signature, visibility, visibilityContainer, docComment, language, nativeKind, hasSyntaxErrors, generated, container, \
     qualifiedPath";
const DECLARATION_COLUMNS: &str = "nodeId, ordinal, startLine, startCol, endLine, endCol, signature, hasBody";
const TARGET_COLUMNS: &str =
    "nodeId, scopeKind, scope, keyKind, key, fromContainer, fromFile, keyPath, scopePath";
const ALSO_SCOPE_COLUMNS: &str = "nodeId, scope";
const SUFFIX_COLUMNS: &str = "suffix, nodeId";
const UNTYPED_COLUMNS: &str = "name, nodeId";
const EDGE_COLUMNS: &str =
    "id, fromId, toId, kind, source, engine, resolved, toDeclaration, linkedFrom, specifier";
const CONTAINER_COLUMNS: &str = "nodeId, language, key, parentKey, memberCount";

/// The plan tables, created in the staging file. `plan_text_changed` holds
/// the upserted nodes whose embedded text differs from live's, whose live
/// vector is therefore stale; `plan_unchanged_nodes` the nodes the
/// unchanged-node rule (module doc) keeps live's outgoing edges for, except
/// the dropped ones (a vanished target, or a syntactic edge staging lacks);
/// `plan_pending_files` the files whose edges the swap leaves structural until
/// the language's semantic pass refreshes them (ADR 0009); `plan_keep_nodes`
/// the live placeholders staging lacks that the swap keeps (module doc).
const PLAN_DDL: &str = "
DROP TABLE IF EXISTS plan_delete_nodes;
DROP TABLE IF EXISTS plan_upsert_nodes;
DROP TABLE IF EXISTS plan_unchanged_nodes;
DROP TABLE IF EXISTS plan_text_changed;
DROP TABLE IF EXISTS plan_delete_edges;
DROP TABLE IF EXISTS plan_upsert_edges;
DROP TABLE IF EXISTS plan_delete_containers;
DROP TABLE IF EXISTS plan_upsert_containers;
DROP TABLE IF EXISTS plan_pending_files;
DROP TABLE IF EXISTS plan_keep_nodes;
CREATE TABLE plan_delete_nodes (id TEXT PRIMARY KEY);
CREATE TABLE plan_upsert_nodes (id TEXT PRIMARY KEY);
CREATE TABLE plan_unchanged_nodes (id TEXT PRIMARY KEY);
CREATE TABLE plan_text_changed (id TEXT PRIMARY KEY);
CREATE TABLE plan_delete_edges (id TEXT PRIMARY KEY);
CREATE TABLE plan_upsert_edges (id TEXT PRIMARY KEY);
CREATE TABLE plan_delete_containers (nodeId TEXT PRIMARY KEY);
CREATE TABLE plan_upsert_containers (nodeId TEXT PRIMARY KEY);
CREATE TABLE plan_pending_files (filePath TEXT PRIMARY KEY);
CREATE TABLE plan_keep_nodes (id TEXT PRIMARY KEY);
";

/// Row counts of one plan, for the reindex's log line and for tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlanCounts {
    pub delete_nodes: usize,
    pub upsert_nodes: usize,
    pub delete_edges: usize,
    pub upsert_edges: usize,
    pub delete_containers: usize,
    pub upsert_containers: usize,
    /// Files whose edges stay structural until the semantic pass.
    pub pending_files: usize,
    /// Live placeholders staging lacks, kept for the semantic pass to settle.
    pub keep_nodes: usize,
}

impl PlanCounts {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// What [`plan`] leaves for the caller: the counts, and the upserted nodes
/// that need a vector computed (id, doc comment and signature only) as a
/// [`Diff`] for `EmbeddingPipeline::compute`.
pub struct Plan {
    pub counts: PlanCounts,
    pub to_embed: Diff,
}

/// `path` (absolute) as a read-only SQLite URI: `file:///C:/...` on Windows,
/// `file:///home/...` elsewhere, with the characters a URI gives a meaning
/// escaped.
fn read_only_uri(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len() + 1);
    if !path.starts_with('/') {
        escaped.push('/');
    }
    for c in path.chars() {
        match c {
            '\\' => escaped.push('/'),
            '%' => escaped.push_str("%25"),
            '?' => escaped.push_str("%3f"),
            '#' => escaped.push_str("%23"),
            _ => escaped.push(c),
        }
    }
    format!("file://{escaped}?mode=ro")
}

/// Compares `staging` (one freshly walked and linked language) with the live
/// index at `live_path`, attached read-only, and writes the plan tables into
/// `staging`. Reads live inside one transaction, so the plan describes one
/// snapshot of it. `text` is the pipeline's text rule: the text each node
/// embeds, and the version for spotting a live vector made by another model. `keep_semantic_placeholders`: whether the
/// live placeholders staging lacks are kept (module doc).
pub fn plan(
    staging: &mut Connection,
    live_path: &str,
    language: &str,
    text: &dyn NodeText,
    keep_semantic_placeholders: bool,
) -> Result<Plan> {
    staging
        .execute("ATTACH DATABASE ?1 AS live", params![read_only_uri(live_path)])
        .with_context(|| format!("failed to attach the live index {live_path} to the staging index"))?;
    let planned = plan_attached(staging, language, text, keep_semantic_placeholders);
    let detached = staging.execute("DETACH DATABASE live", []);
    let planned = planned?;
    detached.context("failed to detach the live index from the staging index")?;
    Ok(planned)
}

fn plan_attached(
    staging: &mut Connection,
    language: &str,
    text: &dyn NodeText,
    keep_semantic_placeholders: bool,
) -> Result<Plan> {
    let tx = staging.transaction().context("failed to start the plan transaction")?;
    tx.execute_batch(PLAN_DDL).context("failed to create the plan tables")?;

    // Staging holds only the language being reindexed, so only the live side
    // of a statement filters by it.
    let run = |sql: &str, what: &str| -> Result<usize> {
        let changed =
            if sql.contains("?1") { tx.execute(sql, params![language]) } else { tx.execute(sql, []) };
        changed.with_context(|| format!("failed to plan {what}"))
    };

    // The language's nodes after the swap are the staged ones and the kept
    // ones, so "an endpoint survives" means "is a staged or a kept node".
    let keep_nodes = if keep_semantic_placeholders {
        run(
            &format!(
                "INSERT INTO plan_keep_nodes (id)
                 SELECT id FROM live.nodes
                 WHERE language = ?1 AND kind = 'Module' AND nativeKind = '{PENDING_SYMBOL_NATIVE_KIND}'
                   AND id NOT IN (SELECT id FROM main.nodes)"
            ),
            "the placeholders to keep",
        )?
    } else {
        0
    };
    let delete_nodes = run(
        "INSERT INTO plan_delete_nodes (id)
         SELECT id FROM live.nodes WHERE language = ?1 AND id NOT IN (SELECT id FROM main.nodes)
           AND id NOT IN (SELECT id FROM plan_keep_nodes)",
        "the nodes to delete",
    )?;
    run(
        &format!(
            "INSERT OR IGNORE INTO plan_upsert_nodes (id) SELECT id FROM (
                 SELECT {NODE_COLUMNS} FROM main.nodes WHERE language = ?1
                 EXCEPT SELECT {NODE_COLUMNS} FROM live.nodes WHERE language = ?1)"
        ),
        "the nodes to upsert",
    )?;
    // A node whose declarations or placeholder target differ is upserted too:
    // the swap replaces both child tables wholesale for every upserted node.
    for (table, columns) in [
        ("declarations", DECLARATION_COLUMNS),
        ("placeholder_targets", TARGET_COLUMNS),
        ("placeholder_also_scopes", ALSO_SCOPE_COLUMNS),
        ("qualified_suffixes", SUFFIX_COLUMNS),
        ("untyped_calls", UNTYPED_COLUMNS),
    ] {
        run(
            &format!(
                "INSERT OR IGNORE INTO plan_upsert_nodes (id) SELECT nodeId FROM (
                     SELECT {columns} FROM main.{table}
                     EXCEPT SELECT {columns} FROM live.{table} WHERE nodeId IN (SELECT id FROM main.nodes))"
            ),
            &format!("the staged {table} that changed"),
        )?;
        run(
            &format!(
                "INSERT OR IGNORE INTO plan_upsert_nodes (id) SELECT nodeId FROM (
                     SELECT {columns} FROM live.{table} WHERE nodeId IN (SELECT id FROM main.nodes)
                     EXCEPT SELECT {columns} FROM main.{table})"
            ),
            &format!("the live {table} that went away"),
        )?;
    }
    let upsert_nodes: usize =
        tx.query_row("SELECT COUNT(*) FROM plan_upsert_nodes", [], |row| row.get::<_, i64>(0))? as usize;

    run(
        &format!(
            "INSERT INTO plan_unchanged_nodes (id)
             SELECT s.id FROM main.nodes s
             WHERE s.id IN (SELECT id FROM live.nodes WHERE language = ?1)
               AND s.id NOT IN (SELECT id FROM plan_upsert_nodes)
               AND s.nativeKind IS NOT '{CONTAINER_NATIVE_KIND}'"
        ),
        "the unchanged nodes",
    )?;

    // Whether node `x` exists after the swap: it is staged, kept, or a live
    // node of another language, which the swap does not touch.
    let survives = |x: &str| {
        format!(
            "({x} IN (SELECT id FROM main.nodes)
              OR {x} IN (SELECT id FROM plan_keep_nodes)
              OR EXISTS (SELECT 1 FROM live.nodes o WHERE o.id = {x} AND o.language <> ?1))"
        )
    };

    // Whether live edge `x` is dropped from an unchanged or a kept node: its
    // target does not survive, or it is a syntactic edge of an unchanged node
    // whose id staging lacks, so the walk retargeted it (ids include the
    // target, GM-546). Staging has no rows for a kept placeholder, so it keeps
    // the target-only rule; the two node sets are disjoint.
    let dropped = |x: &str| {
        format!(
            "(NOT {target_survives}
              OR ({x}.source = 'syntactic'
                  AND {x}.fromId IN (SELECT id FROM plan_unchanged_nodes)
                  AND {x}.id NOT IN (SELECT id FROM main.edges)))",
            target_survives = survives(&format!("{x}.toId")),
        )
    };

    // Live edges of the language: either endpoint is one of its live nodes.
    // One from an unchanged or a kept node goes only when it is dropped; any
    // other goes when staging lacks its id.
    let delete_edges = run(
        &format!(
            "INSERT INTO plan_delete_edges (id)
             SELECT e.id FROM live.edges e
             WHERE (e.fromId IN (SELECT id FROM live.nodes WHERE language = ?1)
                    OR e.toId IN (SELECT id FROM live.nodes WHERE language = ?1))
               AND CASE WHEN e.fromId IN (SELECT id FROM plan_unchanged_nodes)
                             OR e.fromId IN (SELECT id FROM plan_keep_nodes)
                        THEN {e_dropped}
                        ELSE e.id NOT IN (SELECT id FROM main.edges) END",
            e_dropped = dropped("e"),
        ),
        "the edges to delete",
    )?;
    // Staged edges that differ from live. One from an unchanged node is taken
    // over a live syntactic edge of its own id, or in place of a dropped live
    // edge of the same kind, and never over any other live edge of its own id
    // that is kept.
    let upsert_edges = run(
        &format!(
            "INSERT INTO plan_upsert_edges (id) SELECT s.id FROM (
                 SELECT {EDGE_COLUMNS} FROM main.edges
                 EXCEPT SELECT {EDGE_COLUMNS} FROM live.edges WHERE id IN (SELECT id FROM main.edges)) s
             WHERE s.fromId NOT IN (SELECT id FROM plan_unchanged_nodes)
                OR EXISTS (SELECT 1 FROM live.edges t WHERE t.id = s.id AND t.source = 'syntactic')
                OR (EXISTS (SELECT 1 FROM live.edges d
                            WHERE d.fromId = s.fromId AND d.kind = s.kind AND {d_dropped})
                    AND NOT EXISTS (SELECT 1 FROM live.edges l
                                    WHERE l.id = s.id AND {kept_survives}))",
            d_dropped = dropped("d"),
            kept_survives = survives("l.toId"),
        ),
        "the edges to upsert",
    )?;

    // A staged node whose own row changed, or whose outgoing edges the swap
    // changes, has edges only the semantic pass can make final. Only files
    // the walk still has count: a path with no `File` node names nothing a
    // response could show.
    let pending_files = run(
        "INSERT OR IGNORE INTO plan_pending_files (filePath)
         SELECT n.filePath FROM main.nodes n
         WHERE (n.id IN (SELECT id FROM plan_upsert_nodes)
                OR n.id IN (SELECT e.fromId FROM main.edges e
                            WHERE e.id IN (SELECT id FROM plan_upsert_edges))
                OR n.id IN (SELECT e.fromId FROM live.edges e
                            WHERE e.id IN (SELECT id FROM plan_delete_edges)))
           AND n.filePath IN (SELECT filePath FROM main.nodes WHERE kind = 'File')",
        "the files left pending",
    )?;

    let delete_containers = run(
        "INSERT INTO plan_delete_containers (nodeId)
         SELECT nodeId FROM live.containers
         WHERE language = ?1 AND nodeId NOT IN (SELECT nodeId FROM main.containers)",
        "the containers to delete",
    )?;
    let upsert_containers = run(
        &format!(
            "INSERT INTO plan_upsert_containers (nodeId) SELECT nodeId FROM (
                 SELECT {CONTAINER_COLUMNS} FROM main.containers WHERE language = ?1
                 EXCEPT SELECT {CONTAINER_COLUMNS} FROM live.containers WHERE language = ?1)"
        ),
        "the containers to upsert",
    )?;

    let to_embed = plan_embeddings(&tx, text)?;
    tx.commit().context("failed to commit the plan")?;

    Ok(Plan {
        counts: PlanCounts {
            delete_nodes,
            upsert_nodes,
            delete_edges,
            upsert_edges,
            delete_containers,
            upsert_containers,
            pending_files,
            keep_nodes,
        },
        to_embed,
    })
}

/// Fills `plan_text_changed` and returns the upserted nodes owed a vector:
/// new nodes, nodes whose embedded text ([`NodeText::text`]) changed, and nodes
/// whose live vector is missing or was made by another model. Every other
/// node keeps its live vector, which is the vector its unchanged text would
/// get again. A node with no text that still has a live vector (one made
/// before it became noise or generated) counts as changed, so the swap
/// deletes that vector.
fn plan_embeddings(tx: &Connection, rule: &dyn NodeText) -> Result<Diff> {
    let mut statement = tx
        .prepare(&format!(
            "SELECT s.id, {staged_columns}, l.id IS NOT NULL, {live_columns}, v.embeddingVersion
             FROM plan_upsert_nodes p
             JOIN main.nodes s ON s.id = p.id
             LEFT JOIN live.nodes l ON l.id = s.id
             LEFT JOIN live.vectors v ON v.nodeId = s.id",
            staged_columns = embed_columns("s."),
            live_columns = embed_columns("l."),
        ))
        .context("failed to prepare the embedding plan")?;
    type Row = (String, EmbedRow, bool, Option<EmbedRow>, Option<String>);
    let rows: Vec<Row> = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                EmbedRow::from_row(row, 1)?,
                row.get(8)?,
                EmbedRow::from_nullable_row(row, 9)?,
                row.get(16)?,
            ))
        })
        .context("failed to read the embedding plan")?
        .collect::<rusqlite::Result<_>>()
        .context("failed to read the embedding plan")?;
    drop(statement);

    let text = |row: &EmbedRow| rule.text(row);
    let mut to_embed = Diff::default();
    for (id, staged, in_live, live, live_version) in rows {
        let staged_text = text(&staged);
        let text_changed = in_live
            && (live.as_ref().and_then(text) != staged_text
                || (staged_text.is_none() && live_version.is_some()));
        if text_changed {
            tx.execute("INSERT INTO plan_text_changed (id) VALUES (?1)", params![id])
                .context("failed to record a node whose text changed")?;
        }
        let owed = !in_live || text_changed || live_version.as_deref() != Some(rule.embedding_version());
        if staged_text.is_some() && owed {
            // `staged_text` is `None` for a generated node, so it is never
            // staged here.
            to_embed.upsert_nodes.push(staged.into_node_record(id));
        }
    }
    Ok(to_embed)
}

/// Everything [`swap`] writes besides the planned rows.
pub struct SwapBookkeeping<'a> {
    pub language: &'a str,
    /// `language_state.pluginFingerprint` of the walk.
    pub plugin_fingerprint: &'a str,
    /// The languages whose manifests declare a semantic pass, for the
    /// semantic-pass roll-up.
    pub semantic_pass_languages: &'a std::collections::HashSet<String>,
    /// The swap is a daemon start's retry of a language the last full walk
    /// failed: its outcome becomes `indexed` and its retry count goes, in the
    /// same transaction as its rows.
    pub retried: bool,
}

/// Applies the plan in the staging file at `staging_path` to `live`, in one
/// transaction: the planned deletes, then the planned upserts copied from
/// staging, the vectors of deleted nodes and of nodes whose text changed
/// removed and `vectors` stored, `language_state` of the language written
/// (walked now, semantic pass owed), both meta roll-ups reconciled, the
/// language's `pending_reindex` row removed, its resolution facts and scope
/// aliases replaced by staging's, for a language with a semantic pass, its semantic-pending
/// rows written and, for a retry ([`SwapBookkeeping::retried`]), its outcome
/// recorded `indexed` and its retry count dropped. A failure rolls all of it
/// back. Returns the ids of the placeholders the plan kept.
pub fn swap(
    live: &mut Connection,
    staging_path: &Path,
    vectors: Option<&dyn VectorWrite>,
    bookkeeping: &SwapBookkeeping<'_>,
) -> Result<Vec<String>> {
    let staging_path = staging_path.to_str().context("the staging index path is not valid UTF-8")?;
    live.execute("ATTACH DATABASE ?1 AS staging", params![staging_path])
        .with_context(|| format!("failed to attach the staging index {staging_path}"))?;
    let swapped = swap_attached(live, vectors, bookkeeping);
    let detached = live.execute("DETACH DATABASE staging", []);
    let kept = swapped?;
    detached.context("failed to detach the staging index")?;
    Ok(kept)
}

fn swap_attached(
    live: &mut Connection,
    vectors: Option<&dyn VectorWrite>,
    bookkeeping: &SwapBookkeeping<'_>,
) -> Result<Vec<String>> {
    let tx = live.transaction().context("failed to start the swap transaction")?;
    let run = |sql: &str, what: &str| -> Result<usize> {
        tx.execute(sql, []).with_context(|| format!("failed to swap in {what}"))
    };

    // Deletes first, edges before nodes and child rows before their node.
    run("DELETE FROM edges WHERE id IN (SELECT id FROM staging.plan_delete_edges)", "the edge deletes")?;
    run(
        "DELETE FROM vectors WHERE nodeId IN (SELECT id FROM staging.plan_delete_nodes)
            OR nodeId IN (SELECT id FROM staging.plan_text_changed)",
        "the stale vectors",
    )?;
    for table in [
        "declarations",
        "placeholder_targets",
        "placeholder_also_scopes",
        "qualified_suffixes",
        "untyped_calls",
    ] {
        run(
            &format!(
                "DELETE FROM {table} WHERE nodeId IN (SELECT id FROM staging.plan_delete_nodes)
                    OR nodeId IN (SELECT id FROM staging.plan_upsert_nodes)"
            ),
            table,
        )?;
    }
    run(
        "DELETE FROM containers WHERE nodeId IN (SELECT nodeId FROM staging.plan_delete_containers)
            OR nodeId IN (SELECT id FROM staging.plan_delete_nodes)",
        "the container deletes",
    )?;
    run("DELETE FROM nodes WHERE id IN (SELECT id FROM staging.plan_delete_nodes)", "the node deletes")?;

    let node_updates = NODE_COLUMNS
        .split(", ")
        .filter(|column| *column != "id")
        .map(|column| format!("{column} = excluded.{column}"))
        .collect::<Vec<_>>()
        .join(", ");
    run(
        &format!(
            "INSERT INTO nodes ({NODE_COLUMNS})
             SELECT {NODE_COLUMNS} FROM staging.nodes WHERE id IN (SELECT id FROM staging.plan_upsert_nodes)
             ON CONFLICT(id) DO UPDATE SET {node_updates}"
        ),
        "the node upserts",
    )?;
    run(
        &format!(
            "INSERT INTO declarations ({DECLARATION_COLUMNS})
             SELECT {DECLARATION_COLUMNS} FROM staging.declarations
             WHERE nodeId IN (SELECT id FROM staging.plan_upsert_nodes)"
        ),
        "the declarations",
    )?;
    run(
        &format!(
            "INSERT INTO placeholder_targets ({TARGET_COLUMNS})
             SELECT {TARGET_COLUMNS} FROM staging.placeholder_targets
             WHERE nodeId IN (SELECT id FROM staging.plan_upsert_nodes)"
        ),
        "the placeholder targets",
    )?;
    run(
        &format!(
            "INSERT INTO placeholder_also_scopes ({ALSO_SCOPE_COLUMNS})
             SELECT {ALSO_SCOPE_COLUMNS} FROM staging.placeholder_also_scopes
             WHERE nodeId IN (SELECT id FROM staging.plan_upsert_nodes)"
        ),
        "the placeholder also-scopes",
    )?;
    run(
        &format!(
            "INSERT INTO qualified_suffixes ({SUFFIX_COLUMNS})
             SELECT {SUFFIX_COLUMNS} FROM staging.qualified_suffixes
             WHERE nodeId IN (SELECT id FROM staging.plan_upsert_nodes)"
        ),
        "the qualified suffixes",
    )?;
    run(
        &format!(
            "INSERT INTO untyped_calls ({UNTYPED_COLUMNS})
             SELECT {UNTYPED_COLUMNS} FROM staging.untyped_calls
             WHERE nodeId IN (SELECT id FROM staging.plan_upsert_nodes)"
        ),
        "the untyped calls",
    )?;
    run(
        &format!(
            "INSERT INTO edges ({EDGE_COLUMNS})
             SELECT {EDGE_COLUMNS} FROM staging.edges WHERE id IN (SELECT id FROM staging.plan_upsert_edges)
             ON CONFLICT(id) DO UPDATE SET fromId = excluded.fromId, toId = excluded.toId,
                kind = excluded.kind, source = excluded.source, engine = excluded.engine,
                resolved = excluded.resolved, toDeclaration = excluded.toDeclaration,
                linkedFrom = excluded.linkedFrom, specifier = excluded.specifier"
        ),
        "the edge upserts",
    )?;
    run(
        &format!(
            "INSERT INTO containers ({CONTAINER_COLUMNS})
             SELECT {CONTAINER_COLUMNS} FROM staging.containers
             WHERE nodeId IN (SELECT nodeId FROM staging.plan_upsert_containers)
             ON CONFLICT(nodeId) DO UPDATE SET language = excluded.language, key = excluded.key,
                parentKey = excluded.parentKey, memberCount = excluded.memberCount"
        ),
        "the container upserts",
    )?;

    // On `tx`, not `live`: the vectors commit or roll back with the rows
    // above and the bookkeeping below (`VectorWrite`).
    if let Some(vectors) = vectors {
        vectors.write(&tx);
    }

    let SwapBookkeeping { language, plugin_fingerprint, semantic_pass_languages, retried } = bookkeeping;
    // `semanticPassError` goes with `semanticPassAt`: the pass this swap makes
    // owed has not failed yet, so the language reads `pending`, not failed,
    // until it completes or records a failure of its own.
    tx.execute(
        "INSERT INTO language_state (language, bulkIndexedAt, pluginFingerprint, semanticPassAt)
         VALUES (?1, CURRENT_TIMESTAMP, ?2, NULL)
         ON CONFLICT(language) DO UPDATE SET bulkIndexedAt = excluded.bulkIndexedAt,
            pluginFingerprint = excluded.pluginFingerprint, semanticPassAt = NULL,
            semanticPassError = NULL",
        params![language, plugin_fingerprint],
    )
    .with_context(|| format!("failed to record that {language} was reindexed"))?;
    // Inside the swap's transaction: a committed swap always has its rows, a
    // rolled-back one never does. The language row is written even with no
    // files, since unchanged call sites still owe the pass.
    if semantic_pass_languages.contains(*language) {
        tx.execute(
            "INSERT OR REPLACE INTO semantic_pending (language, since)
             VALUES (?1, strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))",
            params![language],
        )
        .with_context(|| format!("failed to record {language}'s pending semantic pass"))?;
        tx.execute(
            "INSERT OR IGNORE INTO semantic_pending_files (language, filePath)
             SELECT ?1, filePath FROM staging.plan_pending_files",
            params![language],
        )
        .with_context(|| format!("failed to record {language}'s pending files"))?;
    }
    // What earlier passes left unfinished or gave up on (owed, residual and
    // never-answered rows) described the index this swap replaces; the
    // whole-project pass that follows re-asks every file anyway.
    schema::clear_semantic_leftovers(&tx, language)?;
    // The stored resolution facts and watch paths describe the rows: they are
    // replaced with the walk's own, or dropped when the walk reported none.
    tx.execute("DELETE FROM resolution_facts WHERE language = ?1", params![language])
        .with_context(|| format!("failed to drop {language}'s resolution facts"))?;
    tx.execute(
        "INSERT INTO resolution_facts (language, facts)
         SELECT language, facts FROM staging.resolution_facts WHERE language = ?1",
        params![language],
    )
    .with_context(|| format!("failed to swap in {language}'s resolution facts"))?;
    // Staging was linked whole, so its alias scopes are the language's
    // complete set; a Rust scope resolves only through Rust rows, so the
    // other languages' rows stay.
    tx.execute("DELETE FROM scope_aliases WHERE language = ?1", params![language])
        .with_context(|| format!("failed to drop {language}'s scope aliases"))?;
    tx.execute(
        "INSERT INTO scope_aliases (language, scope, scopePath, resolved)
         SELECT language, scope, scopePath, resolved FROM staging.scope_aliases WHERE language = ?1",
        params![language],
    )
    .with_context(|| format!("failed to swap in {language}'s scope aliases"))?;
    tx.execute("DELETE FROM resolution_watch_paths WHERE language = ?1", params![language])
        .with_context(|| format!("failed to drop {language}'s watch paths"))?;
    tx.execute(
        "INSERT INTO resolution_watch_paths (path, language)
         SELECT path, language FROM staging.resolution_watch_paths WHERE language = ?1",
        params![language],
    )
    .with_context(|| format!("failed to swap in {language}'s watch paths"))?;
    schema::record_bulk_index(&tx).context("failed to reconcile the bulk-index roll-up")?;
    schema::reconcile_semantic_pass_rollup(&tx, semantic_pass_languages)
        .context("failed to reconcile the semantic-pass roll-up")?;
    tx.execute("DELETE FROM pending_reindex WHERE language = ?1", params![language])
        .with_context(|| format!("failed to clear {language}'s pending reindex"))?;
    // The walk re-extracted every file a source edit left owed (GM-507).
    schema::clear_owed_reextracts(&tx, language)?;
    if *retried {
        schema::record_language_retry_succeeded(&tx, language)?;
    }

    let kept: Vec<String> = tx
        .prepare("SELECT id FROM staging.plan_keep_nodes ORDER BY id")
        .and_then(|mut statement| statement.query_map([], |row| row.get(0))?.collect())
        .context("failed to read the kept placeholders")?;
    tx.commit().context("failed to commit the swap")?;
    Ok(kept)
}

/// Deletes those of `ids` that are still pending-symbol placeholders of
/// `language`, with their edges (either end), vectors, declarations,
/// placeholder targets, qualified suffixes and container rows, in one
/// transaction, and returns how many nodes went.
pub(crate) fn delete_placeholders(conn: &mut Connection, language: &str, ids: &[String]) -> Result<usize> {
    let tx = conn.transaction().context("failed to start the placeholder sweep")?;
    let mut deleted = 0;
    for id in ids {
        let placeholder: bool = tx
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM nodes WHERE id = ?1 AND language = ?2 AND kind = 'Module'
                                    AND nativeKind = '{PENDING_SYMBOL_NATIVE_KIND}')"
                ),
                params![id, language],
                |row| row.get(0),
            )
            .context("failed to look up a kept placeholder")?;
        if !placeholder {
            continue;
        }
        for sql in [
            "DELETE FROM edges WHERE fromId = ?1 OR toId = ?1",
            "DELETE FROM vectors WHERE nodeId = ?1",
            "DELETE FROM declarations WHERE nodeId = ?1",
            "DELETE FROM placeholder_targets WHERE nodeId = ?1",
            "DELETE FROM placeholder_also_scopes WHERE nodeId = ?1",
            "DELETE FROM qualified_suffixes WHERE nodeId = ?1",
            "DELETE FROM untyped_calls WHERE nodeId = ?1",
            "DELETE FROM containers WHERE nodeId = ?1",
        ] {
            tx.execute(sql, params![id]).context("failed to delete a kept placeholder's rows")?;
        }
        deleted += tx
            .execute("DELETE FROM nodes WHERE id = ?1", params![id])
            .context("failed to delete a kept placeholder")?;
    }
    tx.commit().context("failed to commit the placeholder sweep")?;
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::model::{EdgeRecord, NodeRecord};
    use crate::storage::connection::open_staging;
    use crate::storage::embed_row::SignatureText;
    use crate::storage::write::apply_diff;

    #[test]
    fn a_path_becomes_a_read_only_uri_on_either_platform() {
        assert_eq!(read_only_uri("/tmp/a b/index.db"), "file:///tmp/a b/index.db?mode=ro");
        assert_eq!(read_only_uri(r"C:\Users\x\index.db"), "file:///C:/Users/x/index.db?mode=ro");
        assert_eq!(read_only_uri("/p/50%?#.db"), "file:///p/50%25%3f%23.db?mode=ro");
    }

    fn node(id: &str) -> NodeRecord {
        NodeRecord::new(id, "Function", id, id, "src/a.rs", "rust")
    }

    /// Through files whose directory holds characters the URI escapes (not
    /// `?`, which Windows refuses in a file name):
    /// the plan reads live without writing it, and the swap brings live to
    /// staging's rows of the language and leaves another language alone.
    #[test]
    fn a_plan_and_swap_through_an_awkward_path_replaces_only_the_language() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().join("a #b %d");
        std::fs::create_dir_all(&dir).unwrap();
        let live_path = dir.join("index.db");
        let staging_path = dir.join("staging-rust.db");

        let mut live = open_staging(&live_path).unwrap();
        live.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
            [],
        )
        .unwrap();
        let mut other = NodeRecord::new("go-1", "Function", "g", "g", "a.go", "go");
        other.doc_comment = Some("go".to_string());
        apply_diff(
            &mut live,
            &Diff { upsert_nodes: vec![node("old"), node("same"), other], ..Default::default() },
        )
        .unwrap();
        let mut staging = open_staging(&staging_path).unwrap();
        apply_diff(
            &mut staging,
            &Diff { upsert_nodes: vec![node("same"), node("new")], ..Default::default() },
        )
        .unwrap();

        let plan = plan(
            &mut staging,
            live_path.to_str().unwrap(),
            "rust",
            &SignatureText { version: "model" },
            true,
        )
        .unwrap();
        drop(staging);
        assert_eq!(
            plan.counts,
            PlanCounts { delete_nodes: 1, upsert_nodes: 1, ..Default::default() },
            "one node gone, one new, one unchanged"
        );

        let capable = HashSet::new();
        swap(
            &mut live,
            &staging_path,
            None,
            &SwapBookkeeping {
                language: "rust",
                plugin_fingerprint: "fp",
                semantic_pass_languages: &capable,
                retried: false,
            },
        )
        .unwrap();
        let ids: Vec<String> = live
            .prepare("SELECT id FROM nodes ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(ids, vec!["go-1", "new", "same"]);
    }

    /// A rust node `id` in `file`, with `signature`.
    fn node_in(id: &str, file: &str, signature: &str) -> NodeRecord {
        let mut node = NodeRecord::new(id, "Function", id, id, file, "rust");
        node.signature = Some(signature.to_string());
        node
    }

    fn file_node(file: &str) -> NodeRecord {
        NodeRecord::new(format!("file-{file}"), "File", file, file, file, "rust")
    }

    fn column(conn: &Connection, sql: &str) -> Vec<String> {
        conn.prepare(sql)
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// Live: `a` (its signature changes), `b` (unchanged, its edge's target
    /// goes), `c` (unchanged), `d` (every node deleted). Staging adds a node
    /// at a path with no `File` node, as a placeholder has. Returns the
    /// directory, the live connection, the staging path and the plan.
    fn planned_reindex() -> (tempfile::TempDir, Connection, std::path::PathBuf, Plan) {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("index.db");
        let staging_path = dir.path().join("staging-rust.db");

        let mut live = open_staging(&live_path).unwrap();
        live.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
            [],
        )
        .unwrap();
        let files = ["a.rs", "b.rs", "c.rs", "d.rs"];
        let mut upsert_nodes: Vec<NodeRecord> = files.iter().map(|f| file_node(f)).collect();
        upsert_nodes.extend([
            node_in("a1", "a.rs", "fn a()"),
            node_in("b1", "b.rs", "fn b()"),
            node_in("c1", "c.rs", "fn c()"),
            node_in("d1", "d.rs", "fn d()"),
        ]);
        apply_diff(
            &mut live,
            &Diff {
                upsert_nodes,
                upsert_edges: vec![
                    EdgeRecord::new("b1->d1", "b1", "d1", "CALLS", "semantic", true),
                    EdgeRecord::new("c1->b1", "c1", "b1", "CALLS", "semantic", true),
                ],
                ..Default::default()
            },
        )
        .unwrap();

        let mut staging = open_staging(&staging_path).unwrap();
        let mut upsert_nodes: Vec<NodeRecord> = files[..3].iter().map(|f| file_node(f)).collect();
        upsert_nodes.extend([
            node_in("a1", "a.rs", "fn a(x: u32)"),
            node_in("b1", "b.rs", "fn b()"),
            node_in("c1", "c.rs", "fn c()"),
            NodeRecord::new("placeholder", "Function", "p", "p", "external/p.rs", "rust"),
        ]);
        apply_diff(
            &mut staging,
            &Diff {
                upsert_nodes,
                upsert_edges: vec![EdgeRecord::new("c1->b1", "c1", "b1", "CALLS", "tree-sitter", true)],
                ..Default::default()
            },
        )
        .unwrap();
        let plan = plan(
            &mut staging,
            live_path.to_str().unwrap(),
            "rust",
            &SignatureText { version: "model" },
            true,
        )
        .unwrap();
        (dir, live, staging_path, plan)
    }

    /// The plan names exactly the changed file and the file whose edges the
    /// swap changed. Controls: drop the `plan_upsert_nodes` arm (`a.rs`
    /// missing); drop the two edge arms (`b.rs` missing); drop the `File`
    /// restriction (`external/p.rs` appears).
    #[test]
    fn the_plan_records_the_files_left_pending() {
        let (_dir, _live, staging_path, plan) = planned_reindex();

        let staging = open_staging(&staging_path).unwrap();
        assert_eq!(
            column(&staging, "SELECT filePath FROM plan_pending_files ORDER BY filePath"),
            vec!["a.rs", "b.rs"]
        );
        assert_eq!(plan.counts.pending_files, 2);
    }

    fn bookkeeping<'a>(capable: &'a HashSet<String>) -> SwapBookkeeping<'a> {
        SwapBookkeeping {
            language: "rust",
            plugin_fingerprint: "fp",
            semantic_pass_languages: capable,
            retried: false,
        }
    }

    /// A committed swap of a semantic-pass language writes its pending row
    /// and files. Control: drop the capability gate (the non-capable swap in
    /// the next test gets rows).
    #[test]
    fn a_swap_writes_the_pending_rows() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();
        let capable: HashSet<String> = HashSet::from(["rust".to_string()]);

        swap(&mut live, &staging_path, None, &bookkeeping(&capable)).unwrap();

        assert_eq!(column(&live, "SELECT language FROM semantic_pending"), vec!["rust"]);
        let since = column(&live, "SELECT since FROM semantic_pending").remove(0);
        assert!(
            since.len() == 20 && since.ends_with('Z') && since.as_bytes()[10] == b'T',
            "RFC 3339 UTC: {since}"
        );
        assert_eq!(
            column(
                &live,
                "SELECT filePath FROM semantic_pending_files WHERE language = 'rust' ORDER BY filePath"
            ),
            vec!["a.rs", "b.rs"]
        );
    }

    /// A committed swap clears the swapped language's owed files - they named
    /// the index it replaces - and no other language's.
    ///
    /// Control: drop `clear_semantic_leftovers` from `swap_attached`.
    #[test]
    fn a_swap_clears_only_its_languages_owed_files() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();
        for (language, file) in [("rust", "a.rs"), ("go", "a.go")] {
            schema::settle_owed_files(&live, language, &[file.to_string()], &[], &[file.to_string()])
                .unwrap();
        }
        let capable: HashSet<String> = HashSet::from(["rust".to_string()]);

        swap(&mut live, &staging_path, None, &bookkeeping(&capable)).unwrap();

        assert_eq!(
            column(&live, "SELECT language || ':' || filePath FROM semantic_owed_files"),
            vec!["go:a.go"]
        );
    }

    /// A committed swap also clears the swapped language's residual and
    /// never-answered rows (GM-521) - the whole-project pass that follows
    /// re-asks every file - and no other language's.
    ///
    /// Control: call `clear_owed_files` instead of `clear_semantic_leftovers`
    /// in `swap_attached` - rust's residual and gap rows survive.
    #[test]
    fn a_swap_clears_only_its_languages_residual_and_never_answered_files() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();
        for (language, file) in [("rust", "a.rs"), ("go", "a.go")] {
            schema::record_language_semantic_residual(&live, language, &[file.to_string()], "cold").unwrap();
            live.execute(
                "INSERT INTO semantic_gap_files (language, filePath) VALUES (?1, 'given-up')",
                rusqlite::params![language],
            )
            .unwrap();
        }
        let capable: HashSet<String> = HashSet::from(["rust".to_string()]);

        swap(&mut live, &staging_path, None, &bookkeeping(&capable)).unwrap();

        assert_eq!(column(&live, "SELECT language FROM semantic_residual"), vec!["go"]);
        assert_eq!(
            column(&live, "SELECT language || ':' || filePath FROM semantic_gap_files"),
            vec!["go:given-up"]
        );
        assert_eq!(
            column(&live, "SELECT language || ':' || filePath FROM semantic_owed_files"),
            vec!["go:a.go"]
        );
    }

    /// A language with no semantic pass owes nothing: no rows.
    #[test]
    fn a_swap_of_a_language_without_a_semantic_pass_writes_no_pending_rows() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();

        swap(&mut live, &staging_path, None, &bookkeeping(&HashSet::new())).unwrap();

        assert!(column(&live, "SELECT language FROM semantic_pending").is_empty());
        assert!(column(&live, "SELECT filePath FROM semantic_pending_files").is_empty());
    }

    /// A swap that fails after its pending rows are written rolls them back
    /// with everything else. Control: write the rows outside the swap's
    /// transaction (on `live` in [`swap`], before [`swap_attached`] opens
    /// it) - they survive the failure.
    #[test]
    fn a_failed_swap_leaves_no_pending_rows() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();
        live.execute(
            "INSERT INTO pending_reindex (language, trigger, startedAt) VALUES ('rust', 'x', 'x')",
            [],
        )
        .unwrap();
        live.execute_batch(
            "CREATE TRIGGER fail_swap BEFORE DELETE ON pending_reindex BEGIN SELECT RAISE(ABORT, 'forced'); END;",
        )
        .unwrap();
        let capable: HashSet<String> = HashSet::from(["rust".to_string()]);

        swap(&mut live, &staging_path, None, &bookkeeping(&capable)).expect_err("the trigger fails the swap");

        assert!(column(&live, "SELECT language FROM semantic_pending").is_empty());
        assert!(column(&live, "SELECT filePath FROM semantic_pending_files").is_empty());
    }

    fn qpath(first: &str, rest: &[(&str, &str)]) -> g_mesh_base::protocol::types::QualifiedPath {
        rest.iter().fold(g_mesh_base::protocol::types::QualifiedPath::root(first), |path, (sep, name)| {
            path.child(*sep, *name)
        })
    }

    /// `read` in `module`, as `<S as Read>::read`, aliased as `<alias>::read`.
    fn trait_impl_method(module: &str, alias: &str) -> NodeRecord {
        let path = qpath(module, &[("::", "<S as Read>"), ("::", "read")]);
        let mut node = NodeRecord::new("read", "Function", "read", path.display(), "src/a.rs", "rust");
        node.qualified_path = Some(path);
        node.alias_paths = vec![qpath(module, &[("::", alias), ("::", "read")])];
        node
    }

    /// Live holds `live_node`, staging `staged_node` (same id); plans and
    /// swaps, and returns live with the plan's counts.
    fn swap_one(
        live_node: NodeRecord,
        staged_node: NodeRecord,
    ) -> (tempfile::TempDir, Connection, PlanCounts) {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("index.db");
        let staging_path = dir.path().join("staging-rust.db");
        let mut live = open_staging(&live_path).unwrap();
        live.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
            [],
        )
        .unwrap();
        apply_diff(&mut live, &Diff { upsert_nodes: vec![live_node], ..Default::default() }).unwrap();
        let mut staging = open_staging(&staging_path).unwrap();
        apply_diff(&mut staging, &Diff { upsert_nodes: vec![staged_node], ..Default::default() }).unwrap();
        let planned = plan(
            &mut staging,
            live_path.to_str().unwrap(),
            "rust",
            &SignatureText { version: "model" },
            true,
        )
        .unwrap();
        drop(staging);
        swap(&mut live, &staging_path, None, &bookkeeping(&HashSet::new())).unwrap();
        (dir, live, planned.counts)
    }

    /// A node whose only change is an alias is re-swapped, and live ends with
    /// staging's suffix rows. Control: drop `qualified_suffixes` from
    /// `plan_attached`'s child-table loop (upsert count 0, old `S::read`
    /// stays), or from `swap_attached`'s delete loop or its insert (rows
    /// duplicated or missing).
    #[test]
    fn a_swap_carries_an_alias_only_change() {
        let (_dir, live, counts) = swap_one(trait_impl_method("m", "S"), trait_impl_method("m", "T"));

        assert_eq!(counts.upsert_nodes, 1, "the alias change alone marks the node upserted");
        assert_eq!(
            column(&live, "SELECT suffix FROM qualified_suffixes ORDER BY suffix"),
            vec!["<S as Read>::read", "T::read", "m::T::read"]
        );
    }

    /// A path change reaches live's `nodes.qualifiedPath`. Control: drop
    /// `qualifiedPath` from `NODE_COLUMNS` (live keeps `m`'s path).
    #[test]
    fn a_swap_carries_a_path_change_into_the_node_row() {
        let (_dir, live, _counts) = swap_one(trait_impl_method("m", "S"), trait_impl_method("n", "S"));

        let stored = column(&live, "SELECT qualifiedPath FROM nodes WHERE id = 'read'").remove(0);
        assert!(stored.starts_with("n\u{1f}"), "{stored:?}");
    }

    /// An unchanged node with a path is not re-swapped.
    #[test]
    fn an_unchanged_node_with_a_path_is_left_alone() {
        let (_dir, live, counts) = swap_one(trait_impl_method("m", "S"), trait_impl_method("m", "S"));

        assert_eq!(counts, PlanCounts::default());
        assert_eq!(column(&live, "SELECT suffix FROM qualified_suffixes ORDER BY suffix").len(), 3);
    }

    /// A `qualifiedName`-keyed placeholder for `a::T.f`, its key path either
    /// `a`, `::T`, `.f` (`split`) or `a`, `::T.f`; both join to the same key.
    fn keyed_placeholder(split: bool) -> NodeRecord {
        let mut node = NodeRecord::new("p1", "Module", "f", "a.rs#f", "src/b.rs", "rust");
        node.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
        node.target = Some(crate::model::PlaceholderTargetRecord {
            scope_kind: "file".to_string(),
            scope: "src/a.rs".to_string(),
            key_kind: "qualifiedName".to_string(),
            key: "a::T.f".to_string(),
            from_container: None,
            key_path: Some(if split {
                qpath("a", &[("::", "T"), (".", "f")])
            } else {
                qpath("a", &[("::", "T.f")])
            }),
            also_scopes: Vec::new(),
            scope_path: None,
        });
        node
    }

    /// A placeholder whose only change is its `keyPath` is re-swapped, and
    /// live ends with staging's. Control: drop `keyPath` from
    /// `TARGET_COLUMNS` (upsert count 0, live keeps the old path).
    #[test]
    fn a_swap_carries_a_key_path_only_change() {
        let (_dir, live, counts) = swap_one(keyed_placeholder(false), keyed_placeholder(true));

        assert_eq!(counts.upsert_nodes, 1, "the keyPath change alone marks the placeholder upserted");
        assert_eq!(
            column(&live, "SELECT keyPath FROM placeholder_targets WHERE nodeId = 'p1'"),
            vec!["a\u{1f}::\u{1f}T\u{1f}.\u{1f}f"]
        );
    }

    /// `p1`, a placeholder for `record` waiting at the container `app::storage`.
    fn scoped_placeholder(scope_path: Option<g_mesh_base::protocol::types::QualifiedPath>) -> NodeRecord {
        let mut node = NodeRecord::new("p1", "Module", "record", "a.rs#record", "src/b.rs", "rust");
        node.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
        node.target = Some(crate::model::PlaceholderTargetRecord {
            scope_kind: "container".to_string(),
            scope: "app::storage".to_string(),
            key_kind: "name".to_string(),
            key: "record".to_string(),
            from_container: None,
            key_path: None,
            also_scopes: Vec::new(),
            scope_path,
        });
        node
    }

    /// A placeholder whose only change is its `scopePath` is re-swapped, and
    /// live ends with staging's. Control: drop `scopePath` from
    /// `TARGET_COLUMNS` (upsert count 0, live keeps no path).
    #[test]
    fn a_swap_carries_a_scope_path_only_change() {
        let (_dir, live, counts) =
            swap_one(scoped_placeholder(None), scoped_placeholder(Some(qpath("app", &[("::", "storage")]))));

        assert_eq!(counts.upsert_nodes, 1, "the scopePath change alone marks the placeholder upserted");
        assert_eq!(
            column(&live, "SELECT scopePath FROM placeholder_targets WHERE nodeId = 'p1'"),
            vec!["app\u{1f}::\u{1f}storage"]
        );
    }

    /// The swap replaces the swapped language's `scope_aliases` rows with
    /// staging's and leaves another language's rows. Controls: drop the
    /// DELETE (the stale `rust` row stays); drop the INSERT (live has no
    /// `rust` row); make the DELETE ignore the language (the `python` row
    /// goes).
    #[test]
    fn a_swap_replaces_the_languages_scope_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("index.db");
        let staging_path = dir.path().join("staging-rust.db");
        let mut live = open_staging(&live_path).unwrap();
        live.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
            [],
        )
        .unwrap();
        let alias =
            "INSERT INTO scope_aliases (language, scope, scopePath, resolved) VALUES (?1, ?2, 'p', ?3)";
        live.execute(alias, params!["rust", "old::scope", "old::target"]).unwrap();
        live.execute(alias, params!["python", "py::scope", "py::target"]).unwrap();
        let mut staging = open_staging(&staging_path).unwrap();
        apply_diff(&mut staging, &Diff::default()).unwrap();
        staging.execute(alias, params!["rust", "new::scope", "new::target"]).unwrap();
        plan(&mut staging, live_path.to_str().unwrap(), "rust", &SignatureText { version: "model" }, true)
            .unwrap();
        drop(staging);
        swap(&mut live, &staging_path, None, &bookkeeping(&HashSet::new())).unwrap();

        assert_eq!(
            column(&live, "SELECT language || ' ' || scope || ' ' || resolved FROM scope_aliases ORDER BY 1"),
            vec!["python py::scope py::target", "rust new::scope new::target"]
        );
    }

    /// A swept placeholder takes any suffix rows under its id with it.
    /// Control: drop the `qualified_suffixes` delete from
    /// `delete_placeholders` (the row remains).
    #[test]
    fn deleting_a_kept_placeholder_takes_its_suffix_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open_staging(&dir.path().join("index.db")).unwrap();
        let mut placeholder = NodeRecord::new("p1", "Module", "f", "a.rs#f", "src/b.rs", "rust");
        placeholder.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
        apply_diff(&mut conn, &Diff { upsert_nodes: vec![placeholder], ..Default::default() }).unwrap();
        conn.execute("INSERT INTO qualified_suffixes (suffix, nodeId) VALUES ('x::f', 'p1')", []).unwrap();

        assert_eq!(delete_placeholders(&mut conn, "rust", &["p1".to_string()]).unwrap(), 1);
        assert!(column(&conn, "SELECT suffix FROM qualified_suffixes").is_empty());
    }

    /// `p1`, an unresolved import waiting at `generated/a` and also at
    /// `also`.
    fn also_placeholder(also: &[&str]) -> NodeRecord {
        let mut node = NodeRecord::new("p1", "Module", "@env/a", "@env/a", "src/b.rs", "rust");
        node.native_kind = Some("resolved_module".to_string());
        node.target = Some(crate::model::PlaceholderTargetRecord {
            scope_kind: "file".to_string(),
            scope: "generated/a".to_string(),
            key_kind: "name".to_string(),
            key: "*".to_string(),
            from_container: None,
            key_path: None,
            also_scopes: also.iter().map(|scope| scope.to_string()).collect(),
            scope_path: None,
        });
        node
    }

    /// GM-676: a placeholder whose only change is its extra waiting scopes
    /// is re-swapped, and live ends with exactly staging's rows, the loss of
    /// every scope included. Controls: drop `placeholder_also_scopes` from
    /// `plan_attached`'s child-table loop (upsert count 0, live keeps
    /// `src/env.ts`); from `swap_attached`'s delete loop (the stale row
    /// stays); or its insert (live has no rows).
    #[test]
    fn a_swap_carries_an_also_scopes_only_change() {
        let (_dir, live, counts) =
            swap_one(also_placeholder(&["src/env.ts"]), also_placeholder(&["lib/env.ts", "src/env"]));

        assert_eq!(counts.upsert_nodes, 1, "the also-scope change alone marks the placeholder upserted");
        assert_eq!(
            column(&live, "SELECT scope FROM placeholder_also_scopes WHERE nodeId = 'p1' ORDER BY scope"),
            vec!["lib/env.ts", "src/env"]
        );

        let (_dir, live, counts) = swap_one(also_placeholder(&["src/env.ts"]), also_placeholder(&[]));
        assert_eq!(counts.upsert_nodes, 1, "losing every scope is a change");
        assert!(column(&live, "SELECT scope FROM placeholder_also_scopes").is_empty());

        let (_dir, live, counts) =
            swap_one(also_placeholder(&["src/env.ts"]), also_placeholder(&["src/env.ts"]));
        assert_eq!(counts, PlanCounts::default(), "unchanged");
        assert_eq!(column(&live, "SELECT scope FROM placeholder_also_scopes"), vec!["src/env.ts"]);
    }

    /// A swept placeholder takes any extra-scope rows under its id with it
    /// (only a `pending_symbol` is swept, so the row is seeded by hand, as
    /// for the suffix rows). Control: drop the `placeholder_also_scopes`
    /// delete from `delete_placeholders` (the row remains).
    #[test]
    fn deleting_a_kept_placeholder_takes_its_also_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open_staging(&dir.path().join("index.db")).unwrap();
        let mut placeholder = NodeRecord::new("p1", "Module", "f", "a.rs#f", "src/b.rs", "rust");
        placeholder.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
        apply_diff(&mut conn, &Diff { upsert_nodes: vec![placeholder], ..Default::default() }).unwrap();
        conn.execute("INSERT INTO placeholder_also_scopes (nodeId, scope) VALUES ('p1', 'src/env.ts')", [])
            .unwrap();

        assert_eq!(delete_placeholders(&mut conn, "rust", &["p1".to_string()]).unwrap(), 1);
        assert!(column(&conn, "SELECT scope FROM placeholder_also_scopes").is_empty());
    }

    /// `run`, calling `names` through untyped receivers.
    fn untyped_caller(names: &[&str]) -> NodeRecord {
        let mut node = NodeRecord::new("run", "Function", "run", "m::run", "src/a.rs", "rust");
        node.untyped_calls = names.iter().map(|name| name.to_string()).collect();
        node
    }

    /// A node whose only change is its untyped calls is re-swapped, and live
    /// ends with exactly staging's rows. Controls: drop `untyped_calls` from
    /// `plan_attached`'s child-table loop (upsert count 0, live keeps `m`);
    /// from `swap_attached`'s delete loop (the insert of `n` hits the primary
    /// key, or `m` stays); or its insert (live has no rows).
    #[test]
    fn a_swap_carries_an_untyped_calls_only_change() {
        let (_dir, live, counts) = swap_one(untyped_caller(&["m", "n"]), untyped_caller(&["n", "o"]));

        assert_eq!(counts.upsert_nodes, 1, "the untyped-call change alone marks the node upserted");
        assert_eq!(column(&live, "SELECT name FROM untyped_calls ORDER BY name"), vec!["n", "o"]);
    }

    /// Losing every untyped call is a change too, and leaves no rows.
    /// Control: drop `untyped_calls` from `plan_attached` (upsert count 0,
    /// both rows stay).
    #[test]
    fn a_swap_carries_the_loss_of_every_untyped_call() {
        let (_dir, live, counts) = swap_one(untyped_caller(&["m", "n"]), untyped_caller(&[]));

        assert_eq!(counts.upsert_nodes, 1);
        assert!(column(&live, "SELECT name FROM untyped_calls").is_empty());
    }

    /// An unchanged node with untyped calls is not re-swapped.
    #[test]
    fn an_unchanged_node_with_untyped_calls_is_left_alone() {
        let (_dir, live, counts) = swap_one(untyped_caller(&["m"]), untyped_caller(&["m"]));

        assert_eq!(counts, PlanCounts::default());
        assert_eq!(column(&live, "SELECT name FROM untyped_calls"), vec!["m"]);
    }

    /// A swept placeholder takes any untyped-call rows under its id with it.
    /// Control: drop the `untyped_calls` delete from `delete_placeholders`
    /// (the row remains).
    #[test]
    fn deleting_a_kept_placeholder_takes_its_untyped_call_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = open_staging(&dir.path().join("index.db")).unwrap();
        let mut placeholder = NodeRecord::new("p1", "Module", "f", "a.rs#f", "src/b.rs", "rust");
        placeholder.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
        apply_diff(&mut conn, &Diff { upsert_nodes: vec![placeholder], ..Default::default() }).unwrap();
        conn.execute("INSERT INTO untyped_calls (name, nodeId) VALUES ('m', 'p1')", []).unwrap();

        assert_eq!(delete_placeholders(&mut conn, "rust", &["p1".to_string()]).unwrap(), 1);
        assert!(column(&conn, "SELECT name FROM untyped_calls").is_empty());
    }

    /// Live holds `rust` and `go` facts and an import `a.rs -> b.rs`
    /// written `./b`; staging re-walks `rust` with that import now written
    /// `crate::b`, a changed `b.rs` with a new import `b.rs -> a.rs` written
    /// `super::a`, and
    /// `staged_facts`. Swaps and returns live.
    fn swap_imports_and_facts(staged_facts: Option<&str>) -> (tempfile::TempDir, Connection) {
        swap_imports_facts_and_paths(staged_facts, &["staged.json"])
    }

    /// [`swap_imports_and_facts`] with `staged_paths` as staging's watch
    /// paths for `rust`; live holds `live.json` for `rust` and `go.json`
    /// for `go`.
    fn swap_imports_facts_and_paths(
        staged_facts: Option<&str>,
        staged_paths: &[&str],
    ) -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("index.db");
        let staging_path = dir.path().join("staging-rust.db");
        let import = |id: &str, from: &str, to: &str, specifier: &str| {
            let mut edge = EdgeRecord::new(id, from, to, "IMPORTS", "tree-sitter", true);
            edge.specifier = Some(specifier.to_string());
            edge
        };

        let mut live = open_staging(&live_path).unwrap();
        live.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
            [],
        )
        .unwrap();
        apply_diff(
            &mut live,
            &Diff {
                upsert_nodes: vec![file_node("a.rs"), file_node("b.rs")],
                upsert_edges: vec![import("a->b", "file-a.rs", "file-b.rs", "./b")],
                ..Default::default()
            },
        )
        .unwrap();
        schema::set_resolution_facts(&live, "rust", Some("live facts"), &["live.json".to_string()]).unwrap();
        schema::set_resolution_facts(&live, "go", Some("go facts"), &["go.json".to_string()]).unwrap();

        let mut staging = open_staging(&staging_path).unwrap();
        // `b.rs` changed, so the swap takes its new edge.
        let mut changed_b = file_node("b.rs");
        changed_b.signature = Some("changed".to_string());
        apply_diff(
            &mut staging,
            &Diff {
                upsert_nodes: vec![file_node("a.rs"), changed_b],
                upsert_edges: vec![
                    import("a->b", "file-a.rs", "file-b.rs", "crate::b"),
                    import("b->a", "file-b.rs", "file-a.rs", "super::a"),
                ],
                ..Default::default()
            },
        )
        .unwrap();
        let staged_paths: Vec<String> = staged_paths.iter().map(|path| path.to_string()).collect();
        schema::set_resolution_facts(&staging, "rust", staged_facts, &staged_paths).unwrap();
        plan(&mut staging, live_path.to_str().unwrap(), "rust", &SignatureText { version: "model" }, true)
            .unwrap();
        drop(staging);
        swap(&mut live, &staging_path, None, &bookkeeping(&HashSet::new())).unwrap();
        (dir, live)
    }

    /// The swap carries each edge's `specifier`: a new edge's, and a change
    /// to the specifier alone.
    ///
    /// Control: drop `specifier` from `EDGE_COLUMNS` (both read NULL or the
    /// old value).
    #[test]
    fn a_swap_carries_the_edge_specifiers() {
        let (_dir, live) = swap_imports_and_facts(Some("staged facts"));
        assert_eq!(
            column(&live, "SELECT id || ' ' || coalesce(specifier, 'NULL') FROM edges ORDER BY id"),
            vec!["a->b crate::b", "b->a super::a"]
        );
    }

    /// The swap replaces the language's facts with staging's, and leaves
    /// another language's alone.
    #[test]
    fn a_swap_replaces_the_languages_resolution_facts() {
        let (_dir, live) = swap_imports_and_facts(Some("staged facts"));
        assert_eq!(schema::resolution_facts(&live, "rust").unwrap().as_deref(), Some("staged facts"));
        assert_eq!(schema::resolution_facts(&live, "go").unwrap().as_deref(), Some("go facts"));
    }

    /// A walk that reported no facts leaves the language with none: the old
    /// ones described rows the swap replaced.
    ///
    /// Control: drop the `DELETE FROM resolution_facts` in `swap_attached`
    /// (the live facts survive).
    #[test]
    fn a_swap_without_staged_facts_drops_the_languages_facts() {
        let (_dir, live) = swap_imports_and_facts(None);
        assert_eq!(schema::resolution_facts(&live, "rust").unwrap(), None);
        assert_eq!(schema::resolution_facts(&live, "go").unwrap().as_deref(), Some("go facts"));
    }

    /// The swap replaces the language's watch paths with staging's, leaves
    /// another language's alone, and a walk with no facts leaves the language
    /// with none.
    ///
    /// Control: drop the `INSERT INTO resolution_watch_paths` in
    /// `swap_attached` (the swapped language loses its paths) or its `DELETE`
    /// (`live.json` survives).
    #[test]
    fn a_swap_replaces_the_languages_watch_paths() {
        let (_dir, live) = swap_imports_facts_and_paths(Some("staged facts"), &["staged.json", "also.json"]);
        assert_eq!(schema::watch_paths(&live, "rust").unwrap(), vec!["also.json", "staged.json"]);
        assert_eq!(schema::watch_paths(&live, "go").unwrap(), vec!["go.json"]);

        let (_dir, live) = swap_imports_facts_and_paths(None, &["ignored.json"]);
        assert!(schema::watch_paths(&live, "rust").unwrap().is_empty(), "no staged facts, no paths");
        assert_eq!(schema::watch_paths(&live, "go").unwrap(), vec!["go.json"]);
    }

    /// GM-546: live holds `a.rs -> app.rs`; staging re-walks `rust` with the
    /// same three `File` nodes, unchanged, and that import moved to
    /// `app2.rs`, which existed already (a resolution config change). Edge
    /// ids include the target, so the two edges have different ids and
    /// `app.rs` survives. Swaps and returns live.
    fn swap_a_retargeted_import() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("index.db");
        let staging_path = dir.path().join("staging-rust.db");
        let import =
            |id: &str, to: &str| EdgeRecord::new(id, "file-a.rs", to, "IMPORTS", "tree-sitter", true);
        let nodes = || vec![file_node("a.rs"), file_node("app.rs"), file_node("app2.rs")];

        let mut live = open_staging(&live_path).unwrap();
        live.execute(
            "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
            [],
        )
        .unwrap();
        apply_diff(
            &mut live,
            &Diff {
                upsert_nodes: nodes(),
                upsert_edges: vec![import("a->app", "file-app.rs")],
                ..Default::default()
            },
        )
        .unwrap();

        let mut staging = open_staging(&staging_path).unwrap();
        apply_diff(
            &mut staging,
            &Diff {
                upsert_nodes: nodes(),
                upsert_edges: vec![import("a->app2", "file-app2.rs")],
                ..Default::default()
            },
        )
        .unwrap();
        plan(&mut staging, live_path.to_str().unwrap(), "rust", &SignatureText { version: "model" }, true)
            .unwrap();
        drop(staging);
        swap(&mut live, &staging_path, None, &bookkeeping(&HashSet::new())).unwrap();
        (dir, live)
    }

    /// An unchanged node's syntactic edge the walk moved to another, still
    /// existing target is deleted: its id is not in staging.
    ///
    /// Control: in `plan_delete_edges` use `NOT {target_survives}` again
    /// instead of the `dropped` closure (the old edge stays).
    #[test]
    fn a_retargeted_syntactic_edge_of_an_unchanged_node_is_deleted() {
        let (_dir, live) = swap_a_retargeted_import();
        assert_eq!(column(&live, "SELECT id FROM edges WHERE toId = 'file-app.rs'"), Vec::<String>::new());
    }

    /// The staged edge that took its place is taken.
    ///
    /// Control: revert the `d` predicate of `plan_upsert_edges` to
    /// `NOT {dropped_survives}` (`a.rs` has no import left).
    #[test]
    fn the_retargeted_edge_of_an_unchanged_node_is_taken_from_staging() {
        let (_dir, live) = swap_a_retargeted_import();
        assert_eq!(
            column(&live, "SELECT id || ' ' || source FROM edges WHERE toId = 'file-app2.rs'"),
            vec!["a->app2 syntactic"]
        );
    }

    // -----------------------------------------------------------------
    // The vectors are written on the swap's transaction.
    // -----------------------------------------------------------------

    fn vector_ids_and_versions(conn: &Connection) -> Vec<String> {
        column(conn, "SELECT nodeId || ':' || embeddingVersion FROM vectors ORDER BY nodeId")
    }

    /// Storage keeps a vector's bytes whatever its width.
    const VECTOR: [f32; 4] = [0.0; 4];

    fn a_vector(conn: &Connection, id: &str, version: &str) {
        crate::storage::vectors::insert(conn, id, &VECTOR, version).unwrap();
    }

    /// A swap that fails in its bookkeeping, after the vectors are written,
    /// leaves no vector: the `VectorWrite` ran on the swap's transaction and
    /// rolled back with it. `ran` keeps the check from passing because the
    /// write never happened.
    /// Control: move `vectors.write(&tx)` after `tx.commit()` in
    /// `swap_attached` (the write never runs on a failed swap: `ran` is false).
    #[test]
    fn a_swap_that_fails_after_its_vector_write_rolls_the_vectors_back() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();
        live.execute_batch(
            "CREATE TRIGGER fail_swap BEFORE INSERT ON language_state BEGIN SELECT RAISE(ABORT, 'forced'); END;",
        )
        .unwrap();
        let ran = std::cell::Cell::new(false);
        let write = |conn: &Connection| {
            a_vector(conn, "a1", "model");
            ran.set(true);
        };

        swap(&mut live, &staging_path, Some(&write), &bookkeeping(&HashSet::new()))
            .expect_err("the trigger fails the swap");

        assert!(ran.get(), "the vector write runs before the failing bookkeeping");
        assert!(vector_ids_and_versions(&live).is_empty(), "the vector rolled back with the swap");
        assert_eq!(
            column(&live, "SELECT signature FROM nodes WHERE id = 'a1'"),
            vec!["fn a()"],
            "the rows rolled back too"
        );
    }

    /// The `VectorWrite` gets the swap's own transaction after the row
    /// changes: it reads the staged signature of `a1`, no longer sees the
    /// deleted `d1`, and finds the stale vectors (of `a1`, whose text
    /// changed, and of `d1`) already gone; what it writes commits with the
    /// swap, beside the unchanged `c1`'s kept vector.
    /// Control: move `vectors.write(&tx)` in `swap_attached` before the
    /// deletes (it sees `fn a()`, `d1` and the stale vectors).
    #[test]
    fn the_vector_write_sees_the_swapped_rows_and_commits_with_them() {
        let (_dir, mut live, staging_path, _plan) = planned_reindex();
        for id in ["a1", "c1", "d1"] {
            a_vector(&live, id, "old");
        }
        let seen = std::cell::RefCell::new(None);
        let write = |conn: &Connection| {
            *seen.borrow_mut() = Some((
                column(conn, "SELECT signature FROM nodes WHERE id IN ('a1', 'd1') ORDER BY id"),
                vector_ids_and_versions(conn),
            ));
            a_vector(conn, "a1", "model");
        };

        swap(&mut live, &staging_path, Some(&write), &bookkeeping(&HashSet::new())).unwrap();

        let (signatures, vectors) = seen.into_inner().expect("the swap calls the vector write");
        assert_eq!(signatures, vec!["fn a(x: u32)"], "the staged a1, and no d1");
        assert_eq!(vectors, vec!["c1:old"], "the stale vectors were deleted first");
        assert_eq!(vector_ids_and_versions(&live), vec!["a1:model", "c1:old"]);
    }

    // -----------------------------------------------------------------
    // `plan_embeddings`: which upserted nodes are owed a vector.
    // -----------------------------------------------------------------

    /// Every node below is upserted (its row differs); only `edited`'s text
    /// changes. Live vectors are tagged "model" unless named otherwise.
    /// - `same`: moved, same text, live vector -> kept (not owed, unchanged).
    /// - `unvectored`: moved, same text, no live vector -> owed.
    /// - `older`: moved, same text, a vector of another model -> owed, its
    ///   text unchanged.
    /// - `edited`: new signature, live vector -> owed, text changed.
    /// - `bare`: no text on either side, but a live vector -> text changed
    ///   (the swap deletes the vector), not owed.
    /// - `fresh`: new -> owed.
    ///
    /// Controls: drop the `live_version != rule.embedding_version()` arm of
    /// `owed` (`older` and `unvectored` are not owed); drop the
    /// `staged_text.is_none() && live_version.is_some()` arm (`bare` is not
    /// recorded as changed).
    #[test]
    fn the_plan_owes_a_vector_to_new_changed_and_unvectored_nodes_only() {
        let dir = tempfile::tempdir().unwrap();
        let live_path = dir.path().join("index.db");
        let staging_path = dir.path().join("staging-rust.db");
        let at = |id: &str, signature: Option<&str>, line: i64| {
            let mut node = NodeRecord::new(id, "Function", id, id, "a.rs", "rust");
            node.signature = signature.map(str::to_string);
            node.start_line = line;
            node
        };
        let mut live = open_staging(&live_path).unwrap();
        apply_diff(
            &mut live,
            &Diff {
                upsert_nodes: vec![
                    at("same", Some("fn same()"), 1),
                    at("unvectored", Some("fn unvectored()"), 1),
                    at("older", Some("fn older()"), 1),
                    at("edited", Some("fn edited()"), 1),
                    at("bare", None, 1),
                ],
                ..Default::default()
            },
        )
        .unwrap();
        for (id, version) in
            [("same", "model"), ("older", "older-model"), ("edited", "model"), ("bare", "model")]
        {
            a_vector(&live, id, version);
        }
        drop(live);
        let mut staging = open_staging(&staging_path).unwrap();
        apply_diff(
            &mut staging,
            &Diff {
                upsert_nodes: vec![
                    at("same", Some("fn same()"), 2),
                    at("unvectored", Some("fn unvectored()"), 2),
                    at("older", Some("fn older()"), 2),
                    at("edited", Some("fn edited(x: u8)"), 2),
                    at("bare", None, 2),
                    at("fresh", Some("fn fresh()"), 2),
                ],
                ..Default::default()
            },
        )
        .unwrap();

        let planned = plan(
            &mut staging,
            live_path.to_str().unwrap(),
            "rust",
            &SignatureText { version: "model" },
            true,
        )
        .unwrap();

        assert_eq!(planned.counts.upsert_nodes, 6, "every node is upserted");
        let mut owed: Vec<&str> = planned.to_embed.upsert_nodes.iter().map(|node| node.id.as_str()).collect();
        owed.sort_unstable();
        assert_eq!(owed, vec!["edited", "fresh", "older", "unvectored"]);
        assert_eq!(column(&staging, "SELECT id FROM plan_text_changed ORDER BY id"), vec!["bare", "edited"]);
    }
}
