use super::*;
use crate::model::{EdgeRecord, NodeRecord, PlaceholderTargetRecord};
use crate::storage::schema;
use crate::storage::write::apply_diff;

/// The rules the bundled plugins declare, read from the checked-in
/// manifests as the daemon reads them (`plugins/rust/plugin.toml` and
/// `plugins/typescript/plugin.toml` set `[plugin.reexports]
/// named_shadows_glob`, `plugins/python/plugin.toml` sets
/// `later_import_binds`, Go sets neither), so the tests below link as the
/// daemon would.
fn bundled_rules() -> LinkRules {
    static RULES: std::sync::OnceLock<LinkRules> = std::sync::OnceLock::new();
    RULES
        .get_or_init(|| {
            use crate::plugin_manifest::{link_rules, read_manifest};
            let plugins = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins");
            let manifests: Vec<_> = ["rust", "typescript", "python", "go"]
                .iter()
                .map(|language| read_manifest(&plugins.join(language)).unwrap())
                .collect();
            link_rules(&manifests)
        })
        .clone()
}

/// Glob shadowing for Rust and TypeScript and no rule for Python, whose rows
/// then sit side by side with no winner.
fn glob_shadowing_only() -> LinkRules {
    LinkRules::with_named_shadows_glob(["rust", "typescript"])
}

/// [`super::link_all`] under [`bundled_rules`]. Shadows the glob import.
fn link_all(conn: &mut Connection) -> Result<LinkSummary> {
    super::link_all(conn, &bundled_rules())
}

/// [`super::link_diff`] under [`bundled_rules`]. Shadows the glob import.
fn link_diff(conn: &mut Connection, diff: &Diff) -> Result<LinkSummary> {
    super::link_diff(conn, diff, &bundled_rules())
}

fn setup() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    // On, so that an edge left pointing at a node that is not there - the
    // exact failure this module exists to prevent - is a hard error here
    // rather than a silently dangling row.
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    schema::apply(&conn).unwrap();
    conn
}

/// The replacement for GM-367's pinning test, which asserted that this
/// filter and the lookups' differed by exactly `external_module`. GM-372
/// removed the difference (see [`is_declaration`]), so what is worth
/// pinning is no longer the size of a gap between two lists - there is
/// one list now - but that the linker actually refuses every kind on it,
/// through the SQL the candidate lookup really runs.
///
/// Each kind gets a `public` node in the target file under the name the
/// placeholder is waiting for, which is the strongest form of the trap: a
/// visible, exactly-named, kind-compatible row that a `REFERENCES` edge
/// would land on if the `nativeKind` filter did not stop it. No shipped
/// plugin emits an import record `public` - they are all `file`-visible
/// and containerless, which is why nothing has ever landed on one - but
/// that is the plugins' convention and this is core's rule, so the test
/// states core's.
///
/// `external_module` is the arm that fails without GM-372's change; the
/// other four fail without the filter at all. The control is the test
/// below.
#[test]
fn no_kind_the_lookups_refuse_can_be_linked_onto() {
    for kind in NON_DECLARATION_NATIVE_KINDS {
        let mut conn = setup();
        let mut trap = symbol("target.ts", "mutate", MODULE_KIND, true);
        trap.id = format!("trap:{kind}");
        trap.native_kind = Some(kind.to_string());
        apply_diff(
            &mut conn,
            &Diff {
                upsert_nodes: vec![symbol("caller.ts", "run", "Function", true), trap],
                ..Default::default()
            },
        )
        .unwrap();
        let edge = seed_usage(&mut conn, "Function:caller.ts:run", "REFERENCES", "target.ts", "mutate");

        let summary = link_all(&mut conn).unwrap();

        assert_eq!(summary, LinkSummary::default(), "a {kind} row is not a declaration to link onto");
        assert_eq!(
            edge_target(&conn, &edge),
            ("pending:caller.ts:target.ts#mutate".to_string(), false),
            "the {kind} row must leave the usage edge on its placeholder, unresolved"
        );
    }
}

/// The control for the test above: the same fixture with the `nativeKind`
/// taken off. A `Module` node is a perfectly good target for a
/// `REFERENCES` edge - a TS namespace is one - so this links in both
/// arms, which is what shows the refusals above come from the kind list
/// and not from the node's kind, its visibility, or the fixture being
/// unlinkable in the first place.
#[test]
fn a_module_that_is_not_an_address_is_still_linked_onto() {
    let mut conn = setup();
    let mut declaration = symbol("target.ts", "mutate", MODULE_KIND, true);
    declaration.id = "Module:target.ts:mutate".to_string();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![symbol("caller.ts", "run", "Function", true), declaration],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "REFERENCES", "target.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Module:target.ts:mutate".to_string(), true));
}

/// The other half of GM-372, and the direction that is easy to miss:
/// excluding a kind from the candidate set does not only withhold edges,
/// it lets one *land*. A file that both declares `mutate` and imports a
/// package spelled `mutate` offered two candidates to a `REFERENCES`
/// edge, and "several candidates" is a refusal (contract step 4) - so
/// before this change the import record cost the real declaration its
/// edge. Now there is one candidate and it is the right one.
#[test]
fn an_import_record_no_longer_makes_a_name_ambiguous() {
    let mut conn = setup();
    let mut import_record = symbol("target.ts", "mutate", MODULE_KIND, true);
    import_record.id = "external:target.ts:mutate".to_string();
    import_record.native_kind = Some(g_mesh_wire::native_kind::EXTERNAL_MODULE_NATIVE_KIND.to_string());
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("target.ts", "mutate", "Function", true),
                import_record,
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "REFERENCES", "target.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(
        edge_target(&conn, &edge),
        ("Function:target.ts:mutate".to_string(), true),
        "the declaration answers; the import record of the same name is not a rival candidate"
    );
}

fn symbol(file: &str, name: &str, kind: &str, exported: bool) -> NodeRecord {
    let mut node = NodeRecord::new(format!("{kind}:{file}:{name}"), kind, name, name, file, "typescript");
    // Both fields, kept in lockstep by hand here the same way every
    // other `NodeRecord` constructor in this codebase has to - see
    // `NodeRecord.exported`'s own doc comment on why the database no
    // longer can disagree with `visibility`, but this in-memory struct
    // still technically could if only one of the two were set.
    node.exported = exported;
    node.visibility = if exported { "public" } else { "file" }.to_string();
    node
}

/// A `placeholder_targets` row as a plugin states it (`fromFile` is not
/// part of it: `apply_diff` fills that from the placeholder's own file).
fn target(
    scope_kind: &str,
    scope: &str,
    key_kind: &str,
    key: &str,
    from: Option<&str>,
) -> PlaceholderTargetRecord {
    PlaceholderTargetRecord {
        scope_kind: scope_kind.to_string(),
        scope: scope.to_string(),
        key_kind: key_kind.to_string(),
        key: key.to_string(),
        from_container: from.map(str::to_string),
        key_path: None,
        also_scopes: Vec::new(),
        scope_path: None,
    }
}

/// The plugin's own shape for a pending symbol: `filePath` is the
/// *importing* file (that is where the usage is written), and its target
/// is the export it is waiting for. `qualifiedName` still spells the v1
/// `<file>#<name>` address, as the TS plugin still sends it - nothing in
/// the linker reads it any more; the target is the address.
fn placeholder_node(importer: &str, target_file: &str, name: &str) -> NodeRecord {
    let mut node = NodeRecord::new(
        format!("pending:{importer}:{target_file}#{name}"),
        MODULE_KIND,
        name,
        format!("{target_file}#{name}"),
        importer,
        "typescript",
    );
    node.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
    node.target = Some(target(SCOPE_FILE, target_file, KEY_NAME, name, None));
    node
}

/// The plugin's own shape for a re-export: it lives in the file that
/// *publishes* `published` (its `name`), and targets the name the file it
/// forwards to exports (`export { mutate as change } from "./target"` in
/// `index.ts` is `reexport_node("index.ts", "change", "target.ts",
/// "mutate")`) - the same split `protocol::types`' legacy derivation
/// makes.
fn reexport_node(file: &str, published: &str, target_file: &str, exported: &str) -> NodeRecord {
    let mut node = NodeRecord::new(
        format!("reexport:{file}:{target_file}#{exported}"),
        MODULE_KIND,
        published,
        format!("{target_file}#{exported}"),
        file,
        "typescript",
    );
    node.native_kind = Some(REEXPORT_NATIVE_KIND.to_string());
    node.target = Some(target(SCOPE_FILE, target_file, KEY_NAME, exported, None));
    node
}

/// `export * from "./target"` in `file`: it publishes every name the
/// target exports, so neither end of the address can be spelled out.
fn reexport_all(file: &str, target: &str) -> NodeRecord {
    reexport_node(file, REEXPORT_ALL_NAME, target, REEXPORT_ALL_NAME)
}

fn usage_edge(from: &str, kind: &str, placeholder: &NodeRecord) -> EdgeRecord {
    usage_edge_from(from, kind, placeholder, "tree-sitter")
}

fn usage_edge_from(from: &str, kind: &str, placeholder: &NodeRecord, source: &str) -> EdgeRecord {
    EdgeRecord::new(
        format!("edge:{from}:{kind}:{}", placeholder.id),
        from,
        placeholder.id.clone(),
        kind,
        source,
        false,
    )
}

/// `caller` (a symbol already in the index) uses `name` imported from
/// `target`, via a `kind` edge onto a fresh placeholder. The importing
/// file is read back out of the caller's id, which `symbol` builds as
/// `<kind>:<file>:<name>`.
fn seed_usage(conn: &mut Connection, caller: &str, kind: &str, target: &str, name: &str) -> String {
    let importer = caller.split(':').nth(1).expect("a caller id is <kind>:<file>:<name>");
    let placeholder = placeholder_node(importer, target, name);
    let edge = usage_edge(caller, kind, &placeholder);
    let edge_id = edge.id.clone();
    apply_diff(
        conn,
        &Diff { upsert_nodes: vec![placeholder], upsert_edges: vec![edge], ..Default::default() },
    )
    .unwrap();
    edge_id
}

fn edge_target(conn: &Connection, edge_id: &str) -> (String, bool) {
    conn.query_row("SELECT toId, resolved FROM edges WHERE id = ?1", params![edge_id], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })
    .unwrap()
}

/// Which layer last answered for an edge - the other half of what a
/// semantic upgrade changes about a row.
fn edge_source(conn: &Connection, edge_id: &str) -> String {
    conn.query_row("SELECT source FROM edges WHERE id = ?1", params![edge_id], |row| row.get(0)).unwrap()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).unwrap()
}

/// One caller in `caller.ts` and one exported `mutate` in `target.ts`,
/// which is the whole bug in miniature.
fn seed_caller_and_target(conn: &mut Connection) {
    apply_diff(
        conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("target.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn a_pending_call_becomes_an_edge_onto_the_exported_function() {
    let mut conn = setup();
    seed_caller_and_target(&mut conn);
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");

    let summary = link_all(&mut conn).unwrap();

    assert_eq!(summary, LinkSummary { linked_edges: 1 });
    assert_eq!(
        edge_target(&conn, &edge),
        ("Function:target.ts:mutate".to_string(), true),
        "the call must land on the real function, and say so"
    );
}

/// The placeholder survives on purpose - a later edit to the same file
/// can add another usage edge onto it, and a deleted node would leave
/// that edge pointing at nothing.
#[test]
fn the_placeholder_survives_being_linked_away() {
    let mut conn = setup();
    seed_caller_and_target(&mut conn);
    seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");

    link_all(&mut conn).unwrap();

    assert_eq!(count(&conn, "nodes"), 3, "the placeholder row must outlive the edge that was hanging on it");
}

#[test]
fn a_symbol_the_target_does_not_export_is_left_unresolved() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                // Same name, same file - but private to it.
                symbol("target.ts", "mutate", "Function", false),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");

    let summary = link_all(&mut conn).unwrap();

    assert_eq!(summary, LinkSummary::default());
    assert!(!edge_target(&conn, &edge).1, "nothing was confirmed, so nothing is resolved");
}

#[test]
fn a_target_file_that_is_not_in_the_index_stays_a_placeholder() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff { upsert_nodes: vec![symbol("caller.ts", "run", "Function", true)], ..Default::default() },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "generated.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert_eq!(edge_target(&conn, &edge).0, "pending:caller.ts:generated.ts#mutate");
}

/// A `CALLS` edge is Function -> Function; an exported type of the same
/// name is not a thing you can call, so the edge waits rather than
/// landing on it.
#[test]
fn a_call_does_not_link_to_a_non_function_export() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("target.ts", "Shape", "Type", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "Shape");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert!(!edge_target(&conn, &edge).1);
}

/// The `find_implementations` case: a class in one file implementing an
/// interface imported from another.
#[test]
fn a_supertype_edge_links_to_the_exported_type() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("laser.ts", "LaserTrails", "Type", true),
                symbol("trail.ts", "Trail", "Type", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Type:laser.ts:LaserTrails", "SUPERTYPE_OF", "trail.ts", "Trail");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Type:trail.ts:Trail".to_string(), true));
}

/// One placeholder, two usages of different kinds, two different targets:
/// the class is what gets referenced, the function is what gets called.
#[test]
fn each_edge_kind_picks_the_export_that_fits_it() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("target.ts", "Widget", "Function", true),
                symbol("target.ts", "Widget", "Type", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let calls = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "Widget");
    let references = seed_usage(&mut conn, "Function:caller.ts:run", "SUPERTYPE_OF", "target.ts", "Widget");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 2 });
    assert_eq!(edge_target(&conn, &calls).0, "Function:target.ts:Widget");
    assert_eq!(edge_target(&conn, &references).0, "Type:target.ts:Widget");
}

/// A `SUPERTYPE_OF` placeholder with only a `Function` candidate links to
/// it: a trait-impl method's edge to the trait method it implements.
/// Control: set `SUPERTYPE_OF`'s accepted kinds back to `["Type"]` in
/// `LINKABLE_EDGE_KINDS` (the edge stays unresolved).
#[test]
fn a_supertype_edge_links_to_a_function_when_no_type_fits() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("impl.rs", "area", "Function", true),
                symbol("shape.rs", "area", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:impl.rs:area", "SUPERTYPE_OF", "shape.rs", "area");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:shape.rs:area".to_string(), true));
}

/// With both a `Type` and a `Function` candidate, `SUPERTYPE_OF` still
/// links to the `Type`, so every placeholder that linked to a type keeps
/// that link. Control: accept `["Function", "Type"]`, or pool every
/// accepted kind's candidates instead of taking the first non-empty kind
/// (ambiguous, unresolved).
#[test]
fn a_supertype_edge_prefers_a_type_over_a_same_named_function() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("impl.rs", "Square", "Type", true),
                symbol("shape.rs", "Shape", "Type", true),
                symbol("shape.rs", "Shape", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Type:impl.rs:Square", "SUPERTYPE_OF", "shape.rs", "Shape");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Type:shape.rs:Shape".to_string(), true));
}

/// A `REFERENCES` edge takes any kind of export - which is exactly why it
/// has to refuse when there are two of them.
#[test]
fn an_ambiguous_reference_is_left_unresolved() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("target.ts", "Widget", "Function", true),
                symbol("target.ts", "Widget", "Type", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "REFERENCES", "target.ts", "Widget");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert!(!edge_target(&conn, &edge).1, "a missing edge beats a wrong one");
}

#[test]
fn linking_twice_changes_nothing_the_second_time() {
    let mut conn = setup();
    seed_caller_and_target(&mut conn);
    seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert_eq!(count(&conn, "edges"), 1);
}

/// Several files calling the same exported symbol each have their own
/// placeholder (ids are per importing file), and all of them land.
#[test]
fn every_importer_is_linked_onto_the_one_definition() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("a.ts", "run", "Function", true),
                symbol("b.ts", "run", "Function", true),
                symbol("target.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    seed_usage(&mut conn, "Function:a.ts:run", "CALLS", "target.ts", "mutate");
    seed_usage(&mut conn, "Function:b.ts:run", "CALLS", "target.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 2 });
    let callers: Vec<String> = conn
        .prepare("SELECT fromId FROM edges WHERE toId = 'Function:target.ts:mutate' ORDER BY fromId")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(callers, vec!["Function:a.ts:run", "Function:b.ts:run"]);
}

/// The scoped pass must see the placeholders in the diff it is handed,
/// without a whole-index scan.
#[test]
fn a_diff_links_the_usages_it_brought_with_it() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff { upsert_nodes: vec![symbol("target.ts", "mutate", "Function", true)], ..Default::default() },
    )
    .unwrap();

    let placeholder = placeholder_node("caller.ts", "target.ts", "mutate");
    let edge = usage_edge("Function:caller.ts:run", "CALLS", &placeholder);
    let edge_id = edge.id.clone();
    let diff = Diff {
        upsert_nodes: vec![symbol("caller.ts", "run", "Function", true), placeholder],
        upsert_edges: vec![edge],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge_id).0, "Function:target.ts:mutate");
}

/// The cross-file half: a caller indexed while the symbol it calls did
/// not exist yet gets linked when that symbol finally shows up, rather
/// than waiting for the caller to be edited again.
#[test]
fn adding_an_export_links_the_usages_that_were_waiting_for_it() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff { upsert_nodes: vec![symbol("caller.ts", "run", "Function", true)], ..Default::default() },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default(), "nothing exports it yet");

    let diff =
        Diff { upsert_nodes: vec![symbol("target.ts", "mutate", "Function", true)], ..Default::default() };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:target.ts:mutate".to_string(), true));
}

/// The reason placeholders are kept: a second usage in an already-linked
/// file arrives on its own, with the (unchanged) placeholder nowhere in
/// the diff, and still has to be linked.
#[test]
fn a_new_usage_of_an_already_linked_placeholder_is_linked_too() {
    let mut conn = setup();
    seed_caller_and_target(&mut conn);
    seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");
    link_all(&mut conn).unwrap();

    // A second function in the same file, calling the same import. The
    // placeholder it points at is unchanged, so the plugin does not
    // re-send it.
    let placeholder = placeholder_node("caller.ts", "target.ts", "mutate");
    let edge = usage_edge("Function:caller.ts:again", "CALLS", &placeholder);
    let edge_id = edge.id.clone();
    let diff = Diff {
        upsert_nodes: vec![symbol("caller.ts", "again", "Function", false)],
        upsert_edges: vec![edge],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge_id), ("Function:target.ts:mutate".to_string(), true));
}

/// A reindex resends a file's whole extraction with `resolved: false`,
/// which un-links every one of its edges - the next pass has to put them
/// back.
#[test]
fn a_full_reindex_of_the_importer_is_linked_again() {
    let mut conn = setup();
    seed_caller_and_target(&mut conn);
    let edge_id = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "target.ts", "mutate");
    link_all(&mut conn).unwrap();

    let placeholder = placeholder_node("caller.ts", "target.ts", "mutate");
    let diff = Diff {
        upsert_nodes: vec![
            symbol("caller.ts", "run", "Function", true),
            placeholder_node("caller.ts", "target.ts", "mutate"),
        ],
        upsert_edges: vec![usage_edge("Function:caller.ts:run", "CALLS", &placeholder)],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();
    assert!(!edge_target(&conn, &edge_id).1, "the resend reset it");

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge_id), ("Function:target.ts:mutate".to_string(), true));
}

// --- re-export chains -------------------------------------------------

/// The bug this whole chain-following exists for, in miniature: the
/// importer wrote `@pkg`, which resolves to the package's barrel, and the
/// function is one file further on.
#[test]
fn a_call_through_a_whole_module_reexport_lands_on_the_declaration() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("index.ts", "index.ts", "File", false),
                reexport_all("index.ts", "target.ts"),
                symbol("target.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:target.ts:mutate".to_string(), true));
}

#[test]
fn a_named_reexport_is_followed_to_the_file_that_declares_it() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_node("index.ts", "mutate", "target.ts", "mutate"),
                symbol("target.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, "Function:target.ts:mutate");
}

/// `export { mutate as change } from "./target"`: the importer knows the
/// published name, the target file only the original one, and the hop is
/// the only place the two are ever written down together.
#[test]
fn a_renaming_reexport_is_followed_under_the_name_the_target_declares() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_node("index.ts", "change", "target.ts", "mutate"),
                symbol("target.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "change");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, "Function:target.ts:mutate");
}

/// A barrel re-exporting a barrel, which real monorepos do: excalidraw's
/// own package entry points reach two hops deep.
#[test]
fn a_chain_of_barrels_is_followed_to_its_end() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_all("index.ts", "inner/index.ts"),
                reexport_node("inner/index.ts", "mutate", "inner/mutate.ts", "mutate"),
                symbol("inner/mutate.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, "Function:inner/mutate.ts:mutate");
}

/// A name a barrel both declares and re-exports is the barrel's own, as it
/// is in the language - the breadth-first walk answers from the shallowest
/// level that has anything.
#[test]
fn a_declaration_shadows_what_the_same_file_reexports() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("index.ts", "mutate", "Function", true),
                reexport_all("index.ts", "target.ts"),
                symbol("target.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, "Function:index.ts:mutate");
}

/// Two `export *` branches offering the same name: this pass calls it
/// ambiguous - a missing edge beats a wrong one, exactly as for a name one
/// file exports twice - and the semantic layer, which has the compiler's
/// own module resolution, settles it afterwards.
///
/// The two halves are asserted in order on purpose. The first is the
/// contract of the fast layer, which has to keep behaving exactly as it
/// did: whatever the checker later says, an index that has only been
/// through the structural pass must not claim to know which branch won.
#[test]
fn two_reexport_branches_offering_one_name_leave_the_edge_unresolved() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_all("index.ts", "a.ts"),
                reexport_all("index.ts", "b.ts"),
                symbol("a.ts", "mutate", "Function", true),
                symbol("b.ts", "mutate", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert!(!edge_target(&conn, &edge).1);
    assert_eq!(edge_source(&conn, &edge), "syntactic");

    // What the semantic pass answers, in the shape it answers it: the edge
    // re-sent under its own id, which
    // is why this needed no storage path of its own - `apply_diff`'s
    // ON CONFLICT rewrites the row in place.
    //
    // `a.ts` and not `b.ts` because that is what TypeScript's own module
    // resolution hands a consumer, measured rather than assumed (tsc /
    // tsserver 5.9.3 on exactly this fixture): `tsc --noEmit` reports the
    // TS2308 ambiguity against the *second* `export *`, a barrel-level
    // diagnostic, while `definition` at the importer's `mutate` returns
    // exactly one location - the first branch's - and swapping the two
    // statements swaps the answer. See semanticPass.ts's module comment.
    let upgrade = Diff {
        upsert_edges: vec![EdgeRecord::new(
            edge.clone(),
            "Function:caller.ts:run",
            "Function:a.ts:mutate",
            "CALLS",
            "ts-compiler",
            true,
        )],
        ..Default::default()
    };
    apply_diff(&mut conn, &upgrade).unwrap();

    // Nothing left for this pass to link: the edge no longer hangs on the
    // placeholder, so the two layers cannot fight over it.
    assert_eq!(link_diff(&mut conn, &upgrade).unwrap(), LinkSummary::default());
    assert_eq!(edge_target(&conn, &edge), ("Function:a.ts:mutate".to_string(), true));
    assert_eq!(edge_source(&conn, &edge), "semantic");
}

/// `export * from "./x"` republishes every *named* export of `./x` and
/// never its default, so a chain reaching `default` through one ends there.
#[test]
fn a_whole_module_reexport_does_not_carry_a_default_export() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_all("index.ts", "target.ts"),
                symbol("target.ts", "default", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "default");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert!(!edge_target(&conn, &edge).1);

    // A *named* re-export of it is a different statement and does carry it.
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![reexport_node("index.ts", "default", "target.ts", "default")],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, "Function:target.ts:default");
}

/// Two barrels re-exporting each other, which a half-finished refactor
/// produces. Terminating at all is the assertion; the summary only says
/// nothing was invented on the way out.
#[test]
fn a_reexport_cycle_terminates_without_linking() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_all("a.ts", "b.ts"),
                reexport_all("b.ts", "a.ts"),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "a.ts", "mutate");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert!(!edge_target(&conn, &edge).1);
}

/// The length guard: a chain of exactly `MAX_REEXPORT_DEPTH` hops still
/// resolves, one hop more is left alone rather than walked forever.
#[test]
fn a_chain_longer_than_the_depth_cap_is_left_unresolved() {
    fn chain(hops: usize) -> (Connection, String) {
        let mut conn = setup();
        let mut nodes = vec![symbol("caller.ts", "run", "Function", true)];
        for hop in 0..hops {
            nodes.push(reexport_all(&format!("barrel{hop}.ts"), &format!("barrel{}.ts", hop + 1)));
        }
        nodes.push(symbol(&format!("barrel{hops}.ts"), "mutate", "Function", true));
        apply_diff(&mut conn, &Diff { upsert_nodes: nodes, ..Default::default() }).unwrap();
        let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "barrel0.ts", "mutate");
        (conn, edge)
    }

    let (mut at_cap, edge) = chain(MAX_REEXPORT_DEPTH);
    assert_eq!(link_all(&mut at_cap).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&at_cap, &edge).0, format!("Function:barrel{MAX_REEXPORT_DEPTH}.ts:mutate"));

    let (mut past_cap, edge) = chain(MAX_REEXPORT_DEPTH + 1);
    assert_eq!(link_all(&mut past_cap).unwrap(), LinkSummary::default());
    assert!(!edge_target(&past_cap, &edge).1);
}

/// A re-export placeholder is not a definition of anything: it must never
/// be what a usage edge lands on, however well its name fits.
#[test]
fn a_usage_never_lands_on_the_reexport_placeholder_itself() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_node("index.ts", "mutate", "target.ts", "mutate"),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "REFERENCES", "index.ts", "mutate");

    // target.ts is not in the index, so the chain runs out one hop in.
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert_eq!(edge_target(&conn, &edge).0, "pending:caller.ts:index.ts#mutate");
}

/// The cross-file half through a barrel: the declaration shows up after
/// everything else, and the usage waiting on the *barrel's* address - not
/// on this file's - still has to be linked.
#[test]
fn adding_a_declaration_links_the_usages_waiting_on_a_barrel_for_it() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                reexport_all("index.ts", "inner/index.ts"),
                reexport_all("inner/index.ts", "inner/mutate.ts"),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default(), "nothing declares it yet");

    let diff = Diff {
        upsert_nodes: vec![symbol("inner/mutate.ts", "mutate", "Function", true)],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, "Function:inner/mutate.ts:mutate");
}

/// The other way round: everything is in the index and it is the *barrel*
/// that is written, which is what re-exporting an existing module from a
/// new index file looks like to the watcher.
#[test]
fn adding_a_barrel_links_the_usages_that_were_waiting_on_it() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("target.ts", "mutate", "Function", true),
                symbol("target.ts", "change", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let whole = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");
    let named = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "renamed");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default(), "there is no barrel yet");

    let diff = Diff {
        upsert_nodes: vec![
            reexport_all("index.ts", "target.ts"),
            reexport_node("index.ts", "renamed", "target.ts", "change"),
        ],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 2 });
    assert_eq!(edge_target(&conn, &whole).0, "Function:target.ts:mutate");
    assert_eq!(edge_target(&conn, &named).0, "Function:target.ts:change");
}

/// An import placeholder is a different handshake with a different owner
/// (`link::imports`); this pass must not touch one.
#[test]
fn a_module_import_placeholder_is_left_exactly_as_it_was() {
    let mut conn = setup();
    let mut module = NodeRecord::new("mod:a.ts:b.ts", MODULE_KIND, "./b", "b.ts", "a.ts", "typescript");
    module.native_kind = Some("resolved_module".to_string());
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![symbol("a.ts", "a.ts", "File", false), module],
            upsert_edges: vec![EdgeRecord::new(
                "e_imports",
                "File:a.ts:a.ts",
                "mod:a.ts:b.ts",
                "IMPORTS",
                "tree-sitter",
                false,
            )],
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
    assert_eq!(edge_target(&conn, "e_imports"), ("mod:a.ts:b.ts".to_string(), false));
}

// --- placeholders the semantic pass sends ------------------------------

/// `import * as ns from "./mod"` then `ns.someExport()`. The structural
/// pass emits nothing at all for that site - it never sees the bare name
/// `someExport`, only a property access - so the placeholder and its edge
/// arrive from the semantic pass instead, addressed at the declaration
/// `tsserver` bound. Nothing here treats them differently: the address is
/// the whole contract, and `source` is the plugin's to set.
#[test]
fn a_namespace_import_usage_from_the_semantic_pass_is_linked_like_any_other() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("app.ts", "run", "Function", true),
                symbol("mod.ts", "someExport", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();

    let placeholder = placeholder_node("app.ts", "mod.ts", "someExport");
    let edge = usage_edge_from("Function:app.ts:run", "CALLS", &placeholder, "ts-compiler");
    let edge_id = edge.id.clone();
    let diff = Diff { upsert_nodes: vec![placeholder], upsert_edges: vec![edge], ..Default::default() };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(
        edge_target(&conn, &edge_id),
        ("Function:mod.ts:someExport".to_string(), true),
        "the call must land on the real declaration, and say so"
    );
    // Repointing settles *what* the edge points at; it never overwrites who
    // worked it out. An edge a checker answered must keep saying so.
    assert_eq!(edge_source(&conn, &edge_id), "semantic");
}

/// The same usage where the module `ns` names is a barrel: the semantic
/// pass addresses whatever declaration site the checker reported, so a
/// re-export statement is a legitimate address and the chain walk finishes
/// from there exactly as it does for a named import.
#[test]
fn a_semantic_placeholder_addressed_at_a_barrel_is_followed_to_the_declaration() {
    let mut conn = setup();
    apply_diff(
        &mut conn,
        &Diff {
            upsert_nodes: vec![
                symbol("app.ts", "run", "Function", true),
                reexport_node("barrel.ts", "someExport", "impl.ts", "realName"),
                symbol("impl.ts", "realName", "Function", true),
            ],
            ..Default::default()
        },
    )
    .unwrap();

    let placeholder = placeholder_node("app.ts", "barrel.ts", "someExport");
    let edge = usage_edge_from("Function:app.ts:run", "CALLS", &placeholder, "ts-compiler");
    let edge_id = edge.id.clone();
    let diff = Diff { upsert_nodes: vec![placeholder], upsert_edges: vec![edge], ..Default::default() };
    apply_diff(&mut conn, &diff).unwrap();

    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge_id).0, "Function:impl.ts:realName");
    assert_eq!(edge_source(&conn, &edge_id), "semantic");
}

#[test]
fn an_empty_diff_is_a_no_op() {
    let mut conn = setup();
    assert_eq!(link_diff(&mut conn, &Diff::default()).unwrap(), LinkSummary::default());
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default());
}

// --- structured targets: what the old `<file>#<name>` string could not say --

/// Where a declaration or a requester of a containered language sits.
#[derive(Clone, Copy)]
struct At<'a> {
    file: &'a str,
    language: &'a str,
    container: &'a str,
    parent: Option<&'a str>,
}

enum Vis<'a> {
    Public,
    File,
    Container(&'a str),
}

fn last_segment(qualified_name: &str) -> &str {
    qualified_name.rsplit(['.', ':']).next().expect("rsplit always yields one item")
}

/// A member of `at.container`, id `<kind>:<file>:<qualifiedName>`, named by
/// the qualifiedName's last segment (`Server.Close` is `Close`,
/// `mycrate::util::helper` is `helper`).
fn member(at: At, kind: &str, qualified_name: &str, visibility: Vis) -> NodeRecord {
    let mut node = NodeRecord::new(
        format!("{kind}:{}:{qualified_name}", at.file),
        kind,
        last_segment(qualified_name),
        qualified_name,
        at.file,
        at.language,
    );
    node.container = Some(at.container.to_string());
    node.container_parent = at.parent.map(str::to_string);
    match visibility {
        Vis::Public => {
            node.visibility = VISIBILITY_PUBLIC.to_string();
            node.exported = true;
        }
        Vis::File => node.visibility = VISIBILITY_FILE.to_string(),
        Vis::Container(key) => {
            node.visibility = VISIBILITY_CONTAINER.to_string();
            node.visibility_container = Some(key.to_string());
        }
    }
    node
}

/// A placeholder in `at.file`, asking from `at.container`, scoped to the
/// container `scope`. Its `qualifiedName` is deliberately *not* the v1
/// `<file>#<name>` shape: nothing may parse it.
fn container_placeholder(at: At, scope: &str, key_kind: &str, key: &str) -> NodeRecord {
    let id = format!("pending:{}:{scope}:{key_kind}:{key}", at.file);
    let mut node = NodeRecord::new(id.clone(), MODULE_KIND, last_segment(key), id, at.file, at.language);
    node.native_kind = Some(PENDING_SYMBOL_NATIVE_KIND.to_string());
    node.target = Some(target(SCOPE_CONTAINER, scope, key_kind, key, Some(at.container)));
    node
}

/// A re-export living in `at` (its file and its container) that publishes
/// `published`, forwarding to `key` in the container `scope` - a Rust
/// `pub use crate::util::helper;` inside `mod prelude`.
fn container_reexport(at: At, published: &str, scope: &str, key: &str) -> NodeRecord {
    let id = format!("reexport:{}:{scope}:{key}", at.file);
    let mut node = NodeRecord::new(id.clone(), MODULE_KIND, published, id, at.file, at.language);
    node.native_kind = Some(REEXPORT_NATIVE_KIND.to_string());
    node.container = Some(at.container.to_string());
    node.target = Some(target(SCOPE_CONTAINER, scope, KEY_NAME, key, Some(at.container)));
    node
}

/// `caller` (a node already in the index, or in `with`) uses `placeholder`
/// through a `kind` edge; everything in one diff, as one file's
/// extraction would send it. Returns the edge id.
fn use_through(
    conn: &mut Connection,
    with: Vec<NodeRecord>,
    caller: &str,
    kind: &str,
    placeholder: NodeRecord,
) -> String {
    let edge = usage_edge(caller, kind, &placeholder);
    let edge_id = edge.id.clone();
    let mut nodes = with;
    nodes.push(placeholder);
    apply_diff(conn, &Diff { upsert_nodes: nodes, upsert_edges: vec![edge], ..Default::default() }).unwrap();
    edge_id
}

fn upsert(conn: &mut Connection, nodes: Vec<NodeRecord>) {
    apply_diff(conn, &Diff { upsert_nodes: nodes, ..Default::default() }).unwrap();
}

const GO_UTIL: &str = "example.com/app/util";

fn go_util_file(file: &str) -> At<'_> {
    At { file, language: "go", container: GO_UTIL, parent: None }
}

fn go_cmd() -> At<'static> {
    At { file: "cmd/main.go", language: "go", container: "example.com/app/cmd", parent: None }
}

/// A Go package spread over two files, called from another package by a
/// container-scoped name: the edge lands wherever in the package the name
/// is declared, which a file-scoped address could only have said by
/// knowing the file - the one thing an importer of a package never writes
/// down.
#[test]
fn a_container_scoped_name_links_to_the_member_whichever_file_declares_it() {
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            member(go_util_file("util/point.go"), "Function", "NewPoint", Vis::Public),
            member(go_util_file("util/rect.go"), "Function", "NewRect", Vis::Public),
        ],
    );
    let main = member(go_cmd(), "Function", "main", Vis::Public);
    let point = use_through(
        &mut conn,
        vec![main],
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "NewPoint"),
    );
    let rect = use_through(
        &mut conn,
        Vec::new(),
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "NewRect"),
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 2 });
    assert_eq!(edge_target(&conn, &point), ("Function:util/point.go:NewPoint".to_string(), true));
    assert_eq!(edge_target(&conn, &rect), ("Function:util/rect.go:NewRect".to_string(), true));
}

/// `Server.Close` and `Client.Close` share a name; a name key cannot tell
/// them apart and refuses, a qualifiedName key names one and lands.
#[test]
fn a_qualified_name_key_disambiguates_two_same_named_methods() {
    let mut conn = setup();
    let server = go_util_file("util/server.go");
    upsert(
        &mut conn,
        vec![
            member(server, "Function", "Server.Close", Vis::Public),
            member(server, "Function", "Client.Close", Vis::Public),
            member(go_cmd(), "Function", "main", Vis::Public),
        ],
    );
    let by_name = use_through(
        &mut conn,
        Vec::new(),
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "Close"),
    );
    let exact = use_through(
        &mut conn,
        Vec::new(),
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_QUALIFIED_NAME, "Client.Close"),
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert!(!edge_target(&conn, &by_name).1, "two Close methods: a name key must refuse");
    assert_eq!(edge_target(&conn, &exact), ("Function:util/server.go:Client.Close".to_string(), true));
}

/// An accessor `qualified_name` of `at.container` with its `nativeKind`, id
/// `Function:<file>:<qualifiedName>:<nativeKind>`: a getter and its setter
/// share a qualifiedName, so [`member`]'s id would merge them.
fn gm530_accessor(at: At, native_kind: &str, qualified_name: &str) -> NodeRecord {
    gm530_declaration(at, "Function", native_kind, qualified_name)
}

fn gm530_declaration(at: At, kind: &str, native_kind: &str, qualified_name: &str) -> NodeRecord {
    let mut node = member(at, kind, qualified_name, Vis::Public);
    node.id = format!("{}:{native_kind}", node.id);
    node.native_kind = Some(native_kind.to_string());
    node
}

fn gm530_python(file: &'static str, module: &'static str) -> At<'static> {
    At { file, language: "python", container: module, parent: None }
}

fn gm530_typescript(file: &'static str) -> At<'static> {
    At { file, language: "typescript", container: file, parent: None }
}

/// `caller` in `from` uses `qualified_name` of the container `scope` through
/// a `kind` edge keyed by `key_kind`, after `declarations` are indexed;
/// returns where the edge points once linked.
fn gm530_link(
    declarations: Vec<NodeRecord>,
    from: At,
    kind: &str,
    scope: &str,
    key_kind: &str,
    key: &str,
) -> (String, bool) {
    let mut conn = setup();
    upsert(&mut conn, declarations);
    let caller = member(from, "Function", "show", Vis::Public);
    let caller_id = caller.id.clone();
    let edge = use_through(
        &mut conn,
        vec![caller],
        &caller_id,
        kind,
        container_placeholder(from, scope, key_kind, key),
    );
    link_all(&mut conn).unwrap();
    edge_target(&conn, &edge)
}

/// GM-530 acceptance 1: `C.x` from another file names the property, and a
/// property with a setter and a deleter is three nodes of one qualifiedName;
/// the getter (Python keeps it as `method`) stands for it.
#[test]
fn a_qualified_python_property_use_links_to_its_getter() {
    let shapes = gm530_python("pkg/shapes.py", "pkg.shapes");
    let target = gm530_link(
        vec![
            gm530_accessor(shapes, "method", "C.x"),
            gm530_accessor(shapes, "setter", "C.x"),
            gm530_accessor(shapes, "deleter", "C.x"),
        ],
        gm530_python("pkg/use.py", "pkg.use"),
        "REFERENCES",
        "pkg.shapes",
        KEY_QUALIFIED_NAME,
        "C.x",
    );
    assert_eq!(target, ("Function:pkg/shapes.py:C.x:method".to_string(), true));
}

/// GM-530 acceptance 2: a TypeScript `get x()` / `set x(v)` pair, called by
/// its qualifiedName, links to the `getter`.
#[test]
fn a_qualified_typescript_accessor_pair_use_links_to_its_getter() {
    let c = gm530_typescript("src/c.ts");
    let target = gm530_link(
        vec![gm530_accessor(c, "getter", "C.x"), gm530_accessor(c, "setter", "C.x")],
        gm530_typescript("src/use.ts"),
        "CALLS",
        "src/c.ts",
        KEY_QUALIFIED_NAME,
        "C.x",
    );
    assert_eq!(target, ("Function:src/c.ts:C.x:getter".to_string(), true));
}

/// GM-530 acceptance 3: a `method` and a `setter` `C.x` from two files of one
/// container are two declarations, not one property: no tie-break.
#[test]
fn a_method_and_a_setter_from_two_files_of_one_container_stay_unlinked() {
    let target = gm530_link(
        vec![
            gm530_accessor(gm530_python("pkg/a.py", "pkg"), "method", "C.x"),
            gm530_accessor(gm530_python("pkg/b.py", "pkg"), "setter", "C.x"),
        ],
        gm530_python("pkg/use.py", "pkg.use"),
        "REFERENCES",
        "pkg",
        KEY_QUALIFIED_NAME,
        "C.x",
    );
    assert!(!target.1, "two files: not one property, got {target:?}");
}

/// A TypeScript `static x()` beside a `get x()` / `set x(v)` pair: two
/// getter-like candidates, nothing says which one the use means.
#[test]
fn a_static_method_beside_an_accessor_pair_stays_unlinked() {
    let c = gm530_typescript("src/c.ts");
    let target = gm530_link(
        vec![
            gm530_accessor(c, "method", "C.x"),
            gm530_accessor(c, "getter", "C.x"),
            gm530_accessor(c, "setter", "C.x"),
        ],
        gm530_typescript("src/use.ts"),
        "CALLS",
        "src/c.ts",
        KEY_QUALIFIED_NAME,
        "C.x",
    );
    assert!(!target.1, "two getter-like candidates, got {target:?}");
}

/// The tie-break is for a qualifiedName key: under a name key, members alone
/// stay ambiguous, accessors of one property included.
#[test]
fn an_accessor_pair_reached_by_a_name_key_stays_unlinked() {
    let c = gm530_typescript("src/c.ts");
    let target = gm530_link(
        vec![gm530_accessor(c, "getter", "C.x"), gm530_accessor(c, "setter", "C.x")],
        gm530_typescript("src/use.ts"),
        "CALLS",
        "src/c.ts",
        KEY_NAME,
        "x",
    );
    assert!(!target.1, "a name key gets no accessor tie-break, got {target:?}");
}

/// No getter to prefer, or a candidate that is no accessor at all (Python's
/// `x = property(f)` is a `Variable` `C.x`): each stays unlinked.
#[test]
fn accessors_without_a_sole_getter_or_beside_a_variable_stay_unlinked() {
    let shapes = gm530_python("pkg/shapes.py", "pkg.shapes");
    let cases = [
        (
            "setter + deleter",
            vec![gm530_accessor(shapes, "setter", "C.x"), gm530_accessor(shapes, "deleter", "C.x")],
        ),
        (
            "variable + setter",
            vec![
                gm530_declaration(shapes, "Variable", "variable", "C.x"),
                gm530_accessor(shapes, "setter", "C.x"),
            ],
        ),
        (
            "variable + getter + setter",
            vec![
                gm530_declaration(shapes, "Variable", "variable", "C.x"),
                gm530_accessor(shapes, "method", "C.x"),
                gm530_accessor(shapes, "setter", "C.x"),
            ],
        ),
    ];
    for (case, declarations) in cases {
        let target = gm530_link(
            declarations,
            gm530_python("pkg/use.py", "pkg.use"),
            "REFERENCES",
            "pkg.shapes",
            KEY_QUALIFIED_NAME,
            "C.x",
        );
        assert!(!target.1, "{case}: must stay unlinked, got {target:?}");
    }
}

/// Go's unexported: visible to its own package, and only to it - under a
/// name key, and under a structural qualifiedName key too.
#[test]
fn a_go_unexported_symbol_links_within_its_package_and_not_from_outside() {
    let mut conn = setup();
    let helper = go_util_file("util/helper.go");
    let sibling = go_util_file("util/use.go");
    upsert(
        &mut conn,
        vec![
            member(helper, "Function", "helper", Vis::Container(GO_UTIL)),
            member(sibling, "Function", "useHelper", Vis::Public),
            member(go_cmd(), "Function", "main", Vis::Public),
        ],
    );
    let inside = use_through(
        &mut conn,
        Vec::new(),
        "Function:util/use.go:useHelper",
        "CALLS",
        container_placeholder(sibling, GO_UTIL, KEY_NAME, "helper"),
    );
    let outside = use_through(
        &mut conn,
        Vec::new(),
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "helper"),
    );
    let outside_exact = use_through(
        &mut conn,
        Vec::new(),
        "Function:cmd/main.go:main",
        "REFERENCES",
        container_placeholder(go_cmd(), GO_UTIL, KEY_QUALIFIED_NAME, "helper"),
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &inside), ("Function:util/helper.go:helper".to_string(), true));
    assert!(!edge_target(&conn, &outside).1, "another package must not see an unexported symbol");
    assert!(!edge_target(&conn, &outside_exact).1, "not even by its exact qualifiedName");
}

/// The Rust crate the tests below share: `mycrate` with `mod util`
/// (holding a `pub(crate) fn helper` and a private `fn private_helper`)
/// and `mod net { mod http; }`, every module with a member so every parent
/// is recorded - as a Rust plugin emits each `mod child;` item as a member
/// of its parent (`graph::containers::parent_chain`).
fn rust_lib() -> At<'static> {
    At { file: "src/lib.rs", language: "rust", container: "mycrate", parent: None }
}
fn rust_net() -> At<'static> {
    At { file: "src/net/mod.rs", language: "rust", container: "mycrate::net", parent: Some("mycrate") }
}
fn rust_util() -> At<'static> {
    At { file: "src/util.rs", language: "rust", container: "mycrate::util", parent: Some("mycrate") }
}
fn rust_http() -> At<'static> {
    At {
        file: "src/net/http.rs",
        language: "rust",
        container: "mycrate::net::http",
        parent: Some("mycrate::net"),
    }
}
fn rust_prelude() -> At<'static> {
    At { file: "src/prelude.rs", language: "rust", container: "mycrate::prelude", parent: Some("mycrate") }
}
fn rust_other() -> At<'static> {
    At { file: "other/src/lib.rs", language: "rust", container: "othercrate", parent: None }
}

fn rust_lib_nodes() -> Vec<NodeRecord> {
    vec![
        member(rust_lib(), "Module", "mycrate::net", Vis::Public),
        member(rust_lib(), "Module", "mycrate::util", Vis::Public),
        member(rust_lib(), "Module", "mycrate::prelude", Vis::Public),
    ]
}
fn rust_net_nodes() -> Vec<NodeRecord> {
    vec![member(rust_net(), "Module", "mycrate::net::http", Vis::Public)]
}
fn rust_util_nodes() -> Vec<NodeRecord> {
    vec![
        member(rust_util(), "Function", "mycrate::util::helper", Vis::Container("mycrate")),
        member(rust_util(), "Function", "mycrate::util::private_helper", Vis::Container("mycrate::util")),
    ]
}
fn rust_get() -> NodeRecord {
    member(rust_http(), "Function", "mycrate::net::http::get", Vis::Container("mycrate::net::http"))
}

const RUST_GET: &str = "Function:src/net/http.rs:mycrate::net::http::get";
const RUST_RUN: &str = "Function:other/src/lib.rs:othercrate::run";
const RUST_HELPER: &str = "Function:src/util.rs:mycrate::util::helper";

#[test]
fn a_rust_pub_crate_symbol_is_visible_from_a_descendant_module_and_not_from_another_crate() {
    let mut conn = setup();
    let mut nodes = rust_lib_nodes();
    nodes.extend(rust_net_nodes());
    nodes.extend(rust_util_nodes());
    nodes.push(rust_get());
    nodes.push(member(rust_other(), "Function", "othercrate::run", Vis::Public));
    upsert(&mut conn, nodes);

    let descendant = use_through(
        &mut conn,
        Vec::new(),
        RUST_GET,
        "CALLS",
        container_placeholder(rust_http(), "mycrate::util", KEY_NAME, "helper"),
    );
    let private_from_elsewhere = use_through(
        &mut conn,
        Vec::new(),
        RUST_GET,
        "CALLS",
        container_placeholder(rust_http(), "mycrate::util", KEY_NAME, "private_helper"),
    );
    let other_crate = use_through(
        &mut conn,
        Vec::new(),
        RUST_RUN,
        "CALLS",
        container_placeholder(rust_other(), "mycrate::util", KEY_NAME, "helper"),
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(
        edge_target(&conn, &descendant),
        (RUST_HELPER.to_string(), true),
        "pub(crate) is visible from mycrate::net::http, whose chain reaches mycrate"
    );
    assert!(
        !edge_target(&conn, &private_from_elsewhere).1,
        "a module-private item is not visible from outside its module"
    );
    assert!(!edge_target(&conn, &other_crate).1, "pub(crate) is not visible from another crate");
}

/// `pub use crate::util::helper;` inside `mod prelude`: a container's
/// re-export is followed like a barrel's, and the declaration at the end
/// is still checked against the original requester.
#[test]
fn a_container_reexport_is_followed_into_the_container_it_forwards_to() {
    let mut conn = setup();
    let mut nodes = rust_lib_nodes();
    nodes.extend(rust_net_nodes());
    nodes.extend(rust_util_nodes());
    nodes.push(rust_get());
    nodes.push(member(rust_other(), "Function", "othercrate::run", Vis::Public));
    nodes.push(member(rust_prelude(), "Function", "mycrate::prelude::marker", Vis::Public));
    nodes.push(container_reexport(rust_prelude(), "helper", "mycrate::util", "helper"));
    upsert(&mut conn, nodes);

    let inside = use_through(
        &mut conn,
        Vec::new(),
        RUST_GET,
        "CALLS",
        container_placeholder(rust_http(), "mycrate::prelude", KEY_NAME, "helper"),
    );
    let outside = use_through(
        &mut conn,
        Vec::new(),
        RUST_RUN,
        "CALLS",
        container_placeholder(rust_other(), "mycrate::prelude", KEY_NAME, "helper"),
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &inside).0, RUST_HELPER);
    assert!(!edge_target(&conn, &outside).1, "re-exporting does not widen the declaration's own visibility");
}

/// The container counterpart of `adding_an_export_links_the_usages_that_
/// were_waiting_for_it`: a usage waits on a package, and the symbol shows
/// up in it later - first as a brand new node, then (second half) as an
/// existing node re-sent as a member.
#[test]
fn a_node_joining_a_container_links_the_placeholders_waiting_on_it() {
    let mut conn = setup();
    let edge = use_through(
        &mut conn,
        vec![member(go_cmd(), "Function", "main", Vis::Public)],
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "Helper"),
    );
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default(), "the package is empty");

    let diff = Diff {
        upsert_nodes: vec![member(go_util_file("util/helper.go"), "Function", "Helper", Vis::Public)],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();
    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:util/helper.go:Helper".to_string(), true));

    let waiting = use_through(
        &mut conn,
        Vec::new(),
        "Function:cmd/main.go:main",
        "CALLS",
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "Moved"),
    );
    let mut loose = member(go_util_file("util/moved.go"), "Function", "Moved", Vis::Public);
    loose.container = None;
    upsert(&mut conn, vec![loose]);
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default(), "not a member yet");

    let diff = Diff {
        upsert_nodes: vec![member(go_util_file("util/moved.go"), "Function", "Moved", Vis::Public)],
        ..Default::default()
    };
    apply_diff(&mut conn, &diff).unwrap();
    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &waiting).0, "Function:util/moved.go:Moved");
}

/// The parent chain completing after the requester: `mycrate::net::http`
/// is indexed before `mycrate::net` has a row, so its chain stops at
/// `mycrate::net` and `pub(crate)` is refused - correctly, for what the
/// index knew. When `net`'s file arrives the chain reaches `mycrate`, and
/// the placeholder in `http.rs`, which that diff does not mention at all,
/// has to be revisited.
#[test]
fn a_container_arriving_above_a_requester_links_what_its_chain_now_reaches() {
    let mut conn = setup();
    let mut nodes = rust_lib_nodes();
    nodes.extend(rust_util_nodes());
    upsert(&mut conn, nodes);
    let edge = use_through(
        &mut conn,
        vec![rust_get()],
        RUST_GET,
        "CALLS",
        container_placeholder(rust_http(), "mycrate::util", KEY_NAME, "helper"),
    );
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary::default(), "mycrate::net has no row yet");

    let diff = Diff { upsert_nodes: rust_net_nodes(), ..Default::default() };
    apply_diff(&mut conn, &diff).unwrap();
    assert_eq!(link_diff(&mut conn, &diff).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge).0, RUST_HELPER);
}

/// `file` visibility inside a container (C++'s `static` or anonymous
/// namespace in a namespace reopened across files): visible through the
/// container from its own file, not from a sibling file.
#[test]
fn a_file_private_member_is_visible_through_its_container_only_from_its_own_file() {
    let mut conn = setup();
    let a = At { file: "lib/a.cpp", language: "cpp", container: "llvm", parent: None };
    let b = At { file: "lib/b.cpp", language: "cpp", container: "llvm", parent: None };
    upsert(
        &mut conn,
        vec![
            member(a, "Function", "llvm::helper", Vis::File),
            member(a, "Function", "llvm::fromA", Vis::Public),
            member(b, "Function", "llvm::fromB", Vis::Public),
        ],
    );
    let same_file = use_through(
        &mut conn,
        Vec::new(),
        "Function:lib/a.cpp:llvm::fromA",
        "CALLS",
        container_placeholder(a, "llvm", KEY_NAME, "helper"),
    );
    let other_file = use_through(
        &mut conn,
        Vec::new(),
        "Function:lib/b.cpp:llvm::fromB",
        "CALLS",
        container_placeholder(b, "llvm", KEY_NAME, "helper"),
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &same_file).0, "Function:lib/a.cpp:llvm::helper");
    assert!(!edge_target(&conn, &other_file).1);
}

/// TS equivalence at its one edge: a placeholder addressed at the
/// requester's *own* file (`import { render } from "./self"`, or the
/// semantic pass answering `ns.render` through a barrel that re-exports
/// the importer). The old lookup required `exported = 1`, so a
/// non-exported method `render` in the same file was never a candidate;
/// it must not become one - neither as an ambiguity beside the export,
/// nor as the only fit when there is no export.
#[test]
fn a_self_addressed_placeholder_sees_only_what_its_file_exports() {
    let mut conn = setup();
    let mut method = symbol("view.ts", "View.render", "Function", false);
    method.name = "render".to_string();
    upsert(
        &mut conn,
        vec![
            symbol("view.ts", "run", "Function", true),
            symbol("view.ts", "render", "Function", true),
            method,
            symbol("view.ts", "paint", "Function", false),
        ],
    );

    let exported = seed_usage(&mut conn, "Function:view.ts:run", "CALLS", "view.ts", "render");
    let private = seed_usage(&mut conn, "Function:view.ts:run", "CALLS", "view.ts", "paint");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &exported).0, "Function:view.ts:render", "the export, not an ambiguity");
    assert!(!edge_target(&conn, &private).1, "a non-exported symbol never answers a file-scoped placeholder");
}

/// The target is the address: a placeholder whose `qualifiedName` still
/// looks like a v1 address but has no target row stays unlinked (reported,
/// not guessed from the string), and one whose `qualifiedName` says
/// something else entirely links by its target.
#[test]
fn the_target_row_is_the_address_and_the_qualified_name_is_never_parsed() {
    let mut conn = setup();
    seed_caller_and_target(&mut conn);

    let mut untargeted = placeholder_node("caller.ts", "target.ts", "mutate");
    untargeted.target = None;
    let untargeted_edge = use_through(&mut conn, Vec::new(), "Function:caller.ts:run", "CALLS", untargeted);

    let mut misleading = placeholder_node("caller.ts", "target.ts", "mutate");
    misleading.id = "pending:caller.ts:misleading".to_string();
    misleading.qualified_name = "elsewhere.ts#other".to_string();
    let misleading_edge =
        use_through(&mut conn, Vec::new(), "Function:caller.ts:run", "REFERENCES", misleading);

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert!(!edge_target(&conn, &untargeted_edge).1, "no target row: left alone, never guessed");
    assert_eq!(edge_target(&conn, &misleading_edge).0, "Function:target.ts:mutate");
}

// --- link_all == link_diff ----------------------------------------------

/// What an equivalence fixture expects of one usage edge: the node it
/// lands on, or `None` for staying on its placeholder.
type Expected = Vec<(String, Option<&'static str>)>;

/// One file's extraction per diff - TS barrels, a Go package used from
/// inside and outside, a Rust crate with a container re-export and a
/// second crate - plus what each usage edge must end up pointing at.
/// Every answer here only ever improves as files arrive, in any order: the
/// condition under which [`link_diff`] promises to agree with
/// [`link_all`] (see its doc on what is deliberately not covered).
fn equivalence_fixture() -> (Vec<Diff>, Expected) {
    let mut expected: Expected = Vec::new();
    let mut uses = |edges: &mut Vec<EdgeRecord>,
                    from: &str,
                    kind: &str,
                    to: &NodeRecord,
                    lands: Option<&'static str>| {
        let edge = usage_edge(from, kind, to);
        expected.push((edge.id.clone(), lands));
        edges.push(edge);
    };
    let diff = |upsert_nodes: Vec<NodeRecord>, upsert_edges: Vec<EdgeRecord>| Diff {
        upsert_nodes,
        upsert_edges,
        ..Default::default()
    };
    let mut diffs = Vec::new();

    // TS: a declaring file, a barrel (whole-module and renaming), a caller.
    diffs.push(diff(
        vec![
            symbol("target.ts", "mutate", "Function", true),
            symbol("target.ts", "helper", "Function", false),
        ],
        Vec::new(),
    ));
    diffs.push(diff(
        vec![
            reexport_all("index.ts", "target.ts"),
            reexport_node("index.ts", "change", "target.ts", "mutate"),
        ],
        Vec::new(),
    ));
    let ts = [
        placeholder_node("caller.ts", "index.ts", "mutate"),
        placeholder_node("caller.ts", "index.ts", "change"),
        placeholder_node("caller.ts", "target.ts", "helper"),
        placeholder_node("caller.ts", "target.ts", "mutate"),
    ];
    let mut edges = Vec::new();
    uses(&mut edges, "Function:caller.ts:run", "CALLS", &ts[0], Some("Function:target.ts:mutate"));
    uses(&mut edges, "Function:caller.ts:run", "CALLS", &ts[1], Some("Function:target.ts:mutate"));
    uses(&mut edges, "Function:caller.ts:run", "CALLS", &ts[2], None);
    uses(&mut edges, "Function:caller.ts:run", "REFERENCES", &ts[3], Some("Function:target.ts:mutate"));
    let mut nodes = vec![symbol("caller.ts", "run", "Function", true)];
    nodes.extend(ts);
    diffs.push(diff(nodes, edges));

    // Go: a package in three files, used from inside and from outside.
    let helper_go = go_util_file("util/helper.go");
    diffs.push(diff(
        vec![
            member(helper_go, "Function", "Helper", Vis::Public),
            member(helper_go, "Function", "helper", Vis::Container(GO_UTIL)),
        ],
        Vec::new(),
    ));
    let server_go = go_util_file("util/server.go");
    diffs.push(diff(
        vec![
            member(server_go, "Function", "Server.Close", Vis::Public),
            member(server_go, "Function", "Client.Close", Vis::Public),
        ],
        Vec::new(),
    ));
    let go = [
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "Helper"),
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "helper"),
        container_placeholder(go_cmd(), GO_UTIL, KEY_QUALIFIED_NAME, "Server.Close"),
        container_placeholder(go_cmd(), GO_UTIL, KEY_NAME, "Close"),
    ];
    let main = "Function:cmd/main.go:main";
    let mut edges = Vec::new();
    uses(&mut edges, main, "CALLS", &go[0], Some("Function:util/helper.go:Helper"));
    uses(&mut edges, main, "CALLS", &go[1], None);
    uses(&mut edges, main, "CALLS", &go[2], Some("Function:util/server.go:Server.Close"));
    uses(&mut edges, main, "REFERENCES", &go[3], None);
    let mut nodes = vec![member(go_cmd(), "Function", "main", Vis::Public)];
    nodes.extend(go);
    diffs.push(diff(nodes, edges));
    let use_go = go_util_file("util/use.go");
    let sibling = container_placeholder(use_go, GO_UTIL, KEY_NAME, "helper");
    let mut edges = Vec::new();
    uses(
        &mut edges,
        "Function:util/use.go:useHelper",
        "CALLS",
        &sibling,
        Some("Function:util/helper.go:helper"),
    );
    diffs.push(diff(vec![member(use_go, "Function", "useHelper", Vis::Container(GO_UTIL)), sibling], edges));

    // Rust: one diff per module file, plus a second crate.
    diffs.push(diff(rust_lib_nodes(), Vec::new()));
    diffs.push(diff(rust_net_nodes(), Vec::new()));
    diffs.push(diff(rust_util_nodes(), Vec::new()));
    diffs.push(diff(
        vec![
            member(rust_prelude(), "Function", "mycrate::prelude::marker", Vis::Public),
            container_reexport(rust_prelude(), "helper", "mycrate::util", "helper"),
        ],
        Vec::new(),
    ));
    let rust = [
        container_placeholder(rust_http(), "mycrate::util", KEY_NAME, "helper"),
        container_placeholder(rust_http(), "mycrate::util", KEY_NAME, "private_helper"),
        container_placeholder(rust_http(), "mycrate::prelude", KEY_NAME, "helper"),
    ];
    let mut edges = Vec::new();
    uses(&mut edges, RUST_GET, "CALLS", &rust[0], Some(RUST_HELPER));
    uses(&mut edges, RUST_GET, "CALLS", &rust[1], None);
    uses(&mut edges, RUST_GET, "CALLS", &rust[2], Some(RUST_HELPER));
    let mut nodes = vec![rust_get()];
    nodes.extend(rust);
    diffs.push(diff(nodes, edges));
    let other = container_placeholder(rust_other(), "mycrate::util", KEY_NAME, "helper");
    let mut edges = Vec::new();
    uses(&mut edges, RUST_RUN, "CALLS", &other, None);
    diffs.push(diff(vec![member(rust_other(), "Function", "othercrate::run", Vis::Public), other], edges));

    // Rust members through re-exports: the head and its field in one diff,
    // the method as a later edit of its own, each re-exporting module, and
    // users through a named, an aliased, a glob and a chained re-export, plus
    // one whose plugin sent no `keyPath`.
    diffs.push(diff(vec![gm472_type(), gm472_field()], Vec::new()));
    diffs.push(diff(vec![gm472_method()], Vec::new()));
    diffs.push(diff(gm472_named(), Vec::new()));
    diffs.push(diff(vec![gm472_glob()], Vec::new()));
    diffs.push(diff(vec![gm472_outer()], Vec::new()));
    for (file, user, module, head, paths) in [
        ("src/user_named.rs", "krate::user_named", "krate::named", "T", true),
        ("src/user_renamed.rs", "krate::user_renamed", "krate::named", "Renamed", true),
        ("src/user_glob.rs", "krate::user_glob", "krate::glob", "T", true),
        ("src/user_outer.rs", "krate::user_outer", "krate::outer", "T", true),
        ("src/user_keyless.rs", "krate::user_keyless", "krate::named", "T", false),
    ] {
        let nodes = gm472_user(file, user, module, head, paths);
        let (field, method) = if paths { (Some(GM472_F), Some(GM472_M)) } else { (None, None) };
        let mut edges = Vec::new();
        uses(&mut edges, &nodes[0].id, "REFERENCES", &nodes[1], field);
        uses(&mut edges, &nodes[0].id, "CALLS", &nodes[2], method);
        diffs.push(diff(nodes, edges));
    }

    // Last, always: a second usage in caller.ts of an existing placeholder,
    // which the diff does not re-send.
    let reused = placeholder_node("caller.ts", "index.ts", "mutate");
    let mut edges = Vec::new();
    uses(&mut edges, "Function:caller.ts:again", "CALLS", &reused, Some("Function:target.ts:mutate"));
    diffs.push(diff(vec![symbol("caller.ts", "again", "Function", false)], edges));

    // An engine's exact answer onto a TS non-exported member, whose
    // declaration may arrive before or after it. Movable, so inserted before
    // the last diff.
    let exact = exact_placeholder("src/main.ts", "src/svc.ts", "ServiceImpl.start");
    let edge = usage_edge_from("Function:src/main.ts:boot", "CALLS", &exact, SEMANTIC_SOURCE);
    expected.push((edge.id.clone(), Some(TS_SERVICE_START)));
    let last = diffs.len() - 1;
    diffs.insert(last, diff(vec![ts_private_member("src/svc.ts", "ServiceImpl.start")], Vec::new()));
    diffs.insert(last + 1, diff(vec![symbol("src/main.ts", "boot", "Function", true), exact], vec![edge]));

    (diffs, expected)
}

/// Every usage edge (every edge but core's `DEFINES`), as `(id, toId,
/// resolved)` in id order.
fn usage_edges(conn: &Connection) -> Vec<(String, String, bool)> {
    conn.prepare("SELECT id, toId, resolved FROM edges WHERE kind <> 'DEFINES' ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// The same end state built two ways - every diff applied and then one
/// `link_all`, versus `link_diff` after each diff - must link the same
/// edges, whatever order the files arrive in. The orders are the fixture's
/// own, its reverse, and 100 deterministic shuffles; the fixture's last
/// diff (a new usage onto an existing placeholder) always goes last, since
/// that placeholder has to exist first.
#[test]
fn link_all_and_link_diff_agree_on_the_same_end_state() {
    let (diffs, expected) = equivalence_fixture();
    let count = diffs.len();

    let mut bulk = setup();
    for diff in &diffs {
        apply_diff(&mut bulk, diff).unwrap();
    }
    link_all(&mut bulk).unwrap();
    let reference = usage_edges(&bulk);

    // The reference has to be the right answer itself, or agreeing with
    // it proves nothing.
    assert_eq!(reference.len(), expected.len());
    for (id, to, resolved) in &reference {
        let (_, lands) = expected.iter().find(|(edge, _)| edge == id).expect("every edge is expected");
        match lands {
            Some(target) => assert_eq!((to.as_str(), *resolved), (*target, true), "{id}"),
            None => {
                assert!(!resolved && to.starts_with("pending:"), "{id} must stay unresolved, is on {to}")
            }
        }
    }

    let movable = count - 1;
    let mut orders: Vec<Vec<usize>> = vec![(0..movable).collect(), (0..movable).rev().collect()];
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..100 {
        let mut order: Vec<usize> = (0..movable).collect();
        for i in (1..movable).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            order.swap(i, (state % (i as u64 + 1)) as usize);
        }
        orders.push(order);
    }

    for mut order in orders {
        order.push(movable);
        let mut diffs: Vec<Option<Diff>> = equivalence_fixture().0.into_iter().map(Some).collect();
        let mut incremental = setup();
        for &index in &order {
            let diff = diffs[index].take().unwrap();
            apply_diff(&mut incremental, &diff).unwrap();
            link_diff(&mut incremental, &diff).unwrap();
        }
        assert_eq!(usage_edges(&incremental), reference, "diff order {order:?}");
    }
}

// --- GM-472: members reached through a re-export ---------------------------
//
// The rows below are what the Rust plugin sends for the GM-472 fixture,
// asserted at the source level by `plugins/rust/src/extractor/tests.rs`'
// `gm472_a_member_used_through_a_pub_use_is_addressed_at_the_reexporting_module`:
// `krate::a` declares `T`, its field `T.f` and its method `T::m`; `named`
// republishes `T` (also as `Renamed`), `glob` does `pub use crate::a::*`, and
// `outer` globs `named`. Each user addresses `f` and `m` by qualifiedName, with
// its `keyPath`, in the module its `use` named. See
// docs/architecture/gm-472-reexport-links.md.

const GM472_T: &str = "Type:src/a.rs:a::T";
const GM472_F: &str = "Variable:src/a.rs:a::T.f";
const GM472_M: &str = "Function:src/a.rs:a::T::m";

fn gm472_at(file: &'static str, module: &'static str) -> At<'static> {
    At { file, language: "rust", container: module, parent: Some("krate") }
}

/// A path from its first name and each later `(sep, name)`.
fn gm472_path(first: &str, rest: &[(&str, &str)]) -> QualifiedPath {
    rest.iter().fold(QualifiedPath::root(first), |path, (sep, name)| path.child(*sep, *name))
}

/// A re-export with an explicit id, for two `pub use` items in one module
/// forwarding the same target under two names.
fn gm472_reexport(at: At, published: &str, scope: &str, key: &str) -> NodeRecord {
    let mut node = container_reexport(at, published, scope, key);
    node.id = format!("{}:as:{published}", node.id);
    node.qualified_name = node.id.clone();
    node
}

/// A declaration of `krate::<module>` with its `qualifiedPath`, as the Rust
/// plugin sends it: `<module>`, then each `(sep, name)` of `rest`.
fn gm472_member(at: At, kind: &str, native_kind: &str, rest: &[(&str, &str)]) -> NodeRecord {
    let path = gm472_path(at.container.trim_start_matches("krate::"), rest);
    let mut node = member(at, kind, &path.display(), Vis::Public);
    node.native_kind = Some(native_kind.to_string());
    node.qualified_path = Some(path);
    node
}

fn gm472_type() -> NodeRecord {
    gm472_member(gm472_at("src/a.rs", "krate::a"), "Type", "struct", &[("::", "T")])
}
fn gm472_field() -> NodeRecord {
    gm472_member(gm472_at("src/a.rs", "krate::a"), "Variable", "field", &[("::", "T"), (".", "f")])
}
fn gm472_method() -> NodeRecord {
    gm472_member(gm472_at("src/a.rs", "krate::a"), "Function", "method", &[("::", "T"), ("::", "m")])
}

fn gm472_declarations() -> Vec<NodeRecord> {
    vec![gm472_type(), gm472_field(), gm472_method()]
}

fn gm472_named() -> Vec<NodeRecord> {
    vec![
        gm472_reexport(gm472_at("src/named.rs", "krate::named"), "T", "krate::a", "T"),
        gm472_reexport(gm472_at("src/named.rs", "krate::named"), "Renamed", "krate::a", "T"),
    ]
}
fn gm472_glob() -> NodeRecord {
    gm472_reexport(gm472_at("src/glob.rs", "krate::glob"), REEXPORT_ALL_NAME, "krate::a", REEXPORT_ALL_NAME)
}
fn gm472_outer() -> NodeRecord {
    gm472_reexport(
        gm472_at("src/outer.rs", "krate::outer"),
        REEXPORT_ALL_NAME,
        "krate::named",
        REEXPORT_ALL_NAME,
    )
}

fn gm472_reexports() -> Vec<NodeRecord> {
    let mut nodes = gm472_named();
    nodes.push(gm472_glob());
    nodes.push(gm472_outer());
    nodes
}

/// One user file's rows: `run`, and its placeholders for `<head>.f` and
/// `<head>::m` addressed in `module` - with their `keyPath` when `paths`.
fn gm472_user(
    file: &'static str,
    user: &'static str,
    module: &str,
    head: &str,
    paths: bool,
) -> Vec<NodeRecord> {
    let at = gm472_at(file, user);
    let run = member(at, "Function", &format!("{}::run", user.trim_start_matches("krate::")), Vis::Public);
    let prefix = module.trim_start_matches("krate::");
    let placeholder = |sep: &str, name: &str| {
        let path = gm472_path(prefix, &[("::", head), (sep, name)]);
        let mut node = container_placeholder(at, module, KEY_QUALIFIED_NAME, &path.display());
        if paths {
            node.target.as_mut().unwrap().key_path = Some(path);
        }
        node
    };
    vec![run, placeholder(".", "f"), placeholder("::", "m")]
}

/// `gm472_user`'s rows as one diff: `run` REFERENCES the field and CALLS the
/// method. Returns the diff and `(field edge, method edge)`.
fn gm472_user_diff(
    file: &'static str,
    user: &'static str,
    module: &str,
    head: &str,
    paths: bool,
) -> (Diff, (String, String)) {
    let nodes = gm472_user(file, user, module, head, paths);
    let field = usage_edge(&nodes[0].id, "REFERENCES", &nodes[1]);
    let method = usage_edge(&nodes[0].id, "CALLS", &nodes[2]);
    let ids = (field.id.clone(), method.id.clone());
    (Diff { upsert_nodes: nodes, upsert_edges: vec![field, method], ..Default::default() }, ids)
}

/// Applies one user file, with paths. Returns `(field edge, method edge)`.
fn gm472_use(
    conn: &mut Connection,
    file: &'static str,
    user: &'static str,
    module: &str,
    head: &str,
) -> (String, String) {
    let (diff, edges) = gm472_user_diff(file, user, module, head, true);
    apply_diff(conn, &diff).unwrap();
    edges
}

/// Applies `diff` and links it incrementally.
fn gm472_apply_and_link_diff(conn: &mut Connection, diff: &Diff) -> LinkSummary {
    apply_diff(conn, diff).unwrap();
    link_diff(conn, diff).unwrap()
}

fn gm472_assert_linked(conn: &Connection, (field, method): &(String, String)) {
    assert_eq!(edge_target(conn, field), (GM472_F.to_string(), true), "{field}");
    assert_eq!(edge_target(conn, method), (GM472_M.to_string(), true), "{method}");
}

fn gm472_assert_unresolved(conn: &Connection, (field, method): &(String, String)) {
    assert!(!edge_target(conn, field).1, "{field}");
    assert!(!edge_target(conn, method).1, "{method}");
}

/// Control for everything below: the same rows addressed straight at the
/// declaring module link, so an unresolved edge further down is the
/// re-export hop and nothing else about the fixture.
#[test]
fn gm472_control_a_member_addressed_at_its_own_module_links() {
    let mut conn = setup();
    upsert(&mut conn, gm472_declarations());
    let edges = gm472_use(&mut conn, "src/user_direct.rs", "krate::user_direct", "krate::a", "T");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 2 });
    gm472_assert_linked(&conn, &edges);
}

/// A named `pub use`, its `as` alias, a glob, and a two-hop glob-over-named
/// chain: all eight edges land on `a::T.f` / `a::T::m`, each by its own
/// separator - the field never on the method or the reverse.
///
/// Control: make `Resolver::resolve` return the empty walk result instead of
/// calling `through_head` - no edge links.
#[test]
fn gm472_members_through_a_reexport_link_to_the_declaration() {
    let mut conn = setup();
    let mut nodes = gm472_declarations();
    nodes.extend(gm472_reexports());
    upsert(&mut conn, nodes);
    let edges = [
        gm472_use(&mut conn, "src/user_named.rs", "krate::user_named", "krate::named", "T"),
        gm472_use(&mut conn, "src/user_renamed.rs", "krate::user_renamed", "krate::named", "Renamed"),
        gm472_use(&mut conn, "src/user_glob.rs", "krate::user_glob", "krate::glob", "T"),
        gm472_use(&mut conn, "src/user_outer.rs", "krate::user_outer", "krate::outer", "T"),
    ];

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 8 });
    for pair in &edges {
        gm472_assert_linked(&conn, pair);
    }
}

/// A plugin that sends no `keyPath` keeps today's behaviour: its key is
/// looked up whole and never split, so nothing links through a re-export.
///
/// Control: the same rows with their paths link (the test above), so the
/// missing path is the only thing stopping them.
#[test]
fn gm472_a_key_without_a_key_path_is_not_split() {
    let mut conn = setup();
    let mut nodes = gm472_declarations();
    nodes.extend(gm472_reexports());
    upsert(&mut conn, nodes);
    let (diff, edges) = gm472_user_diff("src/user_named.rs", "krate::user_named", "krate::named", "T", false);
    apply_diff(&mut conn, &diff).unwrap();
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    gm472_assert_unresolved(&conn, &edges);
}

/// The incremental half, declarations last: the head and its members
/// arriving after the usage and the re-exports wake the waiting placeholders
/// at the re-exporting module, through a named and a two-hop chain alike.
///
/// Control: drop the `waiting_on_a_head` call from `link_diff` - 0 linked.
#[test]
fn gm472_a_late_declaration_links_through_a_reexport() {
    let mut conn = setup();
    gm472_apply_and_link_diff(&mut conn, &Diff { upsert_nodes: gm472_reexports(), ..Default::default() });
    let named = gm472_use(&mut conn, "src/user_named.rs", "krate::user_named", "krate::named", "T");
    let outer = gm472_use(&mut conn, "src/user_outer.rs", "krate::user_outer", "krate::outer", "T");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 }, "nothing to link yet");

    let declarations = Diff { upsert_nodes: gm472_declarations(), ..Default::default() };
    assert_eq!(gm472_apply_and_link_diff(&mut conn, &declarations), LinkSummary { linked_edges: 4 });
    gm472_assert_linked(&conn, &named);
    gm472_assert_linked(&conn, &outer);
}

/// The incremental half, re-export last: a `pub use` appearing in the
/// module the usage names makes its member placeholders answerable.
///
/// Control: drop the `waiting_on_a_head` call from `link_diff` - 0 linked.
#[test]
fn gm472_a_late_named_reexport_links_the_members_behind_it() {
    let mut conn = setup();
    upsert(&mut conn, gm472_declarations());
    let edges = gm472_use(&mut conn, "src/user_named.rs", "krate::user_named", "krate::named", "T");
    link_all(&mut conn).unwrap();
    gm472_assert_unresolved(&conn, &edges);

    let named = Diff { upsert_nodes: gm472_named(), ..Default::default() };
    assert_eq!(gm472_apply_and_link_diff(&mut conn, &named), LinkSummary { linked_edges: 2 });
    gm472_assert_linked(&conn, &edges);
}

/// The incremental half, member last: an edit that adds only the method
/// (`T` itself unchanged, so not in the diff) links the call waiting on it
/// through the re-export.
///
/// Control: drop the `heads_of_members` extension of the name seeds in
/// `link_diff` - 0 linked.
#[test]
fn gm472_a_late_member_links_through_a_reexport_of_its_unchanged_head() {
    let mut conn = setup();
    let mut nodes = vec![gm472_type(), gm472_field()];
    nodes.extend(gm472_reexports());
    upsert(&mut conn, nodes);
    let (field, method) = gm472_use(&mut conn, "src/user_glob.rs", "krate::user_glob", "krate::glob", "T");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 }, "the field only");

    let added = Diff { upsert_nodes: vec![gm472_method()], ..Default::default() };
    assert_eq!(gm472_apply_and_link_diff(&mut conn, &added), LinkSummary { linked_edges: 1 });
    gm472_assert_linked(&conn, &(field, method));
}

/// Two globs re-exporting each other terminate and link nothing; the same
/// cycle with a way out to `krate::a` terminates and links through it.
///
/// Control (second half): make `Resolver::resolve` skip `through_head` - the
/// edges through the cycle stay unresolved.
#[test]
fn gm472_a_glob_cycle_terminates_and_links_only_what_leaves_it() {
    let cycle = |exit: bool| {
        let mut conn = setup();
        let mut nodes = gm472_declarations();
        let (cyc_a, cyc_b) =
            (gm472_at("src/cyc_a.rs", "krate::cyc_a"), gm472_at("src/cyc_b.rs", "krate::cyc_b"));
        nodes.push(gm472_reexport(cyc_a, REEXPORT_ALL_NAME, "krate::cyc_b", REEXPORT_ALL_NAME));
        nodes.push(gm472_reexport(cyc_b, REEXPORT_ALL_NAME, "krate::cyc_a", REEXPORT_ALL_NAME));
        if exit {
            nodes.push(gm472_reexport(cyc_b, REEXPORT_ALL_NAME, "krate::a", REEXPORT_ALL_NAME));
        }
        upsert(&mut conn, nodes);
        let edges = gm472_use(&mut conn, "src/user_cyc.rs", "krate::user_cyc", "krate::cyc_a", "T");
        let summary = link_all(&mut conn).unwrap();
        (conn, edges, summary)
    };

    let (conn, edges, summary) = cycle(false);
    assert_eq!(summary, LinkSummary { linked_edges: 0 });
    gm472_assert_unresolved(&conn, &edges);

    let (conn, edges, summary) = cycle(true);
    assert_eq!(summary, LinkSummary { linked_edges: 2 });
    gm472_assert_linked(&conn, &edges);
}

/// Two globs offering two different `T`s are ambiguous - Rust itself rejects
/// the use - and the head links nothing, even though only `a::T` has an `m`.
///
/// Control: in `through_head`, take the member of every head instead of
/// requiring exactly one - the call lands on `a::T::m`.
#[test]
fn gm472_two_globs_offering_one_head_stay_unresolved() {
    let mut conn = setup();
    let mut nodes = gm472_declarations();
    nodes.push(gm472_member(gm472_at("src/b.rs", "krate::b"), "Type", "struct", &[("::", "T")]));
    let both = gm472_at("src/both.rs", "krate::both");
    nodes.push(gm472_reexport(both, REEXPORT_ALL_NAME, "krate::a", REEXPORT_ALL_NAME));
    nodes.push(gm472_reexport(both, REEXPORT_ALL_NAME, "krate::b", REEXPORT_ALL_NAME));
    upsert(&mut conn, nodes);
    let edges = gm472_use(&mut conn, "src/user_both.rs", "krate::user_both", "krate::both", "T");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    gm472_assert_unresolved(&conn, &edges);
}

/// The head alone, by name through the same chain, links onto `a::T` - the
/// walk the head of a qualifiedName key is given.
#[test]
fn gm472_the_head_by_name_links_through_the_same_chain() {
    let mut conn = setup();
    let mut nodes = gm472_declarations();
    nodes.extend(gm472_reexports());
    upsert(&mut conn, nodes);
    let at = gm472_at("src/user_outer.rs", "krate::user_outer");
    let run = member(at, "Function", "user_outer::run", Vis::Public);
    let head = use_through(
        &mut conn,
        vec![run],
        "Function:src/user_outer.rs:user_outer::run",
        "REFERENCES",
        container_placeholder(at, "krate::outer", KEY_NAME, "T"),
    );
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &head), (GM472_T.to_string(), true));
}

// --- a type member and a free declaration of one name in one module --------
//
// Members live in their module's container beside the free declarations, so
// a name key addressed at the module finds both. A name in a module scope
// never denotes a member: the one non-member is linked, and anything else
// stays ambiguous.

const A_FREE_F: &str = "Function:src/a.rs:a::f";
const A_FREE_M: &str = "Function:src/a.rs:a::m";

fn module_a() -> At<'static> {
    gm472_at("src/a.rs", "krate::a")
}

/// `fn <name>` declared at the top of `krate::a`, in `at`'s file.
fn free_fn(at: At, name: &str) -> NodeRecord {
    gm472_member(at, "Function", "function", &[("::", name)])
}

/// `krate::user::run`'s `kind` usage of `name`, addressed at `scope` by name.
/// Returns the edge id.
fn use_by_name(conn: &mut Connection, kind: &str, scope: &str, name: &str) -> String {
    let at = gm472_at("src/user.rs", "krate::user");
    let run = member(at, "Function", "user::run", Vis::Public);
    use_through(
        conn,
        vec![run],
        "Function:src/user.rs:user::run",
        kind,
        container_placeholder(at, scope, KEY_NAME, name),
    )
}

/// Control for the rest of this section: with no member of the name around,
/// the free fn links on its own.
#[test]
fn a_free_fn_with_no_same_named_member_links() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), free_fn(module_a(), "f")]);
    let edge = use_by_name(&mut conn, "REFERENCES", "krate::a", "f");
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &edge), (A_FREE_F.to_string(), true));
}

/// A field `T.f` and `fn f`: the `REFERENCES` a `use a::f` sends lands on
/// the fn. Control: return all of `candidates` at the top of
/// `Resolver::drop_type_members` - the edge stays on its placeholder.
#[test]
fn a_name_beside_a_same_named_field_lands_on_the_free_fn() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_field(), free_fn(module_a(), "f")]);
    let edge = use_by_name(&mut conn, "REFERENCES", "krate::a", "f");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (A_FREE_F.to_string(), true));
}

/// A method `T::m` and `fn m`: both a call and a reference by name land on
/// the fn, and the method keeps nothing it did not have. Control: as above.
#[test]
fn a_name_beside_a_same_named_method_lands_on_the_free_fn() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_method(), free_fn(module_a(), "m")]);
    let call = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    let reference = use_by_name(&mut conn, "REFERENCES", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 2 });
    assert_eq!(edge_target(&conn, &call), (A_FREE_M.to_string(), true));
    assert_eq!(edge_target(&conn, &reference), (A_FREE_M.to_string(), true));
}

/// The incremental pass runs the same rule. Control: as above.
#[test]
fn a_diff_links_a_name_beside_a_same_named_method_to_the_free_fn() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_method(), free_fn(module_a(), "m")]);
    let at = gm472_at("src/user.rs", "krate::user");
    let run = member(at, "Function", "user::run", Vis::Public);
    let placeholder = container_placeholder(at, "krate::a", KEY_NAME, "m");
    let edge = usage_edge(&run.id, "CALLS", &placeholder);
    let edge_id = edge.id.clone();
    let diff = Diff { upsert_nodes: vec![run, placeholder], upsert_edges: vec![edge], ..Default::default() };
    assert_eq!(gm472_apply_and_link_diff(&mut conn, &diff), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge_id), (A_FREE_M.to_string(), true));
}

/// A name reached through a `pub use` hop (a `name` key walked into the
/// declaring module) gets the same rule at the depth it lands. Control: as
/// above.
#[test]
fn a_reexported_name_beside_a_same_named_method_lands_on_the_free_fn() {
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            gm472_type(),
            gm472_method(),
            free_fn(module_a(), "m"),
            gm472_reexport(gm472_at("src/named.rs", "krate::named"), "m", "krate::a", "m"),
        ],
    );
    let edge = use_by_name(&mut conn, "CALLS", "krate::named", "m");
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &edge), (A_FREE_M.to_string(), true));
}

/// The receiver type is looked up in the member's container, not its file:
/// a Go method may be declared in another file of its type's package.
/// Control: look the type up by the candidate's file (`type_in_file`) for
/// every candidate - the edge stays on its placeholder.
#[test]
fn a_member_whose_type_is_in_another_file_of_the_container_is_still_a_member() {
    let mut conn = setup();
    let types = gm472_member(gm472_at("src/a_types.rs", "krate::a"), "Type", "struct", &[("::", "T")]);
    upsert(&mut conn, vec![types, gm472_method(), free_fn(module_a(), "m")]);
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &edge), (A_FREE_M.to_string(), true));
}

/// A field and a method of one name are both members: nothing singles one
/// out, and the edge stays unresolved.
#[test]
fn a_name_matching_only_members_stays_unresolved() {
    let mut conn = setup();
    let getter = gm472_member(module_a(), "Function", "method", &[("::", "T"), ("::", "f")]);
    upsert(&mut conn, vec![gm472_type(), gm472_field(), getter]);
    let edge = use_by_name(&mut conn, "REFERENCES", "krate::a", "f");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    assert!(!edge_target(&conn, &edge).1, "a field and a method of one name: a name key must refuse");
}

/// Two free fns of one name beside a member are still two candidates.
/// Control: keep only the first non-member in
/// `Resolver::drop_type_members` - the edge lands on it.
#[test]
fn two_free_fns_of_one_name_stay_unresolved_beside_a_member() {
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            gm472_type(),
            gm472_method(),
            free_fn(module_a(), "m"),
            free_fn(gm472_at("src/a_cfg.rs", "krate::a"), "m"),
        ],
    );
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    assert!(!edge_target(&conn, &edge).1, "two free fns: a name key must refuse");
}

/// A candidate is a member only when its path's parent is a declared
/// `Type`: with `a::T` declared as a function, `a::T::m` is as good as
/// `a::m`. Control: drop the `kind` condition from `type_in_container` - the
/// edge lands on `a::m`.
#[test]
fn a_path_parent_that_is_not_a_type_does_not_make_a_member() {
    let mut conn = setup();
    let not_a_type = free_fn(module_a(), "T");
    upsert(&mut conn, vec![not_a_type, gm472_method(), free_fn(module_a(), "m")]);
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    assert!(!edge_target(&conn, &edge).1);
}

/// A trait-impl method's own path parent is no type (`a::<T as Tr>::m`);
/// its alias `a::T::m` makes it a member. Beside an inherent `T::m` there
/// is then no non-member, and the edge stays unresolved. Control: drop the
/// alias-suffix loop from `Resolver::is_type_member` - the edge lands on
/// the trait-impl method.
#[test]
fn a_trait_impl_method_is_a_member_through_its_alias() {
    let mut conn = setup();
    let mut trait_impl =
        gm472_member(module_a(), "Function", "trait_impl_method", &[("::", "<T as Tr>"), ("::", "m")]);
    trait_impl.alias_paths = vec![gm472_path("a", &[("::", "T"), ("::", "m")])];
    upsert(&mut conn, vec![gm472_type(), gm472_method(), trait_impl]);
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    assert!(!edge_target(&conn, &edge).1, "two methods of `T`: a name key must refuse");
}

/// A `qualifiedName` key gets no tie-break: a member and a non-member under
/// one qualifiedName stay ambiguous. Control: drop the `Key::Name` check at
/// the top of `Resolver::drop_type_members` - the edge lands on the
/// non-member.
#[test]
fn a_qualified_name_key_matching_a_member_and_a_non_member_stays_unresolved() {
    let mut conn = setup();
    let mut no_path = member(gm472_at("src/a_other.rs", "krate::a"), "Function", "a::T::m", Vis::Public);
    no_path.qualified_path = None;
    upsert(&mut conn, vec![gm472_type(), gm472_method(), no_path]);
    let at = gm472_at("src/user.rs", "krate::user");
    let run = member(at, "Function", "user::run", Vis::Public);
    let edge = use_through(
        &mut conn,
        vec![run],
        "Function:src/user.rs:user::run",
        "CALLS",
        container_placeholder(at, "krate::a", KEY_QUALIFIED_NAME, "a::T::m"),
    );
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    assert!(!edge_target(&conn, &edge).1, "a qualifiedName key must refuse two declarations");
}

// --- GM-568: type members dropped before the kind rule ---------------------
//
// Under a `name` key the members go before the kind filter, so a member
// cannot be linked for being the only candidate of the edge's kind: the
// shape of GM-519's fixtures t01 (`import { handler }` of a const beside a
// method `Router#handler`) and p01 (the same in Python). See
// docs/results/GM-519-member-visibility-findings.md, C1.

const A_VAR_M: &str = "Variable:src/a.rs:a::m";

/// `const m` declared at the top of `krate::a`, beside `gm472_method`.
fn module_var_m() -> NodeRecord {
    gm472_member(module_a(), "Variable", "const", &[("::", "m")])
}

/// A variable `m` and a method `T::m`: a call of `m` by name gets no edge,
/// neither onto the variable (not a `Function`) nor onto the method (a
/// member). Controls: restore `Resolver::sole_non_member` after the kind rule
/// (b259cd1^), or do not call `Resolver::drop_type_members` in `link` - the
/// edge lands on the method.
#[test]
fn a_call_by_name_beside_a_variable_and_a_same_named_method_stays_unresolved() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_method(), module_var_m()]);
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    let (target, resolved) = edge_target(&conn, &edge);
    assert!(!resolved, "a name key must not land on a member: {target}");
    assert_ne!(target, GM472_M);
}

/// The incremental pass runs the same rule. Controls: as above.
#[test]
fn a_diff_leaves_a_call_by_name_beside_a_variable_and_a_same_named_method_unresolved() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_method(), module_var_m()]);
    let at = gm472_at("src/user.rs", "krate::user");
    let run = member(at, "Function", "user::run", Vis::Public);
    let placeholder = container_placeholder(at, "krate::a", KEY_NAME, "m");
    let edge = usage_edge(&run.id, "CALLS", &placeholder);
    let edge_id = edge.id.clone();
    let diff = Diff { upsert_nodes: vec![run, placeholder], upsert_edges: vec![edge], ..Default::default() };
    assert_eq!(gm472_apply_and_link_diff(&mut conn, &diff), LinkSummary { linked_edges: 0 });
    let (target, resolved) = edge_target(&conn, &edge_id);
    assert!(!resolved, "a name key must not land on a member: {target}");
    assert_ne!(target, GM472_M);
}

/// A `REFERENCES` edge has no kind rule: beside the method it lands on the
/// variable, as before GM-568. Control: return all of `candidates` at the top
/// of `Resolver::drop_type_members` - the edge stays on its placeholder.
#[test]
fn a_reference_by_name_beside_a_variable_and_a_same_named_method_lands_on_the_variable() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_method(), module_var_m()]);
    let edge = use_by_name(&mut conn, "REFERENCES", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (A_VAR_M.to_string(), true));
}

/// Members alone are kept: a name matching only a method links to it.
/// Control: make `Resolver::drop_type_members` return the non-members even
/// when there are none (drop its `candidates.len() < 2` shortcut and its
/// `non_members.is_empty()` return) - the edge stays on its placeholder.
#[test]
fn a_name_matching_only_one_member_links_to_it() {
    let mut conn = setup();
    upsert(&mut conn, vec![gm472_type(), gm472_method()]);
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "m");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (GM472_M.to_string(), true));
}

/// A field and a method of one name, called by name: both are members, so
/// both stay, and the kind rule picks the method, as before GM-568.
/// Control: as above.
#[test]
fn a_call_by_name_matching_a_field_and_a_method_links_the_method() {
    let mut conn = setup();
    let method = gm472_member(module_a(), "Function", "method", &[("::", "T"), ("::", "f")]);
    upsert(&mut conn, vec![gm472_type(), gm472_field(), method]);
    let edge = use_by_name(&mut conn, "CALLS", "krate::a", "f");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:src/a.rs:a::T::f".to_string(), true));
}

/// A `qualifiedName` key keeps its members: a variable and the method under
/// one qualifiedName, called, land on the method by the kind rule. Control:
/// drop the `Key::Name` check at the top of `Resolver::drop_type_members` -
/// the method is dropped and the edge stays on its placeholder.
#[test]
fn a_qualified_name_key_keeps_the_member_the_kind_rule_picks() {
    let mut conn = setup();
    let mut no_path = member(gm472_at("src/a_other.rs", "krate::a"), "Variable", "a::T::m", Vis::Public);
    no_path.qualified_path = None;
    upsert(&mut conn, vec![gm472_type(), gm472_method(), no_path]);
    let at = gm472_at("src/user.rs", "krate::user");
    let run = member(at, "Function", "user::run", Vis::Public);
    let edge = use_through(
        &mut conn,
        vec![run],
        "Function:src/user.rs:user::run",
        "CALLS",
        container_placeholder(at, "krate::a", KEY_QUALIFIED_NAME, "a::T::m"),
    );
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (GM472_M.to_string(), true));
}

// --- GM-479: private imports reached through `use super::*` ----------------
//
// The rows the Rust plugin sends for
// `mod user { use crate::m::P; mod tests { use super::*; … P::load(1) } }`
// with `tests` file-backed (`src/user/tests.rs`), and a sibling
// `mod other { use crate::user::*; … P::load(1); crate::user::P::load(1) }`.
// A private `use` is a re-export row of `container(<its module>)`
// visibility, which only that module and its descendants may follow. See
// docs/architecture/gm-479-use-super-private-imports.md.

const GM479_LOAD: &str = "Function:src/m.rs:m::P::load";

fn gm479_m() -> At<'static> {
    gm472_at("src/m.rs", "krate::m")
}
fn gm479_user() -> At<'static> {
    gm472_at("src/user.rs", "krate::user")
}
fn gm479_tests() -> At<'static> {
    At {
        file: "src/user/tests.rs",
        language: "rust",
        container: "krate::user::tests",
        parent: Some("krate::user"),
    }
}
fn gm479_other() -> At<'static> {
    gm472_at("src/other.rs", "krate::other")
}

/// A private `use` row: published in `at`, visible in `at.container` only.
fn gm479_private(at: At, published: &str, scope: &str, key: &str) -> NodeRecord {
    let mut node = container_reexport(at, published, scope, key);
    node.visibility = VISIBILITY_CONTAINER.to_string();
    node.visibility_container = Some(at.container.to_string());
    node
}

/// A `qualifiedName` placeholder for `<head>::load` addressed at `scope`, with
/// its `keyPath`.
fn gm479_load_at(at: At, scope: &str, head: &str) -> NodeRecord {
    let path = gm472_path(scope.trim_start_matches("krate::"), &[("::", head), ("::", "load")]);
    let mut node = container_placeholder(at, scope, KEY_QUALIFIED_NAME, &path.display());
    node.target.as_mut().unwrap().key_path = Some(path);
    node
}

/// `src/m.rs`: `P` and `P::load`.
fn gm479_m_diff() -> Diff {
    let nodes = vec![
        gm472_member(gm479_m(), "Type", "struct", &[("::", "P")]),
        gm472_member(gm479_m(), "Function", "method", &[("::", "P"), ("::", "load")]),
    ];
    Diff { upsert_nodes: nodes, ..Default::default() }
}

/// `src/user.rs`: `mod tests;` and the private `use crate::m::P;`.
fn gm479_user_diff(with_use: bool) -> Diff {
    let mut nodes = vec![member(gm479_user(), "Module", "user::tests", Vis::Container("krate::user"))];
    if with_use {
        nodes.push(gm479_private(gm479_user(), "P", "krate::m", "P"));
    }
    Diff { upsert_nodes: nodes, ..Default::default() }
}

/// A file whose one function `<module>::<function>` calls each of `calls`
/// (`(scope, head)`), with the module's private glob of `glob_of`. Returns
/// the diff and one edge id per call.
fn gm479_caller_diff(at: At, function: &str, glob_of: &str, calls: &[(&str, &str)]) -> (Diff, Vec<String>) {
    let caller = member(at, "Function", function, Vis::Container(at.container));
    let caller_id = caller.id.clone();
    let mut nodes = vec![caller, gm479_private(at, REEXPORT_ALL_NAME, glob_of, REEXPORT_ALL_NAME)];
    let mut edges = Vec::new();
    for (scope, head) in calls {
        let placeholder = gm479_load_at(at, scope, head);
        edges.push(usage_edge(&caller_id, "CALLS", &placeholder));
        nodes.push(placeholder);
    }
    let ids = edges.iter().map(|edge| edge.id.clone()).collect();
    (Diff { upsert_nodes: nodes, upsert_edges: edges, ..Default::default() }, ids)
}

fn gm479_tests_diff() -> (Diff, Vec<String>) {
    gm479_caller_diff(gm479_tests(), "user::tests::loads", "krate::user", &[("krate::user::tests", "P")])
}

fn gm479_other_diff() -> (Diff, Vec<String>) {
    gm479_caller_diff(
        gm479_other(),
        "other::calls",
        "krate::user",
        &[("krate::other", "P"), ("krate::user", "P")],
    )
}

/// `tests` → its glob → `user` → `user`'s private `use` → `m::P`, and the
/// member beside it: the test module's call links.
///
/// Control: remove the parent's private row (`gm479_user_diff(false)`, the
/// plugin before GM-479) - nothing links.
#[test]
fn gm479_a_child_module_reaches_its_parents_private_import_through_its_glob() {
    let mut conn = setup();
    let (tests, edges) = gm479_tests_diff();
    for diff in [gm479_m_diff(), gm479_user_diff(true), tests] {
        apply_diff(&mut conn, &diff).unwrap();
    }
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edges[0]), (GM479_LOAD.to_string(), true));
}

/// `user.rs` is already indexed (`mod tests;`, so container `krate::user`
/// exists) and the test call is waiting, unresolved, when a diff carrying
/// only the new private `use crate::m::P;` row arrives: the row alone must
/// wake the call. No declaration is in that diff and no container is new, so
/// nothing but the row's own seed can.
///
/// Control: drop the `is_reexport` arm of `seeds` (its `named.push` loop) -
/// the second `link_diff` links 0.
#[test]
fn gm479_a_private_row_arriving_alone_wakes_the_call_waiting_on_it() {
    let mut conn = setup();
    let (tests, edges) = gm479_tests_diff();
    for diff in [gm479_m_diff(), gm479_user_diff(false), tests] {
        apply_diff(&mut conn, &diff).unwrap();
        link_diff(&mut conn, &diff).unwrap();
    }
    assert!(!edge_target(&conn, &edges[0]).1, "nothing reaches `P` before the row");

    let row =
        Diff { upsert_nodes: vec![gm479_private(gm479_user(), "P", "krate::m", "P")], ..Default::default() };
    apply_diff(&mut conn, &row).unwrap();
    assert_eq!(link_diff(&mut conn, &row).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edges[0]), (GM479_LOAD.to_string(), true));
}

/// A sibling cannot follow `user`'s private `use`, neither through its own
/// glob of `user` nor by addressing `user` directly (`crate::user::P::load`):
/// `krate::other`'s chain does not contain `krate::user`. The test module's
/// call, in the same index, still links.
///
/// Control: drop the `restricted_to` check from `Resolver::walk` - both
/// sibling calls link onto `m::P::load`.
#[test]
fn gm479_a_sibling_cannot_follow_a_private_import() {
    let mut conn = setup();
    let (tests, tests_edges) = gm479_tests_diff();
    let (other, other_edges) = gm479_other_diff();
    for diff in [gm479_m_diff(), gm479_user_diff(true), tests, other] {
        apply_diff(&mut conn, &diff).unwrap();
    }
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &tests_edges[0]), (GM479_LOAD.to_string(), true));
    for edge in &other_edges {
        assert!(!edge_target(&conn, edge).1, "a sibling followed a private import: {edge}");
    }
}

/// Every order of the four files, linked incrementally, ends where one
/// `link_all` does - including the parent's `use` arriving after the
/// file-backed `tests.rs` that waits on it.
///
/// Not a control for the `is_reexport` arm of `seeds`: `user.rs`'s diff also
/// creates container `krate::user`, which wakes the waiting call through
/// `requesters_below_new_containers` with or without that arm.
/// `gm479_a_private_row_arriving_alone_wakes_the_call_waiting_on_it` pins it.
#[test]
fn gm479_link_all_and_link_diff_agree_whatever_order_the_files_arrive_in() {
    let diffs = || {
        let (tests, _) = gm479_tests_diff();
        let (other, _) = gm479_other_diff();
        vec![gm479_m_diff(), gm479_user_diff(true), tests, other]
    };
    let mut bulk = setup();
    for diff in diffs() {
        apply_diff(&mut bulk, &diff).unwrap();
    }
    link_all(&mut bulk).unwrap();
    let reference = usage_edges(&bulk);
    let (_, tests_edges) = gm479_tests_diff();
    assert!(reference.contains(&(tests_edges[0].clone(), GM479_LOAD.to_string(), true)), "{reference:?}");

    let mut orders: Vec<[usize; 4]> = Vec::new();
    for a in 0..4 {
        for b in (0..4).filter(|&b| b != a) {
            for c in (0..4).filter(|&c| c != a && c != b) {
                orders.push([a, b, c, 6 - a - b - c]);
            }
        }
    }
    assert_eq!(orders.len(), 24);
    for order in orders {
        let mut pending: Vec<Option<Diff>> = diffs().into_iter().map(Some).collect();
        let mut incremental = setup();
        for index in order {
            let diff = pending[index].take().unwrap();
            apply_diff(&mut incremental, &diff).unwrap();
            link_diff(&mut incremental, &diff).unwrap();
        }
        assert_eq!(usage_edges(&incremental), reference, "file order {order:?}");
    }
}

// --- GM-479: an explicit `use` shadows a glob in the same scope -------------
//
// `mod user { use <named>::Error; use crate::x::*; mod tests { use super::*;
// … Error::new() } }`, with `x::Error::new` declared. Rust takes the explicit
// `use` over the glob, whether it names a project item or an external one.

/// `src/<module>.rs` declaring `Error` and `Error::new`.
fn gm479_error_diff(file: &'static str, module: &'static str) -> Diff {
    let at = gm472_at(file, module);
    let nodes = vec![
        gm472_member(at, "Type", "struct", &[("::", "Error")]),
        gm472_member(at, "Function", "method", &[("::", "Error"), ("::", "new")]),
    ];
    Diff { upsert_nodes: nodes, ..Default::default() }
}

/// An `Error::new` call from `at`'s function `function`, addressed at `at`'s
/// own container, with `at`'s private glob of `krate::user`. Returns the diff
/// and the call's edge id.
fn gm479_error_caller(at: At, function: &str) -> (Diff, String) {
    let caller = member(at, "Function", function, Vis::Container(at.container));
    let path = gm472_path(at.container.trim_start_matches("krate::"), &[("::", "Error"), ("::", "new")]);
    let mut placeholder = container_placeholder(at, at.container, KEY_QUALIFIED_NAME, &path.display());
    placeholder.target.as_mut().unwrap().key_path = Some(path);
    let edge = usage_edge(&caller.id, "CALLS", &placeholder);
    let id = edge.id.clone();
    let glob = gm479_private(at, REEXPORT_ALL_NAME, "krate::user", REEXPORT_ALL_NAME);
    (
        Diff {
            upsert_nodes: vec![caller, glob, placeholder],
            upsert_edges: vec![edge],
            ..Default::default()
        },
        id,
    )
}

/// Indexes `x.rs`, `y.rs`, `user.rs` (`mod tests;`, `rows`) and the test
/// module's `Error::new` call, links everything, and returns the call's edge.
fn gm479_link_error_call(rows: Vec<NodeRecord>) -> (Connection, String) {
    let mut conn = setup();
    let mut user = gm479_user_diff(false);
    user.upsert_nodes.extend(rows);
    let (tests, edge) = gm479_error_caller(gm479_tests(), "user::tests::loads");
    for diff in
        [gm479_error_diff("src/x.rs", "krate::x"), gm479_error_diff("src/y.rs", "krate::y"), user, tests]
    {
        apply_diff(&mut conn, &diff).unwrap();
    }
    link_all(&mut conn).unwrap();
    (conn, edge)
}

fn gm479_user_glob_of_x() -> NodeRecord {
    gm479_private(gm479_user(), REEXPORT_ALL_NAME, "krate::x", REEXPORT_ALL_NAME)
}

/// `use std::io::Error; use crate::x::*;`: the explicit row leads to the
/// external crate, where nothing is declared, and it still shadows the glob,
/// so the call stays unresolved rather than linking `x::Error::new`.
///
/// Control: drop the named-shadowing step of `Resolver::walk` (the
/// `hops.retain(|hop| hop.named)` block) - the call links
/// `x::Error::new`.
#[test]
fn gm479_an_external_named_use_shadows_a_glob_and_leaves_the_call_unresolved() {
    let named = gm479_private(gm479_user(), "Error", "std::io", "Error");
    let (conn, edge) = gm479_link_error_call(vec![named, gm479_user_glob_of_x()]);
    assert!(!edge_target(&conn, &edge).1, "{:?}", edge_target(&conn, &edge));
}

/// `use crate::y::Error; use crate::x::*;`: the explicit row wins, and the
/// call links `y::Error::new`, not `x`'s.
///
/// Control: drop the named-shadowing step of `Resolver::walk` (the
/// `hops.retain(|hop| hop.named)` block) - `x` and `y` answer at the
/// same depth and the call stays unresolved.
#[test]
fn gm479_a_project_named_use_shadows_a_glob_and_links_its_own_item() {
    let named = gm479_private(gm479_user(), "Error", "krate::y", "Error");
    let (conn, edge) = gm479_link_error_call(vec![named, gm479_user_glob_of_x()]);
    assert_eq!(edge_target(&conn, &edge), ("Function:src/y.rs:y::Error::new".to_string(), true));
}

/// A named row shadows the scope's globs even for a requester that may not
/// follow it: `user` has the private `use crate::y::Error;` and a
/// `pub use crate::x::*;`. In rustc the explicit import hides `x::Error` from
/// `user`'s namespace, so the sibling `other`, globbing `user`, cannot reach
/// any `Error` (it does not compile) and its call stays unresolved rather
/// than linking `x::Error::new`. The test module, which may follow the
/// private row, gets `y::Error::new`.
///
/// Control: in `Resolver::walk`, apply the named-shadowing step only to the
/// rows left after the `restricted_to` check - `other`'s call links
/// `x::Error::new`.
#[test]
fn gm479_a_named_row_shadows_globs_even_for_a_requester_that_cannot_follow_it() {
    let named = gm479_private(gm479_user(), "Error", "krate::y", "Error");
    let public_glob = container_reexport(gm479_user(), REEXPORT_ALL_NAME, "krate::x", REEXPORT_ALL_NAME);
    let mut conn = setup();
    let mut user = gm479_user_diff(false);
    user.upsert_nodes.extend([named, public_glob]);
    let (tests, tests_edge) = gm479_error_caller(gm479_tests(), "user::tests::loads");
    let (other, other_edge) = gm479_error_caller(gm479_other(), "other::calls");
    for diff in [
        gm479_error_diff("src/x.rs", "krate::x"),
        gm479_error_diff("src/y.rs", "krate::y"),
        user,
        tests,
        other,
    ] {
        apply_diff(&mut conn, &diff).unwrap();
    }
    link_all(&mut conn).unwrap();
    assert!(!edge_target(&conn, &other_edge).1, "{:?}", edge_target(&conn, &other_edge));
    assert_eq!(edge_target(&conn, &tests_edge), ("Function:src/y.rs:y::Error::new".to_string(), true));
}

// --- Only a language that declares it shadows a glob -----------------------
//
// ADR 0020: `[plugin.reexports] named_shadows_glob` decides, per language,
// whether a named re-export row hides the same scope's `*` rows. Rust and
// TypeScript declare it; Python (the later import binds) does not.

const GM490_Y_NEW: &str = "Function:src/y.rs:y::Error::new";
const GM490_PY_A: &str = "Function:pkg/a.py:pkg.a.f";
const GM490_PY_B: &str = "Function:pkg/b.py:pkg.b.f";

/// The Rust named-over-glob fixture above, unlinked: `mod user { use crate::y::Error; use
/// crate::x::*; mod tests { use super::*; … Error::new() } }`, with
/// `x::Error::new` and `y::Error::new` both declared. One diff per file;
/// returns the diffs and the call's edge id.
fn gm490_rust_diffs() -> (Vec<Diff>, String) {
    let mut user = gm479_user_diff(false);
    user.upsert_nodes
        .extend([gm479_private(gm479_user(), "Error", "krate::y", "Error"), gm479_user_glob_of_x()]);
    let (tests, edge) = gm479_error_caller(gm479_tests(), "user::tests::loads");
    (
        vec![gm479_error_diff("src/x.rs", "krate::x"), gm479_error_diff("src/y.rs", "krate::y"), user, tests],
        edge,
    )
}

fn gm490_py_at(file: &'static str, module: &'static str, parent: Option<&'static str>) -> At<'static> {
    At { file, language: "python", container: module, parent }
}

/// The acceptance criterion's Python fixture, unlinked, as the Python plugin
/// states it (container-scoped rows, `crate::extractor::emit::reexport`):
/// `pkg/__init__.py` does `from .a import f` on line 0 (only when `named`)
/// and then `from .b import *`; `pkg.a` and `pkg.b` both declare `f`;
/// `user.py` does `from pkg import f` and calls it. Python binds `f` to
/// `pkg.b.f`, the later star import's item. One diff per file (`[a, b,
/// __init__, user]`); returns the diffs and the call's edge id.
fn gm490_python_diffs(named: bool) -> (Vec<Diff>, String) {
    let rows: &[PyRow] =
        if named { &[PyRow::Named("pkg.a"), PyRow::Star("pkg.b")] } else { &[PyRow::Star("pkg.b")] };
    gm496_python_diffs(rows, &["pkg.a", "pkg.b"])
}

/// One import statement of `pkg/__init__.py`, re-exporting `f` from a module.
#[derive(Clone, Copy)]
enum PyRow {
    /// `from .<module> import f`, published through `__all__`.
    Named(&'static str),
    /// `from .<module> import *`.
    Star(&'static str),
}

/// `pkg/__init__.py` holding `rows`, each one a statement on the line of its
/// index (the plugin places a named row at its import statement),
/// every module in `providers` declaring `f`, and `user.py` calling `pkg`'s
/// `f`. One diff per provider in order, then `__init__`, then `user`;
/// returns the diffs and the call's edge id.
fn gm496_python_diffs(rows: &[PyRow], providers: &[&str]) -> (Vec<Diff>, String) {
    let init = gm490_py_at("pkg/__init__.py", "pkg", None);
    let rows: Vec<NodeRecord> = rows
        .iter()
        .enumerate()
        .map(|(line, row)| {
            let mut node = match *row {
                PyRow::Named(module) => container_reexport(init, "f", module, "f"),
                PyRow::Star(module) => container_reexport(init, REEXPORT_ALL_NAME, module, REEXPORT_ALL_NAME),
            };
            node.start_line = i64::try_from(line).unwrap();
            node
        })
        .collect();
    let nodes = |nodes: Vec<NodeRecord>| Diff { upsert_nodes: nodes, ..Default::default() };
    let mut diffs: Vec<Diff> = providers
        .iter()
        .map(|module| {
            let file = format!("{}.py", module.replace('.', "/"));
            let at = At { file: &file, language: "python", container: module, parent: Some("pkg") };
            nodes(vec![member(at, "Function", &format!("{module}.f"), Vis::Public)])
        })
        .collect();
    let user = gm490_py_at("user.py", "user", None);
    let caller = member(user, "Function", "user.run", Vis::Public);
    let placeholder = container_placeholder(user, "pkg", KEY_NAME, "f");
    let edge = usage_edge(&caller.id, "CALLS", &placeholder);
    let id = edge.id.clone();
    diffs.push(nodes(rows));
    diffs.push(Diff {
        upsert_nodes: vec![caller, placeholder],
        upsert_edges: vec![edge],
        ..Default::default()
    });
    (diffs, id)
}

fn gm490_apply(conn: &mut Connection, diffs: &[Diff]) {
    for diff in diffs {
        apply_diff(conn, diff).unwrap();
    }
}

/// `export { mutate } from "<named_target>"; export * from "./b";` in
/// `index.ts`, with `mutate` declared in `a.ts` and `b.ts`, and a call of
/// `index.ts`'s `mutate`. Unlinked; returns the call's edge id.
fn gm490_ts_barrel(conn: &mut Connection, named_target: &str) -> String {
    upsert(
        conn,
        vec![
            symbol("caller.ts", "run", "Function", true),
            reexport_node("index.ts", "mutate", named_target, "mutate"),
            reexport_all("index.ts", "b.ts"),
            symbol("a.ts", "mutate", "Function", true),
            symbol("b.ts", "mutate", "Function", true),
        ],
    );
    seed_usage(conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate")
}

/// ES modules: an explicit `export { mutate } from "./a"` beats the same
/// barrel's `export * from "./b"`, so the call links `a.ts`'s `mutate`. With
/// no rules the two rows sit at one depth and the call stays unresolved,
/// which is what makes the first assertion the rule's doing.
///
/// Control: drop `"typescript"` from `bundled_rules` (or the
/// `hops.retain(..)` step of `Resolver::walk`) - the call stays unresolved.
#[test]
fn gm490_a_typescript_named_reexport_shadows_an_export_star_of_the_same_name() {
    let mut conn = setup();
    let edge = gm490_ts_barrel(&mut conn, "a.ts");
    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:a.ts:mutate".to_string(), true));

    let mut unruled = setup();
    let edge = gm490_ts_barrel(&mut unruled, "a.ts");
    super::link_all(&mut unruled, &LinkRules::default()).unwrap();
    assert!(!edge_target(&unruled, &edge).1, "{:?}", edge_target(&unruled, &edge));
}

/// The TypeScript named row still shadows the glob when it leads nowhere
/// (`./gone` is not indexed): the call stays unresolved rather than linking
/// `b.ts`'s `mutate`, as for Rust's external `use`.
///
/// Control: drop `"typescript"` from `bundled_rules` - the call links
/// `b.ts`'s `mutate`.
#[test]
fn gm490_a_typescript_named_reexport_that_leads_nowhere_still_shadows_the_glob() {
    let mut conn = setup();
    let edge = gm490_ts_barrel(&mut conn, "gone.ts");
    link_all(&mut conn).unwrap();
    assert!(!edge_target(&conn, &edge).1, "{:?}", edge_target(&conn, &edge));
}

/// In Python an explicit import followed by a
/// star import that provides the same name binds it to the star import's
/// item, so under the bundled rules (Python's `later_import_binds`) the call
/// links `pkg.b.f` - in a whole pass and in incremental passes whichever way
/// round the files arrive. Under rules with no Python rule the
/// two rows sit at one depth and the call stays unresolved, which is what
/// makes the first assertion the rule's doing. Without the explicit import
/// the star import alone links `pkg.b.f`, so the walk does reach it.
///
/// Control: drop the `later_binding` block in `Resolver::walk_capped` (or
/// remove `later_import_binds = true` from `plugins/python/plugin.toml`) -
/// the call stays unresolved.
#[test]
fn gm496_a_python_star_import_after_an_explicit_import_binds_the_name() {
    let (diffs, edge) = gm490_python_diffs(true);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM490_PY_B));

    let mut unruled = setup();
    gm490_apply(&mut unruled, &diffs);
    super::link_all(&mut unruled, &glob_shadowing_only()).unwrap();
    let (target, resolved) = edge_target(&unruled, &edge);
    assert!(!resolved, "linked {target} with no Python rule");

    let (diffs, edge) = gm490_python_diffs(false);
    let mut glob_only = setup();
    gm490_apply(&mut glob_only, &diffs);
    link_all(&mut glob_only).unwrap();
    assert_eq!(edge_target(&glob_only, &edge), (GM490_PY_B.to_string(), true));
}

/// Each row carries its own language's rule: one store, rules for Rust only,
/// a Rust scope and a Python scope with the same named-plus-glob shape. The
/// Rust call links the named `use`'s `y::Error::new`; the Python call stays
/// unresolved.
///
/// Controls: in `Resolver::hops`, set `named_shadows_glob` from whether any
/// language declares the rule rather than from the row's own language - the
/// Python call links `pkg.a.f`; set it to `false` - the Rust call stays
/// unresolved.
#[test]
fn gm490_each_row_follows_its_own_languages_rule() {
    let (rust, rust_edge) = gm490_rust_diffs();
    let (python, python_edge) = gm490_python_diffs(true);
    let mut conn = setup();
    gm490_apply(&mut conn, &rust);
    gm490_apply(&mut conn, &python);

    super::link_all(&mut conn, &LinkRules::with_named_shadows_glob(["rust"])).unwrap();

    assert_eq!(edge_target(&conn, &rust_edge), (GM490_Y_NEW.to_string(), true));
    let (target, resolved) = edge_target(&conn, &python_edge);
    assert!(!resolved, "the Python call linked {target}");
}

/// No rules is no shadowing, for every language: the Rust fixture,
/// whose named row wins under Rust's rule, leaves the call unresolved.
///
/// Control: make `LinkRules::named_shadows_glob` answer `true` for a language
/// it does not hold - the call links `y::Error::new`.
#[test]
fn gm490_default_rules_shadow_nothing() {
    let (rust, edge) = gm490_rust_diffs();
    let mut conn = setup();
    gm490_apply(&mut conn, &rust);
    super::link_all(&mut conn, &LinkRules::default()).unwrap();
    assert!(!edge_target(&conn, &edge).1, "{:?}", edge_target(&conn, &edge));
}

/// `IndexStore` links under the rules it was given and none by default, on
/// both of its linking paths: the whole-project `link_all` and a watcher
/// diff's `apply_diff_linked`.
///
/// Controls: make `IndexStore::new` start from the Rust rule - the first
/// assertion fails; pass `&LinkRules::default()` in `IndexStore::link_all` -
/// the second fails; pass it in `apply_and_link` - the third fails.
#[test]
fn gm490_an_index_store_links_under_its_own_rules() {
    use crate::storage::index_store::{IndexStore, Unit};

    let (rust, edge) = gm490_rust_diffs();
    let unlinked = || {
        let mut conn = setup();
        gm490_apply(&mut conn, &rust);
        conn
    };
    let rules = || LinkRules::with_named_shadows_glob(["rust"]);

    let plain = IndexStore::new(unlinked());
    assert_eq!(plain.link_rules(), &LinkRules::default());
    plain.link_all().unwrap();
    assert!(!plain.with(|conn| edge_target(conn, &edge)).1, "IndexStore::new shadowed a glob");

    let ruled = IndexStore::new(unlinked()).with_link_rules(rules());
    ruled.link_all().unwrap();
    assert_eq!(ruled.with(|conn| edge_target(conn, &edge)), (GM490_Y_NEW.to_string(), true));

    let watched = IndexStore::new(setup()).with_link_rules(rules());
    for diff in &rust {
        watched.unit(Unit::WatcherApply, |writer| writer.apply_diff_linked(diff, "test")).unwrap();
    }
    assert_eq!(watched.with(|conn| edge_target(conn, &edge)), (GM490_Y_NEW.to_string(), true));
}

// --- GM-491: link_diff reopens a link a new provider changes ----------------
//
// docs/architecture/gm-491-link-diff-star-provider.md. A linked edge keeps the
// placeholder it came from in `edges.linkedFrom`, so a woken placeholder is
// decided again and its edge ends where `link_all` would leave it.

/// Every edge row, every column the linker writes, in id order.
type FullEdge = (String, String, String, String, String, bool, Option<String>);

fn gm491_edges(conn: &Connection) -> Vec<FullEdge> {
    conn.prepare("SELECT id, fromId, toId, kind, source, resolved, linkedFrom FROM edges ORDER BY id")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn gm491_linked_from(conn: &Connection, edge_id: &str) -> Option<String> {
    conn.query_row("SELECT linkedFrom FROM edges WHERE id = ?1", params![edge_id], |row| row.get(0)).unwrap()
}

/// `link_all` on a fresh store holding `diffs`: the reference end state.
fn gm491_reference<'a>(diffs: impl IntoIterator<Item = &'a Diff>) -> Vec<FullEdge> {
    let mut conn = setup();
    for diff in diffs {
        apply_diff(&mut conn, diff).unwrap();
    }
    link_all(&mut conn).unwrap();
    gm491_edges(&conn)
}

fn gm491_apply_and_link_diff(conn: &mut Connection, diff: &Diff) -> LinkSummary {
    apply_diff(conn, diff).unwrap();
    link_diff(conn, diff).unwrap()
}

/// The acceptance criterion: for all 24 arrival orders of the four Python
/// files (`__init__`, `a`, `user`, `b`), `link_diff` after each file leaves
/// exactly the edges `link_all` leaves on a fresh store holding the same
/// files - after every step, not only at the end, and every column.
///
/// Control: restore `if edge_kinds.is_empty() { continue; }` semantics for a
/// linked placeholder in `link` (collect the kinds with `toId = ?1` only, as
/// before GM-491) - the 12 orders where one `f` is linked before the other
/// arrives fail (6 end on `pkg.a.f`, 6 on `pkg.b.f`).
#[test]
fn gm491_link_diff_agrees_with_link_all_in_every_arrival_order() {
    let (diffs, edge) = gm490_python_diffs(true);
    let mut orders: Vec<[usize; 4]> = Vec::new();
    for a in 0..4 {
        for b in (0..4).filter(|&b| b != a) {
            for c in (0..4).filter(|&c| c != a && c != b) {
                orders.push([a, b, c, 6 - a - b - c]);
            }
        }
    }
    assert_eq!(orders.len(), 24);

    let mut disagreements = Vec::new();
    for order in orders {
        let mut incremental = setup();
        for step in 0..order.len() {
            gm491_apply_and_link_diff(&mut incremental, &diffs[order[step]]);
            let reference = gm491_reference(order[..=step].iter().map(|&index| &diffs[index]));
            let got = gm491_edges(&incremental);
            if got != reference {
                disagreements.push(format!("order {order:?} after step {step}: {got:?} != {reference:?}"));
            }
        }
    }
    assert!(disagreements.is_empty(), "{} disagreements:\n{}", disagreements.len(), disagreements.join("\n"));

    // The agreed end state is the later star import's item.
    let mut all = setup();
    gm490_apply(&mut all, &diffs);
    link_all(&mut all).unwrap();
    assert_eq!(edge_target(&all, &edge), (GM490_PY_B.to_string(), true));
}

/// The reported order (`__init__`, `a`, `user`, `b`) under rules with no
/// Python rule, where the two rows tie: the call links the only `f` there is
/// when `user` arrives, with its placeholder recorded; when `b` arrives the
/// two `f`s tie and the edge goes back onto its placeholder, unresolved, with
/// the provenance cleared. (Under the bundled rules the later star import
/// binds instead: `gm496_a_late_star_import_provider_moves_the_named_answer`.)
///
/// Control: as for the test above - the edge stays on `pkg.a.f`.
#[test]
fn gm491_a_late_star_import_provider_unlinks_the_named_answer() {
    let (diffs, edge) = gm490_python_diffs(true);
    let placeholder = diffs[3].upsert_nodes[1].id.clone();
    assert!(placeholder.starts_with("pending"), "{placeholder}");
    let [a, b, init, user] = [&diffs[0], &diffs[1], &diffs[2], &diffs[3]];
    let rules = glob_shadowing_only();
    let step = |conn: &mut Connection, diff: &Diff| {
        apply_diff(conn, diff).unwrap();
        super::link_diff(conn, diff, &rules).unwrap()
    };

    let mut conn = setup();
    step(&mut conn, init);
    step(&mut conn, a);
    assert_eq!(step(&mut conn, user), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_A.to_string(), true));
    assert_eq!(gm491_linked_from(&conn, &edge), Some(placeholder.clone()));

    assert_eq!(step(&mut conn, b), LinkSummary::default());
    assert_eq!(edge_target(&conn, &edge), (placeholder, false));
    assert_eq!(gm491_linked_from(&conn, &edge), None);
}

/// The reported order (`__init__`, `a`, `user`, `b`) under the bundled
/// rules: before `b` arrives its star import provides nothing, so the
/// earlier named import binds and the call links `pkg.a.f`; when `b` arrives
/// the later star import provides `f` and binds it, and the edge moves to
/// `pkg.b.f`, still linked from its placeholder.
///
/// Controls: in `Resolver::later_binding`, let a `*` row win without the
/// `provides` probe - the call is unresolved after `user`; drop the
/// `later_binding` block - the edge goes back onto its placeholder when `b`
/// arrives.
#[test]
fn gm496_a_late_star_import_provider_moves_the_named_answer() {
    let (diffs, edge) = gm490_python_diffs(true);
    let placeholder = diffs[3].upsert_nodes[1].id.clone();
    let [a, b, init, user] = [&diffs[0], &diffs[1], &diffs[2], &diffs[3]];

    let mut conn = setup();
    gm491_apply_and_link_diff(&mut conn, init);
    gm491_apply_and_link_diff(&mut conn, a);
    assert_eq!(gm491_apply_and_link_diff(&mut conn, user), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_A.to_string(), true));

    assert_eq!(gm491_apply_and_link_diff(&mut conn, b), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_B.to_string(), true));
    assert_eq!(gm491_linked_from(&conn, &edge), Some(placeholder));
}

/// `caller.ts` calls `index.ts`'s `mutate`; `a.ts` and `b.ts` both declare
/// it; `index.ts` has only `export * from "./b"`. Unlinked; returns the diff
/// and the call's edge id.
fn gm491_ts_glob_only() -> (Diff, String) {
    let placeholder = placeholder_node("caller.ts", "index.ts", "mutate");
    let edge = usage_edge("Function:caller.ts:run", "CALLS", &placeholder);
    let id = edge.id.clone();
    (
        Diff {
            upsert_nodes: vec![
                symbol("caller.ts", "run", "Function", true),
                symbol("a.ts", "mutate", "Function", true),
                symbol("b.ts", "mutate", "Function", true),
                reexport_all("index.ts", "b.ts"),
                placeholder,
            ],
            upsert_edges: vec![edge],
            ..Default::default()
        },
        id,
    )
}

/// A move from one single answer to another: the call is linked to `b.ts`'s
/// `mutate` through `export *`, then `export { mutate } from "./a"` arrives
/// in the barrel, and under TypeScript's `named_shadows_glob` the call moves
/// to `a.ts`'s `mutate` - counted as a link - as `link_all` gives.
///
/// Control: as for `gm491_link_diff_agrees_with_link_all_in_every_arrival_order`
/// - the call stays on `b.ts`.
#[test]
fn gm491_a_late_named_reexport_moves_a_typescript_link() {
    let (glob_only, edge) = gm491_ts_glob_only();
    let named = Diff {
        upsert_nodes: vec![reexport_node("index.ts", "mutate", "a.ts", "mutate")],
        ..Default::default()
    };

    let mut conn = setup();
    assert_eq!(gm491_apply_and_link_diff(&mut conn, &glob_only), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:b.ts:mutate".to_string(), true));

    assert_eq!(gm491_apply_and_link_diff(&mut conn, &named), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge), ("Function:a.ts:mutate".to_string(), true));
    assert_eq!(gm491_edges(&conn), gm491_reference([&glob_only, &named]));
}

/// No answer unlinks too: the Rust call is linked through `user`'s glob to
/// `x::Error::new`, then `use std::io::Error;` arrives in `user`. The named
/// row shadows the glob and leads to an external crate, so nothing is found
/// and the edge goes back onto its placeholder, as `link_all` leaves it.
///
/// Control: in `link`, `continue` when `candidates.is_empty()` (before the
/// per-kind loop) - the edge stays on `x::Error::new`.
#[test]
fn gm491_a_late_external_named_use_unlinks_a_rust_glob_answer() {
    let mut user = gm479_user_diff(false);
    user.upsert_nodes.push(gm479_user_glob_of_x());
    let (tests, edge) = gm479_error_caller(gm479_tests(), "user::tests::loads");
    let diffs =
        [gm479_error_diff("src/x.rs", "krate::x"), gm479_error_diff("src/y.rs", "krate::y"), user, tests];
    let named = Diff {
        upsert_nodes: vec![gm479_private(gm479_user(), "Error", "std::io", "Error")],
        ..Default::default()
    };

    let mut conn = setup();
    for diff in &diffs {
        gm491_apply_and_link_diff(&mut conn, diff);
    }
    assert_eq!(edge_target(&conn, &edge), ("Function:src/x.rs:x::Error::new".to_string(), true));

    gm491_apply_and_link_diff(&mut conn, &named);
    let (target, resolved) = edge_target(&conn, &edge);
    assert!(!resolved, "linked {target}");
    assert_eq!(gm491_linked_from(&conn, &edge), None);
    assert_eq!(gm491_edges(&conn), gm491_reference(diffs.iter().chain([&named])));
}

/// An edge the importer re-sends already resolved (a semantic upgrade) is the
/// plugin's answer, not the linker's: its provenance is cleared, and a later
/// tie at the placeholder it was once linked from leaves it alone.
///
/// Control: remove `linkedFrom = NULL` from `apply_diff`'s edge upsert
/// `ON CONFLICT` - the tie moves the semantic edge back onto the placeholder.
#[test]
fn gm491_a_resent_resolved_edge_is_not_reopened() {
    let mut conn = setup();
    let (diff, edge) = gm491_ts_glob_only();
    gm491_apply_and_link_diff(&mut conn, &diff);
    assert_eq!(edge_target(&conn, &edge), ("Function:b.ts:mutate".to_string(), true));
    assert!(gm491_linked_from(&conn, &edge).is_some());

    let upgrade = Diff {
        upsert_edges: vec![EdgeRecord::new(
            edge.clone(),
            "Function:caller.ts:run",
            "Function:b.ts:mutate",
            "CALLS",
            "semantic",
            true,
        )],
        ..Default::default()
    };
    gm491_apply_and_link_diff(&mut conn, &upgrade);
    assert_eq!(gm491_linked_from(&conn, &edge), None);

    // A second `export *` offering `mutate`: two globs at one depth tie.
    let tie = Diff {
        upsert_nodes: vec![reexport_all("index.ts", "c.ts"), symbol("c.ts", "mutate", "Function", true)],
        ..Default::default()
    };
    gm491_apply_and_link_diff(&mut conn, &tie);
    assert_eq!(edge_target(&conn, &edge), ("Function:b.ts:mutate".to_string(), true));
    assert_eq!(edge_source(&conn, &edge), "semantic");
    assert_eq!(gm491_linked_from(&conn, &edge), None);
}

/// A woken placeholder whose answer has not changed writes nothing: `b.ts`
/// is re-sent unchanged, which wakes the linked call's placeholder through
/// the barrel's `export *`, and `link_diff` counts nothing and updates no
/// edge row. (`linking_twice_changes_nothing_the_second_time` is the
/// `link_all` half.)
///
/// Control: drop `AND toId != ?1` from `link`'s repoint - the second pass
/// counts the edge again and rewrites its row.
#[test]
fn gm491_an_unchanged_answer_writes_nothing() {
    let mut conn = setup();
    let (diff, edge) = gm491_ts_glob_only();
    gm491_apply_and_link_diff(&mut conn, &diff);
    assert_eq!(edge_target(&conn, &edge), ("Function:b.ts:mutate".to_string(), true));

    let resent =
        Diff { upsert_nodes: vec![symbol("b.ts", "mutate", "Function", true)], ..Default::default() };
    apply_diff(&mut conn, &resent).unwrap();
    conn.execute_batch(
        "CREATE TEMP TABLE edge_updates (id TEXT);
         CREATE TEMP TRIGGER count_edge_updates AFTER UPDATE ON main.edges
         BEGIN INSERT INTO edge_updates (id) VALUES (NEW.id); END;",
    )
    .unwrap();
    assert_eq!(link_diff(&mut conn, &resent).unwrap(), LinkSummary::default());
    assert_eq!(count(&conn, "edge_updates"), 0);
    assert_eq!(edge_target(&conn, &edge), ("Function:b.ts:mutate".to_string(), true));
}

/// A language swap carries an edge's provenance into live, even when it is
/// the only column that differs, and the carried provenance lets a later
/// tie reopen the edge. Live holds the call already resolved to `b.ts`'s
/// `mutate` with no provenance; staging links the same call itself.
///
/// Control: remove `linkedFrom` from `language_swap::EDGE_COLUMNS` - the plan
/// sees no change, live keeps `linkedFrom` NULL, and the tie leaves the edge
/// on `b.ts`.
#[test]
fn gm491_a_language_swap_keeps_the_provenance() {
    use std::collections::HashSet;

    use crate::storage::connection::open_staging;
    use crate::storage::embed_row::SignatureText;
    use crate::storage::language_swap::{plan, swap, SwapBookkeeping};

    let dir = tempfile::tempdir().unwrap();
    let live_path = dir.path().join("index.db");
    let staging_path = dir.path().join("staging-typescript.db");
    let (diff, edge) = gm491_ts_glob_only();
    let placeholder = diff.upsert_edges[0].to_id.clone();

    let mut live = open_staging(&live_path).unwrap();
    live.execute(
        "INSERT INTO meta (id, schema_version, indexer_version, lastUsed) VALUES (1, 'x', 'x', 'x')",
        [],
    )
    .unwrap();
    apply_diff(&mut live, &diff).unwrap();
    let resolved = Diff {
        upsert_edges: vec![EdgeRecord::new(
            edge.clone(),
            "Function:caller.ts:run",
            "Function:b.ts:mutate",
            "CALLS",
            "tree-sitter",
            true,
        )],
        ..Default::default()
    };
    apply_diff(&mut live, &resolved).unwrap();
    assert_eq!(gm491_linked_from(&live, &edge), None);

    let mut staging = open_staging(&staging_path).unwrap();
    apply_diff(&mut staging, &diff).unwrap();
    link_all(&mut staging).unwrap();
    assert_eq!(gm491_linked_from(&staging, &edge), Some(placeholder.clone()));
    let planned = plan(
        &mut staging,
        live_path.to_str().unwrap(),
        "typescript",
        &SignatureText { version: "model" },
        true,
    )
    .unwrap();
    assert_eq!(planned.counts.upsert_edges, 1, "{:?}", planned.counts);
    drop(staging);
    let capable = HashSet::new();
    let bookkeeping = SwapBookkeeping {
        language: "typescript",
        plugin_fingerprint: "fp",
        semantic_pass_languages: &capable,
        retried: false,
    };
    swap(&mut live, &staging_path, None, &bookkeeping).unwrap();

    assert_eq!(edge_target(&live, &edge), ("Function:b.ts:mutate".to_string(), true));
    assert_eq!(gm491_linked_from(&live, &edge), Some(placeholder.clone()));

    let tie = Diff {
        upsert_nodes: vec![reexport_all("index.ts", "c.ts"), symbol("c.ts", "mutate", "Function", true)],
        ..Default::default()
    };
    gm491_apply_and_link_diff(&mut live, &tie);
    assert_eq!(edge_target(&live, &edge), (placeholder, false));
}

// --- GM-496: in Python the later import binds the name -----------------------
//
// docs/architecture/gm-496-python-later-import-binds.md. Python's manifest
// declares `[plugin.reexports] later_import_binds`: of one module's rows for a
// name, ordered by their statement's start position, the latest named row
// binds it, or the latest `*` row that provides it.

/// Every order of `0..n`.
fn gm496_orders(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new()];
    }
    let mut orders = Vec::new();
    for shorter in gm496_orders(n - 1) {
        for at in 0..=shorter.len() {
            let mut order = shorter.clone();
            order.insert(at, n - 1);
            orders.push(order);
        }
    }
    orders
}

/// `link_all` over `diffs` leaves `edge` on `expected` (`None`: unresolved),
/// and so does `link_diff` after the last file of every arrival order.
fn gm496_assert_every_order_links(diffs: &[Diff], edge: &str, expected: Option<&str>) {
    gm496_assert_links(diffs, edge, expected, &gm496_orders(diffs.len()), false);
}

/// [`gm496_assert_every_order_links`] for `orders` only, and, when
/// `per_step`, `link_diff` agreeing with `link_all` after every step on the
/// way - the costly half (a fresh reference store per step), kept for the
/// fixtures the design note names "every `link_diff` order" for.
fn gm496_assert_links(
    diffs: &[Diff],
    edge: &str,
    expected: Option<&str>,
    orders: &[Vec<usize>],
    per_step: bool,
) {
    let ends_right = |conn: &Connection| match expected {
        Some(target) => edge_target(conn, edge) == (target.to_string(), true),
        None => !edge_target(conn, edge).1,
    };
    let mut all = setup();
    gm490_apply(&mut all, diffs);
    link_all(&mut all).unwrap();
    assert!(ends_right(&all), "link_all left {:?}, expected {expected:?}", edge_target(&all, edge));

    let mut failures = Vec::new();
    for order in orders {
        let mut incremental = setup();
        for step in 0..order.len() {
            gm491_apply_and_link_diff(&mut incremental, &diffs[order[step]]);
            if !per_step {
                continue;
            }
            let reference = gm491_reference(order[..=step].iter().map(|&index| &diffs[index]));
            if gm491_edges(&incremental) != reference {
                failures.push(format!("order {order:?} disagrees with link_all after step {step}"));
            }
        }
        if !ends_right(&incremental) {
            failures.push(format!("order {order:?} ends on {:?}", edge_target(&incremental, edge)));
        }
    }
    assert!(failures.is_empty(), "expected {expected:?}:\n{}", failures.join("\n"));
}

/// The acceptance fixture with its two statements swapped (`from .b import
/// *` on line 0, `from .a import f` on line 1): the later named import binds
/// `f`, so the call links `pkg.a.f` in a whole pass and every arrival order.
///
/// Control: in `Resolver::later_binding`, sort positions ascending (earliest
/// first) - the call links `pkg.b.f`.
#[test]
fn gm496_a_python_explicit_import_after_a_star_import_binds_the_name() {
    let (diffs, edge) =
        gm496_python_diffs(&[PyRow::Star("pkg.b"), PyRow::Named("pkg.a")], &["pkg.a", "pkg.b"]);
    gm496_assert_links(&diffs, &edge, Some(GM490_PY_A), &gm496_orders(diffs.len()), true);
}

/// A later star import whose module does not declare `f` binds nothing, so
/// it does not hide the earlier named import: `pkg.a.f`.
///
/// Control: in `Resolver::later_binding`, let a `*` row win without the
/// `provides` probe - the call is unresolved.
#[test]
fn gm496_a_later_star_import_that_does_not_provide_the_name_hides_nothing() {
    let (diffs, edge) = gm496_python_diffs(&[PyRow::Named("pkg.a"), PyRow::Star("pkg.b")], &["pkg.a"]);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM490_PY_A));
}

/// A later named import binds `f` even when its module is not indexed
/// (`pkg.gone`): the call is unresolved rather than linking the earlier star
/// import's `pkg.b.f` - a missing edge, never a wrong earlier one.
///
/// Control: in `Resolver::later_binding`, make a named row pass the
/// `provides` probe too - the call links `pkg.b.f`.
#[test]
fn gm496_a_later_named_import_that_leads_nowhere_still_binds_the_name() {
    let (diffs, edge) = gm496_python_diffs(&[PyRow::Star("pkg.b"), PyRow::Named("pkg.gone")], &["pkg.b"]);
    gm496_assert_every_order_links(&diffs, &edge, None);
}

/// `from .a import *` then `from .b import *`, both providing `f`: the later
/// one binds it (`pkg.b.f`, the owner's decision); swapped, `pkg.a.f`.
///
/// Control: drop the `later_binding` block in `Resolver::walk_capped` - both
/// orders are unresolved; sort positions ascending in `later_binding` - each
/// order links the other module's `f`.
#[test]
fn gm496_of_two_providing_star_imports_the_later_binds_the_name() {
    let providers = ["pkg.a", "pkg.b"];
    let (diffs, edge) = gm496_python_diffs(&[PyRow::Star("pkg.a"), PyRow::Star("pkg.b")], &providers);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM490_PY_B));

    let (diffs, edge) = gm496_python_diffs(&[PyRow::Star("pkg.b"), PyRow::Star("pkg.a")], &providers);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM490_PY_A));
}

/// A later star import that provides `f` only through a second star import
/// (`pkg/c.py` does `from .b import *`) still binds it: the probe follows
/// the hops left, so the call links `pkg.b.f` rather than the earlier named
/// import's `pkg.a.f`.
///
/// Control: call `provides` with a cap of 0 (declarations only) in
/// `walk_capped` - the call links `pkg.a.f`.
#[test]
fn gm496_a_star_import_providing_through_another_star_import_binds_the_name() {
    let (mut diffs, edge) =
        gm496_python_diffs(&[PyRow::Named("pkg.a"), PyRow::Star("pkg.c")], &["pkg.a", "pkg.b"]);
    let c = At { file: "pkg/c.py", language: "python", container: "pkg.c", parent: Some("pkg") };
    diffs.push(Diff {
        upsert_nodes: vec![container_reexport(c, REEXPORT_ALL_NAME, "pkg.b", REEXPORT_ALL_NAME)],
        ..Default::default()
    });
    // `[a, b, __init__, user, c]`: `c` (the second hop) last, `b` (the only
    // `f` the probe reaches) last, and the reverse. All 120 orders add no
    // case the four-file tests lack.
    let orders = [vec![0, 1, 2, 3, 4], vec![4, 0, 2, 3, 1], vec![4, 3, 2, 1, 0]];
    gm496_assert_links(&diffs, &edge, Some(GM490_PY_B), &orders, false);
}

/// Two rows at one position have no statement order between them, so both
/// are kept, as with no rule: the call is unresolved.
///
/// Control: drop the same-position check from `Resolver::later_binding`'s
/// `ordered` guard - the call links one of the two.
#[test]
fn gm496_rows_at_one_position_keep_no_winner() {
    let (mut diffs, edge) = gm490_python_diffs(true);
    for node in &mut diffs[2].upsert_nodes {
        node.start_line = 0;
    }
    gm496_assert_every_order_links(&diffs, &edge, None);
}

/// An edit that only swaps `__init__`'s two import statements changes no
/// name, only the rows' ranges; the SDK sends each such node as a delete
/// plus an upsert of the same id (`plugins/sdk/src/diff.rs`). `link_diff`
/// moves the call from `pkg.b.f` to `pkg.a.f`, and back on the reverse edit,
/// matching `link_all` each time.
///
/// Control: drop the `later_binding` block in `Resolver::walk_capped` - the
/// call is left unresolved. (The re-sent `f` row wakes the placeholder by
/// itself, so this edit does not pin `waiting_placeholders`' whole-scope
/// branch; `gm496_an_edit_that_only_moves_the_star_import_moves_the_link`
/// does.)
#[test]
fn gm496_an_edit_that_only_swaps_the_imports_moves_the_link() {
    let (diffs, edge) = gm490_python_diffs(true);
    let [a, b, init, user] = [&diffs[0], &diffs[1], &diffs[2], &diffs[3]];
    // `NodeRecord` is not `Clone`: each edit builds the rows afresh.
    let reexports = |lines: [i64; 2]| -> Vec<NodeRecord> {
        let mut rows = gm490_python_diffs(true).0.swap_remove(2).upsert_nodes;
        for (row, line) in rows.iter_mut().zip(lines) {
            row.start_line = line;
        }
        rows
    };
    let range_only_edit = |rows: Vec<NodeRecord>| Diff {
        delete_node_ids: rows.iter().map(|row| row.id.clone()).collect(),
        upsert_nodes: rows,
        ..Default::default()
    };

    let mut conn = setup();
    gm490_apply(&mut conn, &diffs);
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_B.to_string(), true));

    gm491_apply_and_link_diff(&mut conn, &range_only_edit(reexports([1, 0])));
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_A.to_string(), true));
    let swapped_init = Diff { upsert_nodes: reexports([1, 0]), ..Default::default() };
    assert_eq!(gm491_edges(&conn), gm491_reference([a, b, &swapped_init, user]));

    gm491_apply_and_link_diff(&mut conn, &range_only_edit(reexports([0, 1])));
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_B.to_string(), true));
    assert_eq!(gm491_edges(&conn), gm491_reference([a, b, init, user]));
}

/// An edit that moves only the star import, leaving the explicit import's row
/// untouched: `pkg/__init__.py` holds `from .a import f` on line 1 and
/// `from .b import *` on line 0, so the call links `pkg.a.f`; the edit
/// re-sends just the `*` row (delete plus upsert of the same id) on line 2,
/// and `link_diff` moves the call to `pkg.b.f`, then back on the reverse
/// edit, matching `link_all` each time. No row named `f` is in either diff,
/// so only the `*` address's whole-scope wake can reach the waiting
/// placeholder.
///
/// Control: remove the `REEXPORT_ALL_NAME` whole-scope branch from
/// `waiting_placeholders` (query `exact` for every key) - the call stays on
/// `pkg.a.f` after the first edit.
#[test]
fn gm496_an_edit_that_only_moves_the_star_import_moves_the_link() {
    let lines = |named: i64, star: i64| -> Vec<NodeRecord> {
        let mut rows = gm490_python_diffs(true).0.swap_remove(2).upsert_nodes;
        rows[0].start_line = named;
        rows[1].start_line = star;
        rows
    };
    let star_only_edit = |star: i64| {
        let row = lines(1, star).swap_remove(1);
        assert_eq!(row.name, REEXPORT_ALL_NAME);
        Diff { delete_node_ids: vec![row.id.clone()], upsert_nodes: vec![row], ..Default::default() }
    };
    let (mut diffs, edge) = gm490_python_diffs(true);
    diffs[2].upsert_nodes = lines(1, 0);
    let [a, b, user] = [&diffs[0], &diffs[1], &diffs[3]];

    let mut conn = setup();
    gm490_apply(&mut conn, &diffs);
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_A.to_string(), true));

    gm491_apply_and_link_diff(&mut conn, &star_only_edit(2));
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_B.to_string(), true));
    let moved = Diff { upsert_nodes: lines(1, 2), ..Default::default() };
    assert_eq!(gm491_edges(&conn), gm491_reference([a, b, &moved, user]));

    gm491_apply_and_link_diff(&mut conn, &star_only_edit(0));
    assert_eq!(edge_target(&conn, &edge), (GM490_PY_A.to_string(), true));
    assert_eq!(gm491_edges(&conn), gm491_reference([a, b, &diffs[2], user]));
}

/// The GM-490 Rust fixture with `user`'s named `use` and glob placed on
/// `named_line` and `glob_line`. Unlinked; returns the store and the call's
/// edge id.
fn gm496_positioned_rust(named_line: i64, glob_line: i64) -> (Connection, String) {
    let (mut diffs, edge) = gm490_rust_diffs();
    let mut placed = 0;
    for node in &mut diffs[2].upsert_nodes {
        if node.native_kind.as_deref() == Some(REEXPORT_NATIVE_KIND) {
            node.start_line = if node.name == REEXPORT_ALL_NAME { glob_line } else { named_line };
            placed += 1;
        }
    }
    assert_eq!(placed, 2, "user holds one named row and one glob");
    let mut conn = setup();
    gm490_apply(&mut conn, &diffs);
    (conn, edge)
}

/// `export { mutate } from "./a"` on `named_line` and `export * from "./b"`
/// on `star_line` in `index.ts`, both modules declaring `mutate`. Unlinked;
/// returns the store and the call's edge id.
fn gm496_positioned_ts(named_line: i64, star_line: i64) -> (Connection, String) {
    let mut named = reexport_node("index.ts", "mutate", "a.ts", "mutate");
    named.start_line = named_line;
    let mut star = reexport_all("index.ts", "b.ts");
    star.start_line = star_line;
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            symbol("caller.ts", "run", "Function", true),
            named,
            star,
            symbol("a.ts", "mutate", "Function", true),
            symbol("b.ts", "mutate", "Function", true),
        ],
    );
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");
    (conn, edge)
}

/// Rust and TypeScript keep glob shadowing whichever statement comes first:
/// under the bundled rules the named row wins in both orders. Under rules
/// where only Python binds by the later import, their rows get no later-wins
/// either: both orders stay unresolved, as with no rule at all.
///
/// Controls: in `Resolver::hops`, set `later_import_binds` to `true` for
/// every row - under the Python-only rules the order with the glob/star
/// last links `x::Error::new` / `b.ts`'s `mutate`, and the other links the
/// named row's item.
#[test]
fn gm496_rust_and_typescript_ignore_statement_order() {
    let python_only = LinkRules::default().with_later_import_binds(["python"]);
    for (named_line, glob_line) in [(0, 1), (1, 0)] {
        let (mut conn, edge) = gm496_positioned_rust(named_line, glob_line);
        link_all(&mut conn).unwrap();
        assert_eq!(
            edge_target(&conn, &edge),
            (GM490_Y_NEW.to_string(), true),
            "rust {named_line}/{glob_line}"
        );

        let (mut conn, edge) = gm496_positioned_rust(named_line, glob_line);
        super::link_all(&mut conn, &python_only).unwrap();
        assert!(
            !edge_target(&conn, &edge).1,
            "rust {named_line}/{glob_line}: {:?}",
            edge_target(&conn, &edge)
        );

        let (mut conn, edge) = gm496_positioned_ts(named_line, glob_line);
        link_all(&mut conn).unwrap();
        assert_eq!(edge_target(&conn, &edge), ("Function:a.ts:mutate".to_string(), true), "ts {named_line}");

        let (mut conn, edge) = gm496_positioned_ts(named_line, glob_line);
        super::link_all(&mut conn, &python_only).unwrap();
        assert!(!edge_target(&conn, &edge).1, "ts {named_line}/{glob_line}: {:?}", edge_target(&conn, &edge));
    }
}

/// A row the requester may not follow neither binds nor hides: the later
/// `from .b import *` is visible only inside `pkg.inner`. `user.py` cannot
/// follow it, so the earlier named import binds `f` for it (`pkg.a.f`);
/// `pkg/inner.py` can, and the later star import binds it there (`pkg.b.f`).
///
/// Control: in `Resolver::walk_capped`, run `later_binding` over all of the
/// scope's hops before the `restricted_to` filter - the star row wins and is
/// then dropped for `user.py`, whose call is left unresolved.
#[test]
fn gm496_a_row_the_requester_cannot_follow_neither_binds_nor_hides() {
    let (mut diffs, user_edge) = gm490_python_diffs(true);
    let star = diffs[2]
        .upsert_nodes
        .iter_mut()
        .find(|node| node.name == REEXPORT_ALL_NAME)
        .expect("the fixture has a star row");
    star.visibility = VISIBILITY_CONTAINER.to_string();
    star.visibility_container = Some("pkg.inner".to_string());

    let inner = At { file: "pkg/inner.py", language: "python", container: "pkg.inner", parent: Some("pkg") };
    let caller = member(inner, "Function", "pkg.inner.run", Vis::Public);
    let placeholder = container_placeholder(inner, "pkg", KEY_NAME, "f");
    let edge = usage_edge(&caller.id, "CALLS", &placeholder);
    let inner_edge = edge.id.clone();
    diffs.push(Diff {
        upsert_nodes: vec![caller, placeholder],
        upsert_edges: vec![edge],
        ..Default::default()
    });

    let mut conn = setup();
    gm490_apply(&mut conn, &diffs);
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &user_edge), (GM490_PY_A.to_string(), true));
    assert_eq!(edge_target(&conn, &inner_edge), (GM490_PY_B.to_string(), true));
}

/// Rows of one scope written in different files have no statement order
/// between them: `pkg/__init__.py`'s `from .a import f` on line 5 and
/// `pkg/other.py`'s `from .b import *` on line 0, both in the container
/// `pkg`, are kept side by side and the call is unresolved, as with no rule.
///
/// Control: drop the same-file check from `Resolver::later_binding`'s
/// `ordered` guard - the named row (line 5) wins and the call links
/// `pkg.a.f`.
#[test]
fn gm496_rows_from_different_files_keep_no_winner() {
    let (mut diffs, edge) = gm490_python_diffs(true);
    let init = &mut diffs[2].upsert_nodes;
    let star_at = init.iter().position(|node| node.name == REEXPORT_ALL_NAME).unwrap();
    init.remove(star_at);
    init[0].start_line = 5;
    let other = At { file: "pkg/other.py", language: "python", container: "pkg", parent: None };
    diffs.push(Diff {
        upsert_nodes: vec![container_reexport(other, REEXPORT_ALL_NAME, "pkg.b", REEXPORT_ALL_NAME)],
        ..Default::default()
    });

    let mut conn = setup();
    gm490_apply(&mut conn, &diffs);
    link_all(&mut conn).unwrap();
    let (target, resolved) = edge_target(&conn, &edge);
    assert!(!resolved, "linked {target}");
}

// --- GM-533: in Python a later binding hop rebinds an earlier declaration ---
//
// docs/architecture/gm-533-python-later-binding.md, R1: where the
// declaration's language binds a name by the later statement, a re-export
// row written after the declaration in the same file, and providing the
// name, binds it instead.

const GM533_PY_DEF: &str = "Function:pkg/__init__.py:pkg.f";

/// `pkg/__init__.py` declaring `f` on `def_line` and holding `from .b import
/// *` on `star_line` - in `pkg/other.py` (also of the container `pkg`)
/// instead when `star_elsewhere` - every module in `providers` declaring `f`,
/// and `user.py` calling `pkg`'s `f` ([`gm496_python_diffs`]). Returns the
/// diffs and the call's edge id.
fn gm533_python_diffs(
    def_line: i64,
    star_line: i64,
    star_elsewhere: bool,
    providers: &[&str],
) -> (Vec<Diff>, String) {
    let (mut diffs, edge) = gm496_python_diffs(&[PyRow::Star("pkg.b")], providers);
    let init = gm490_py_at("pkg/__init__.py", "pkg", None);
    let rows = &mut diffs[providers.len()].upsert_nodes;
    let mut star = rows.pop().expect("the fixture's one star row");
    if star_elsewhere {
        let other = At { file: "pkg/other.py", language: "python", container: "pkg", parent: None };
        star = container_reexport(other, REEXPORT_ALL_NAME, "pkg.b", REEXPORT_ALL_NAME);
    }
    star.start_line = star_line;
    let mut def = member(init, "Function", "pkg.f", Vis::Public);
    def.start_line = def_line;
    rows.push(def);
    if star_elsewhere {
        diffs.push(Diff { upsert_nodes: vec![star], ..Default::default() });
    } else {
        rows.push(star);
    }
    (diffs, edge)
}

/// T1: `def f` on line 0, then `from .b import *` on line 1 with `pkg.b`
/// declaring `f`: the star rebinds `f`, so `from pkg import f` links
/// `pkg.b.f`, in a whole pass and in every arrival order.
///
/// Control C1: drop the R1 rebinding check in `Resolver::walk_capped` (never
/// `continue` past the candidates) - the call links the def.
#[test]
fn gm533_a_later_providing_star_import_rebinds_an_earlier_def() {
    let (diffs, edge) = gm533_python_diffs(0, 1, false, &["pkg.a", "pkg.b"]);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM490_PY_B));
}

/// T2: the star on line 0, then `def f` on line 1: the def is the later
/// binding and wins.
///
/// Control C2: in `Resolver::rebinds`, rebind without the position
/// comparison - the call links `pkg.b.f`.
#[test]
fn gm533_a_def_after_a_star_import_wins_again() {
    let (diffs, edge) = gm533_python_diffs(1, 0, false, &["pkg.a", "pkg.b"]);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM533_PY_DEF));
}

/// T3: `def f`, then a star import whose module does not declare `f`: the
/// star binds nothing, and the def stays.
///
/// Control C4: rebind on any later `*` row, skipping `provides` (pass the
/// step's hops to `Resolver::rebinds` before `later_binding`) - the call is
/// left unresolved.
#[test]
fn gm533_a_later_star_import_that_does_not_provide_the_name_keeps_the_def() {
    let (diffs, edge) = gm533_python_diffs(0, 1, false, &["pkg.a"]);
    gm496_assert_every_order_links(&diffs, &edge, Some(GM533_PY_DEF));
}

/// A star row of the same container written in another file has no
/// statement order with the def: the def wins, though the row's line is
/// later.
///
/// Control: in `Resolver::rebinds`, drop the same-file filter on the
/// candidates - the call links `pkg.b.f`.
#[test]
fn gm533_a_star_import_of_another_file_keeps_the_def() {
    let (diffs, edge) = gm533_python_diffs(0, 5, true, &["pkg.a", "pkg.b"]);
    let mut conn = setup();
    gm490_apply(&mut conn, &diffs);
    link_all(&mut conn).unwrap();
    assert_eq!(edge_target(&conn, &edge), (GM533_PY_DEF.to_string(), true));
}

/// `src/m.rs` (`mod m`) declaring `f` on line 0 (unless `!declared`) and
/// holding `pub use crate::n::*;` on line 1, `n` declaring `f`, and `user`
/// calling `m`'s `f`. Linked under the bundled rules; returns the call's
/// target.
fn gm533_rust_call(declared: bool) -> (String, bool) {
    let m = At { file: "src/m.rs", language: "rust", container: "krate::m", parent: Some("krate") };
    let n = At { file: "src/n.rs", language: "rust", container: "krate::n", parent: Some("krate") };
    let user = At { file: "src/user.rs", language: "rust", container: "krate::user", parent: Some("krate") };
    let mut glob = container_reexport(m, REEXPORT_ALL_NAME, "krate::n", REEXPORT_ALL_NAME);
    glob.start_line = 1;
    let mut nodes = vec![glob, member(n, "Function", "krate::n::f", Vis::Public)];
    if declared {
        let mut def = member(m, "Function", "krate::m::f", Vis::Public);
        def.start_line = 0;
        nodes.push(def);
    }
    let mut conn = setup();
    upsert(&mut conn, nodes);
    let caller = member(user, "Function", "krate::user::run", Vis::Public);
    let caller_id = caller.id.clone();
    let edge = use_through(
        &mut conn,
        vec![caller],
        &caller_id,
        "CALLS",
        container_placeholder(user, "krate::m", KEY_NAME, "f"),
    );
    link_all(&mut conn).unwrap();
    edge_target(&conn, &edge)
}

/// `index.ts` declaring `mutate` on line 0 (unless `!declared`) and holding
/// `export * from "./b"` on line 1, `b.ts` declaring `mutate`, and a call of
/// `index.ts`'s `mutate`. Linked under the bundled rules; returns the call's
/// target.
fn gm533_ts_call(declared: bool) -> (String, bool) {
    let mut star = reexport_all("index.ts", "b.ts");
    star.start_line = 1;
    let mut nodes =
        vec![symbol("caller.ts", "run", "Function", true), star, symbol("b.ts", "mutate", "Function", true)];
    if declared {
        let mut def = symbol("index.ts", "mutate", "Function", true);
        def.start_line = 0;
        nodes.push(def);
    }
    let mut conn = setup();
    upsert(&mut conn, nodes);
    let edge = seed_usage(&mut conn, "Function:caller.ts:run", "CALLS", "index.ts", "mutate");
    link_all(&mut conn).unwrap();
    edge_target(&conn, &edge)
}

/// T4: Rust and TypeScript keep the declaration over a later glob / `export
/// *` providing the name - only a `later_import_binds` language rebinds.
/// Without the declaration the same glob does link the provider, so the
/// row is one the walk follows.
///
/// Control C3: in `Resolver::walk_capped`, rebind without the language gate
/// (drop the `later_import_binds(&c.language)` check) - both calls link the
/// glob's provider.
#[test]
fn gm533_rust_and_typescript_keep_a_declaration_over_a_later_glob() {
    assert_eq!(gm533_rust_call(true), ("Function:src/m.rs:krate::m::f".to_string(), true));
    assert_eq!(gm533_rust_call(false), ("Function:src/n.rs:krate::n::f".to_string(), true));
    assert_eq!(gm533_ts_call(true), ("Function:index.ts:mutate".to_string(), true));
    assert_eq!(gm533_ts_call(false), ("Function:b.ts:mutate".to_string(), true));
}

// --- An engine's exact answer skips the visibility check -----------------
//
// A `semantic` `CALLS`/`REFERENCES` edge on a placeholder with a
// `qualifiedName` key is admitted whatever the target's visibility; every
// other edge (structural, `name`-keyed, `SUPERTYPE_OF`) stays checked. See
// docs/adr/0034-semantic-answers-bypass-visibility.md.

/// The legacy label `apply_diff` maps to `semantic` (and engine
/// `ts-compiler`); every semantic edge below is sent with it.
const SEMANTIC_SOURCE: &str = "ts-compiler";
/// The structural label, mapped to `syntactic`.
const STRUCTURAL_SOURCE: &str = "tree-sitter";

/// A non-exported TS method `qualified_name` (`ServiceImpl.start`) in
/// `file`: `file`-visible and containerless, as the TS plugin sends a member
/// of a non-exported class. Named by its last segment.
fn ts_private_member(file: &str, qualified_name: &str) -> NodeRecord {
    let mut node = symbol(file, qualified_name, "Function", false);
    node.name = last_segment(qualified_name).to_string();
    node
}

/// The semantic pass's placeholder for an answer it found: in `importer`,
/// addressed by exact `qualified_name` at the declaring `target_file`.
fn exact_placeholder(importer: &str, target_file: &str, qualified_name: &str) -> NodeRecord {
    let mut node = placeholder_node(importer, target_file, qualified_name);
    node.target = Some(target(SCOPE_FILE, target_file, KEY_QUALIFIED_NAME, qualified_name, None));
    node
}

/// `caller` (already in the index) uses `placeholder` through a `kind` edge
/// sent with `source`, both in one diff - as each tier sends its own copy of
/// a placeholder they share. Returns the edge id.
fn use_from_source(
    conn: &mut Connection,
    caller: &str,
    kind: &str,
    placeholder: NodeRecord,
    source: &str,
) -> String {
    let edge = usage_edge_from(caller, kind, &placeholder, source);
    let edge_id = edge.id.clone();
    apply_diff(
        conn,
        &Diff { upsert_nodes: vec![placeholder], upsert_edges: vec![edge], ..Default::default() },
    )
    .unwrap();
    edge_id
}

const TS_SERVICE_START: &str = "Function:src/svc.ts:ServiceImpl.start";
const TS_COUNTER_BUMP: &str = "Function:src/counter.ts:Counter.bump";
const RUST_PRIVATE_HELPER: &str = "Function:src/util.rs:mycrate::util::private_helper";

/// Three exact answers onto members the requester cannot see, every edge
/// sent with `source`, linked by `link_all`. Returns the edges of: a TS
/// method of a non-exported class in another file (fixture t03), one in the
/// caller's own file (t04, a `REFERENCES`), and a Rust fn private to
/// `mycrate::util` called from the sibling `mycrate::prelude` (r01).
fn hidden_members(source: &str) -> (Connection, [String; 3], LinkSummary) {
    let mut conn = setup();
    let mut nodes = vec![
        ts_private_member("src/svc.ts", "ServiceImpl.start"),
        ts_private_member("src/counter.ts", "Counter.bump"),
        symbol("src/counter.ts", "tally", "Function", true),
        symbol("src/main.ts", "boot", "Function", true),
        member(rust_prelude(), "Function", "mycrate::prelude::marker", Vis::Public),
    ];
    nodes.extend(rust_lib_nodes());
    nodes.extend(rust_util_nodes());
    upsert(&mut conn, nodes);

    let other_file = use_from_source(
        &mut conn,
        "Function:src/main.ts:boot",
        "CALLS",
        exact_placeholder("src/main.ts", "src/svc.ts", "ServiceImpl.start"),
        source,
    );
    let same_file = use_from_source(
        &mut conn,
        "Function:src/counter.ts:tally",
        "REFERENCES",
        exact_placeholder("src/counter.ts", "src/counter.ts", "Counter.bump"),
        source,
    );
    let sibling_module = use_from_source(
        &mut conn,
        "Function:src/prelude.rs:mycrate::prelude::marker",
        "CALLS",
        container_placeholder(
            rust_prelude(),
            "mycrate::util",
            KEY_QUALIFIED_NAME,
            "mycrate::util::private_helper",
        ),
        source,
    );
    let summary = link_all(&mut conn).unwrap();
    (conn, [other_file, same_file, sibling_module], summary)
}

/// B1: an engine's exact `CALLS`/`REFERENCES` answer links onto a member the
/// requester cannot see - in another file, in its own file under a file
/// scope, and in a sibling Rust module.
///
/// Control: `Resolver::admits` returns `self.visible(..)` only - nothing links.
#[test]
fn an_engine_answer_links_a_member_the_requester_cannot_see() {
    let (conn, [other_file, same_file, sibling_module], summary) = hidden_members(SEMANTIC_SOURCE);
    assert_eq!(summary, LinkSummary { linked_edges: 3 });
    assert_eq!(edge_target(&conn, &other_file), (TS_SERVICE_START.to_string(), true), "t03: another file");
    assert_eq!(edge_target(&conn, &same_file), (TS_COUNTER_BUMP.to_string(), true), "t04: its own file");
    assert_eq!(
        edge_target(&conn, &sibling_module),
        (RUST_PRIVATE_HELPER.to_string(), true),
        "r01: a sibling module"
    );
    assert_eq!(edge_source(&conn, &other_file), "semantic");
}

/// B2: the same addresses under structural edges stay checked: a structural
/// `qualifiedName` key is not an engine's answer.
///
/// Control: `is_engine_answer` without its `source` condition - all three link.
#[test]
fn a_structural_exact_key_onto_a_hidden_member_stays_unlinked() {
    let (conn, edges, summary) = hidden_members(STRUCTURAL_SOURCE);
    assert_eq!(summary, LinkSummary { linked_edges: 0 });
    for edge in &edges {
        let (to, resolved) = edge_target(&conn, edge);
        assert!(!resolved && to.starts_with("pending:"), "{edge} must stay on its placeholder, is on {to}");
    }
}

/// B3: one placeholder carrying a structural and a semantic `CALLS` (the
/// tiers derive the placeholder id from the address, so they share it): the
/// semantic edge links, the structural one stays on the placeholder - and a
/// second pass leaves both where they are.
///
/// Control: drop `AND source = ?` from `repoint` and `unlink` - the groups
/// move each other's edges and the semantic one ends unlinked.
#[test]
fn a_structural_and_a_semantic_call_on_one_placeholder_are_decided_apart() {
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            ts_private_member("src/svc.ts", "ServiceImpl.start"),
            symbol("src/main.ts", "boot", "Function", true),
            symbol("src/main.ts", "init", "Function", true),
        ],
    );
    let placeholder = || exact_placeholder("src/main.ts", "src/svc.ts", "ServiceImpl.start");
    let structural =
        use_from_source(&mut conn, "Function:src/main.ts:init", "CALLS", placeholder(), STRUCTURAL_SOURCE);
    let semantic =
        use_from_source(&mut conn, "Function:src/main.ts:boot", "CALLS", placeholder(), SEMANTIC_SOURCE);
    let placeholder_id = placeholder().id;

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    for pass in ["first", "second"] {
        assert_eq!(
            edge_target(&conn, &semantic),
            (TS_SERVICE_START.to_string(), true),
            "{pass} pass: semantic"
        );
        assert_eq!(
            edge_target(&conn, &structural),
            (placeholder_id.clone(), false),
            "{pass} pass: structural"
        );
        link_all(&mut conn).unwrap();
    }
}

/// B4: a semantic `SUPERTYPE_OF` stays checked. The gin shape: Go's
/// `answerImplements` relates `gin.errorMsgs` to the unexported
/// `binding.testInterface`, which no code in `gin` can name. A semantic
/// `REFERENCES` on the same placeholder links, so visibility is the only
/// thing refusing the supertype edge.
///
/// Control: add `SUPERTYPE_OF` to `ENGINE_ANSWER_EDGE_KINDS` - it links.
#[test]
fn a_semantic_supertype_onto_an_unexported_interface_of_another_package_stays_unlinked() {
    const BINDING: &str = "example.com/gin/binding";
    let binding = At { file: "binding/binding_test.go", language: "go", container: BINDING, parent: None };
    let gin = At { file: "errors.go", language: "go", container: "example.com/gin", parent: None };
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            member(binding, "Type", "testInterface", Vis::Container(BINDING)),
            member(gin, "Type", "errorMsgs", Vis::Public),
        ],
    );
    let placeholder = || container_placeholder(gin, BINDING, KEY_QUALIFIED_NAME, "testInterface");
    let from = "Type:errors.go:errorMsgs";
    let supertype = use_from_source(&mut conn, from, "SUPERTYPE_OF", placeholder(), SEMANTIC_SOURCE);
    let reference = use_from_source(&mut conn, from, "REFERENCES", placeholder(), SEMANTIC_SOURCE);

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(
        edge_target(&conn, &reference),
        ("Type:binding/binding_test.go:testInterface".to_string(), true)
    );
    assert_eq!(edge_target(&conn, &supertype), (placeholder().id, false));
}

/// B5: a semantic edge under a `name` key keeps the self-import guard of
/// [`a_self_addressed_placeholder_sees_only_what_its_file_exports`]: only an
/// exact key is an engine's answer.
///
/// Control: drop the `Key::QualifiedName` condition from both
/// `is_engine_answer` and `Resolver::admits` (either alone still guards) -
/// `paint` links.
#[test]
fn a_semantic_name_key_still_sees_only_what_its_file_exports() {
    let mut conn = setup();
    let mut method = symbol("view.ts", "View.render", "Function", false);
    method.name = "render".to_string();
    upsert(
        &mut conn,
        vec![
            symbol("view.ts", "run", "Function", true),
            symbol("view.ts", "render", "Function", true),
            method,
            symbol("view.ts", "paint", "Function", false),
        ],
    );
    let run = "Function:view.ts:run";
    let exported = use_from_source(
        &mut conn,
        run,
        "CALLS",
        placeholder_node("view.ts", "view.ts", "render"),
        SEMANTIC_SOURCE,
    );
    let private = use_from_source(
        &mut conn,
        run,
        "CALLS",
        placeholder_node("view.ts", "view.ts", "paint"),
        SEMANTIC_SOURCE,
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &exported).0, "Function:view.ts:render", "the export, not an ambiguity");
    assert!(!edge_target(&conn, &private).1, "a name key never finds a non-exported symbol of a file scope");
}

/// `node` visible in the Rust module `module` only.
fn private_to(mut node: NodeRecord, module: &str) -> NodeRecord {
    node.visibility = VISIBILITY_CONTAINER.to_string();
    node.visibility_container = Some(module.to_string());
    node.exported = false;
    node
}

/// The re-exported-member rows with the head `a::T` and its members `T.f`/`T::m` made
/// private to `krate::a` as asked, `T` re-exported by `krate::named`, and
/// one user per `(file, module, source)` addressing both members through
/// `krate::named` with their `keyPath`. Linked by `link_all`; returns each
/// user's `(field edge, method edge)`.
fn members_through_head(
    private_head: bool,
    private_members: bool,
    users: &[(&'static str, &'static str, &str)],
) -> (Connection, Vec<(String, String)>) {
    let hide = |node: NodeRecord, private: bool| if private { private_to(node, "krate::a") } else { node };
    let mut conn = setup();
    let mut nodes = vec![
        hide(gm472_type(), private_head),
        hide(gm472_field(), private_members),
        hide(gm472_method(), private_members),
    ];
    nodes.extend(gm472_named());
    upsert(&mut conn, nodes);
    let mut edges = Vec::new();
    for (file, user, source) in users {
        let nodes = gm472_user(file, user, "krate::named", "T", true);
        let field = usage_edge_from(&nodes[0].id, "REFERENCES", &nodes[1], source);
        let method = usage_edge_from(&nodes[0].id, "CALLS", &nodes[2], source);
        edges.push((field.id.clone(), method.id.clone()));
        apply_diff(
            &mut conn,
            &Diff { upsert_nodes: nodes, upsert_edges: vec![field, method], ..Default::default() },
        )
        .unwrap();
    }
    link_all(&mut conn).unwrap();
    (conn, edges)
}

/// B6, member half: through a re-exported (visible) head, an engine's exact
/// answer reaches members private to the head's module; the same addresses
/// sent structurally stay checked.
///
/// Control: `through_head`'s member loop calls `visible` instead of
/// `admits` - the semantic edges stay unresolved.
#[test]
fn an_engine_answer_reaches_a_private_member_through_a_reexported_head() {
    let (conn, edges) = members_through_head(
        false,
        true,
        &[
            ("src/user_semantic.rs", "krate::user_semantic", SEMANTIC_SOURCE),
            ("src/user_structural.rs", "krate::user_structural", STRUCTURAL_SOURCE),
        ],
    );
    gm472_assert_linked(&conn, &edges[0]);
    gm472_assert_unresolved(&conn, &edges[1]);
}

/// B6, head half: the head is walked by name and stays checked, so a private
/// head is not followed even for an engine's exact answer of a public member.
///
/// Control (combined - the head walk is keyed by name, so a trusted head
/// requester alone is still refused by `admits`' key condition, and that
/// condition alone never sees a trusted head requester): `through_head`
/// walks the head under `requester` itself *and* `admits` drops its
/// `Key::QualifiedName` condition - both members link.
#[test]
fn a_private_head_is_not_followed_even_for_an_engine_answer() {
    let (conn, edges) = members_through_head(
        true,
        false,
        &[("src/user_semantic.rs", "krate::user_semantic", SEMANTIC_SOURCE)],
    );
    gm472_assert_unresolved(&conn, &edges[0]);
}

/// B7: `link_diff` wakes an engine's exact answer when the `file`-visible
/// declaration it names arrives after it - the exact seed at the
/// declaration's own file, its only one (a TS non-exported member has no
/// container). Also a case of [`link_all_and_link_diff_agree_on_the_same_end_state`].
///
/// Control: remove the `file`-visible exact seed from `seeds` - 0 linked.
#[test]
fn a_file_visible_declaration_arriving_late_wakes_an_engine_answer() {
    let mut conn = setup();
    let placeholder = exact_placeholder("src/main.ts", "src/svc.ts", "ServiceImpl.start");
    let edge = usage_edge_from("Function:src/main.ts:boot", "CALLS", &placeholder, SEMANTIC_SOURCE);
    let edge_id = edge.id.clone();
    let caller = Diff {
        upsert_nodes: vec![symbol("src/main.ts", "boot", "Function", true), placeholder],
        upsert_edges: vec![edge],
        ..Default::default()
    };
    apply_diff(&mut conn, &caller).unwrap();
    assert_eq!(link_diff(&mut conn, &caller).unwrap(), LinkSummary { linked_edges: 0 });

    let declaration = Diff {
        upsert_nodes: vec![ts_private_member("src/svc.ts", "ServiceImpl.start")],
        ..Default::default()
    };
    apply_diff(&mut conn, &declaration).unwrap();
    assert_eq!(link_diff(&mut conn, &declaration).unwrap(), LinkSummary { linked_edges: 1 });
    assert_eq!(edge_target(&conn, &edge_id), (TS_SERVICE_START.to_string(), true));
}

// --- An engine's exact call answer may land on a Variable or a Type ------
//
// A semantic tier resolves a call to whatever it calls: a function bound to
// a `const`, or a tuple struct called as its constructor. Its exact `CALLS`
// answer accepts `Function`, then `Variable`, then `Type`; every other
// `CALLS` still lands only on a `Function`. See
// docs/adr/0035-engine-calls-answers-kind-rule.md.

const TS_CONST_HANDLER: &str = "Variable:src/x.ts:handler";
const RUST_TUPLE_STRUCT: &str = "Type:src/util.rs:mycrate::util::Pair";

/// The barrel shape of a TS `export const handler = make()` beside a class
/// method of the same name (`Router.handler`), and a Rust tuple struct
/// `mycrate::util::Pair` called as `Pair(1)` from the sibling module
/// `mycrate::prelude`. Both calls are sent as exact answers with `source`
/// and linked by `link_all`. Returns `(const call, constructor call)`.
fn calls_onto_non_functions(source: &str) -> (Connection, [String; 2], LinkSummary) {
    let mut conn = setup();
    let mut method = symbol("src/x.ts", "Router.handler", "Function", false);
    method.name = "handler".to_string();
    let mut nodes = vec![
        symbol("src/main.ts", "run", "Function", true),
        symbol("src/x.ts", "handler", "Variable", true),
        symbol("src/x.ts", "Router", "Type", true),
        method,
        member(rust_prelude(), "Function", "mycrate::prelude::marker", Vis::Public),
        member(rust_util(), "Type", "mycrate::util::Pair", Vis::Public),
    ];
    nodes.extend(rust_lib_nodes());
    upsert(&mut conn, nodes);

    let const_call = use_from_source(
        &mut conn,
        "Function:src/main.ts:run",
        "CALLS",
        exact_placeholder("src/main.ts", "src/x.ts", "handler"),
        source,
    );
    let constructor_call = use_from_source(
        &mut conn,
        "Function:src/prelude.rs:mycrate::prelude::marker",
        "CALLS",
        container_placeholder(rust_prelude(), "mycrate::util", KEY_QUALIFIED_NAME, "mycrate::util::Pair"),
        source,
    );
    let summary = link_all(&mut conn).unwrap();
    (conn, [const_call, constructor_call], summary)
}

/// An engine's exact call answer onto a function bound to a `const` links
/// to that `Variable`, not to the same-named class method.
///
/// Control: `required_target_kind` ignores `engine_answer` - it stays on its
/// placeholder.
#[test]
fn an_engine_call_answer_links_a_const_bound_function() {
    let (conn, [const_call, _], _) = calls_onto_non_functions(SEMANTIC_SOURCE);
    assert_eq!(edge_target(&conn, &const_call), (TS_CONST_HANDLER.to_string(), true));
    assert_eq!(edge_source(&conn, &const_call), "semantic");
}

/// An engine's exact call answer onto a tuple-struct constructor links to
/// the struct.
///
/// Control: drop `"Type"` from `ENGINE_ANSWER_CALL_TARGET_KINDS` - it stays
/// on its placeholder.
#[test]
fn an_engine_call_answer_links_a_tuple_struct_constructor_to_the_struct() {
    let (conn, [_, constructor_call], summary) = calls_onto_non_functions(SEMANTIC_SOURCE);
    assert_eq!(summary, LinkSummary { linked_edges: 2 });
    assert_eq!(edge_target(&conn, &constructor_call), (RUST_TUPLE_STRUCT.to_string(), true));
}

/// The same two addresses sent structurally stay on their placeholders: a
/// structural `CALLS` still lands only on a `Function`, even under an exact
/// key.
///
/// Control: `required_target_kind` widens every `CALLS`, not only an
/// engine's answer - both link.
#[test]
fn a_structural_call_onto_a_variable_or_a_type_stays_unlinked() {
    let (conn, edges, summary) = calls_onto_non_functions(STRUCTURAL_SOURCE);
    assert_eq!(summary, LinkSummary { linked_edges: 0 });
    for edge in &edges {
        let (to, resolved) = edge_target(&conn, edge);
        assert!(!resolved && to.starts_with("pending:"), "{edge} must stay on its placeholder, is on {to}");
    }
}

/// Under one exact address the kinds are tried in order, the first that
/// fits winning: a `Function` over a same-named `Variable` and `Type`, and
/// with no `Function`, the `Variable` over the `Type`.
///
/// Control: reorder `ENGINE_ANSWER_CALL_TARGET_KINDS` to `Variable` first -
/// the first call lands on the `Variable`.
#[test]
fn an_engine_call_answer_prefers_a_function_then_a_variable_then_a_type() {
    let mut conn = setup();
    let mut nodes = vec![member(rust_prelude(), "Function", "mycrate::prelude::marker", Vis::Public)];
    for kind in ["Function", "Variable", "Type"] {
        nodes.push(member(rust_util(), kind, "mycrate::util::all", Vis::Public));
    }
    for kind in ["Variable", "Type"] {
        nodes.push(member(rust_util(), kind, "mycrate::util::no_fn", Vis::Public));
    }
    nodes.extend(rust_lib_nodes());
    upsert(&mut conn, nodes);
    let call = |conn: &mut Connection, key: &str| {
        use_from_source(
            conn,
            "Function:src/prelude.rs:mycrate::prelude::marker",
            "CALLS",
            container_placeholder(rust_prelude(), "mycrate::util", KEY_QUALIFIED_NAME, key),
            SEMANTIC_SOURCE,
        )
    };
    let all = call(&mut conn, "mycrate::util::all");
    let no_fn = call(&mut conn, "mycrate::util::no_fn");

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 2 });
    assert_eq!(edge_target(&conn, &all), ("Function:src/util.rs:mycrate::util::all".to_string(), true));
    assert_eq!(edge_target(&conn, &no_fn), ("Variable:src/util.rs:mycrate::util::no_fn".to_string(), true));
}

/// One placeholder carrying a structural and a semantic `CALLS`, the only
/// candidate a `Variable`: the semantic edge links, the structural one stays
/// on the placeholder - and a second pass leaves both where they are.
#[test]
fn a_structural_and_a_semantic_call_onto_a_variable_are_decided_apart() {
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![
            symbol("src/main.ts", "run", "Function", true),
            symbol("src/main.ts", "init", "Function", true),
            symbol("src/x.ts", "handler", "Variable", true),
        ],
    );
    let placeholder = || exact_placeholder("src/main.ts", "src/x.ts", "handler");
    let structural =
        use_from_source(&mut conn, "Function:src/main.ts:init", "CALLS", placeholder(), STRUCTURAL_SOURCE);
    let semantic =
        use_from_source(&mut conn, "Function:src/main.ts:run", "CALLS", placeholder(), SEMANTIC_SOURCE);

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 1 });
    for pass in ["first", "second"] {
        assert_eq!(
            edge_target(&conn, &semantic),
            (TS_CONST_HANDLER.to_string(), true),
            "{pass} pass: semantic"
        );
        assert_eq!(edge_target(&conn, &structural), (placeholder().id, false), "{pass} pass: structural");
        link_all(&mut conn).unwrap();
    }
}

/// A semantic `CALLS` under a `name` key is not an engine's exact answer,
/// so it still lands only on a `Function`: an exported `Variable` of that
/// name does not take it.
///
/// Control: `is_engine_answer` without its `Key::QualifiedName` condition -
/// it links.
#[test]
fn a_semantic_name_keyed_call_onto_a_variable_stays_unlinked() {
    let mut conn = setup();
    upsert(
        &mut conn,
        vec![symbol("src/main.ts", "run", "Function", true), symbol("src/x.ts", "handler", "Variable", true)],
    );
    let edge = use_from_source(
        &mut conn,
        "Function:src/main.ts:run",
        "CALLS",
        placeholder_node("src/main.ts", "src/x.ts", "handler"),
        SEMANTIC_SOURCE,
    );

    assert_eq!(link_all(&mut conn).unwrap(), LinkSummary { linked_edges: 0 });
    assert!(!edge_target(&conn, &edge).1);
}

// --- GM-774: a container scope reached through a re-export -----------------
//
// A Rust placeholder addressed at `app::storage::schema` where `app` has no
// such module, only `pub use idx::{storage};`: its `scopePath`
// (`app`, `::storage`, `::schema`) lets the linker resolve the scope through
// the re-export to `idx::storage::schema` and look the name up there. The
// rows below are the ones the Rust plugin sends for that shape, written by
// hand. Every caller is `user::go`, a crate that has no say over `app`'s
// private rows.

fn gm774_path(scope: &str) -> QualifiedPath {
    let segments = scope.split("::");
    segments
        .fold(None, |path: Option<QualifiedPath>, name| {
            Some(match path {
                None => QualifiedPath::root(name),
                Some(path) => path.child("::", name),
            })
        })
        .unwrap()
}

/// A public function `name` in the container `container` (any module depth).
fn gm774_fn(container: &str, name: &str) -> NodeRecord {
    let file = format!("{}.rs", container.replace("::", "/"));
    let parent = container.rsplit_once("::").map(|(parent, _)| parent);
    member(
        At { file: &file, language: "rust", container, parent },
        "Function",
        &format!("{container}::{name}"),
        Vis::Public,
    )
}

/// A module declaration `module` (`idx::storage`), a member of its parent.
fn gm774_mod(module: &str) -> NodeRecord {
    let (parent, _) = module.rsplit_once("::").unwrap_or((module, module));
    let file = format!("{}.rs", parent.replace("::", "/"));
    member(
        At { file: &file, language: "rust", container: parent, parent: None },
        "Module",
        module,
        Vis::Public,
    )
}

/// `pub use <scope>::{<key>} [as <published>];` written in `container`.
fn gm774_use(container: &str, published: &str, scope: &str, key: &str) -> NodeRecord {
    let file = format!("{}.rs", container.replace("::", "/"));
    container_reexport(At { file: &file, language: "rust", container, parent: None }, published, scope, key)
}

fn gm774_user() -> At<'static> {
    At { file: "user/lib.rs", language: "rust", container: "user", parent: None }
}

/// `user::go` calls `name` addressed at `scope`, with `scope`'s segments as
/// its `scopePath` when `with_path`. Returns the diff and the edge id.
fn gm774_call(scope: &str, name: &str, with_path: bool) -> (Diff, String) {
    let caller = member(gm774_user(), "Function", "user::go", Vis::Public);
    let mut placeholder = container_placeholder(gm774_user(), scope, KEY_NAME, name);
    if with_path {
        placeholder.target.as_mut().unwrap().scope_path = Some(gm774_path(scope));
    }
    let edge = usage_edge(&caller.id, "CALLS", &placeholder);
    let id = edge.id.clone();
    (Diff { upsert_nodes: vec![caller, placeholder], upsert_edges: vec![edge], ..Default::default() }, id)
}

fn gm774_diff(nodes: Vec<NodeRecord>) -> Diff {
    Diff { upsert_nodes: nodes, ..Default::default() }
}

fn gm774_delete(ids: &[&str]) -> Diff {
    Diff { delete_node_ids: ids.iter().map(|id| id.to_string()).collect(), ..Default::default() }
}

/// `diffs` applied in order, then one `link_all`.
fn gm774_full(diffs: &[Diff]) -> Connection {
    let mut conn = setup();
    for diff in diffs {
        apply_diff(&mut conn, diff).unwrap();
    }
    link_all(&mut conn).unwrap();
    conn
}

/// `diffs` applied in order, each followed by `link_diff`.
fn gm774_incremental(diffs: &[Diff]) -> Connection {
    let mut conn = setup();
    for diff in diffs {
        apply_diff(&mut conn, diff).unwrap();
        link_diff(&mut conn, diff).unwrap();
    }
    conn
}

/// The edge's landing after each prefix of `diffs` (not yet written: no
/// landing, unresolved), linked in bulk and incrementally at
/// every prefix of `diffs`: the two must agree, or the bulk answer is not
/// one an edit can reach.
fn gm774_landing_at_every_prefix(diffs: &[Diff], edge: &str) -> Vec<(String, bool)> {
    (1..=diffs.len())
        .map(|n| {
            let full = gm774_full(&diffs[..n]);
            let incremental = gm774_incremental(&diffs[..n]);
            assert_eq!(usage_edges(&incremental), usage_edges(&full), "after {n} diff(s)");
            match full
                .query_row("SELECT toId, resolved FROM edges WHERE id = ?1", params![edge], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()
                .unwrap()
            {
                Some(landing) => landing,
                None => ("<no such edge yet>".to_string(), false),
            }
        })
        .collect()
}

/// `idx::storage::schema` globs `idx::storage::state`, which declares
/// `record`: the shape of `pub use super::state::*;` in `g_mesh_index`.
fn gm774_idx() -> Vec<NodeRecord> {
    vec![
        gm774_mod("idx::storage"),
        gm774_mod("idx::storage::schema"),
        gm774_mod("idx::storage::state"),
        gm774_use("idx::storage::schema", "*", "idx::storage::state", "*"),
        gm774_fn("idx::storage::state", "record"),
    ]
}

const GM774_IDX_RECORD: &str = "Function:idx/storage/state.rs:idx::storage::state::record";

/// A call through `pub use idx::{storage};` into a glob-fed module lands on
/// the declaration - the first reproduction of the task: before, the scope
/// `app::storage::schema` held nothing and the call stayed a placeholder.
///
/// Control: make `Resolver::resolve` skip step 2 (the `rebase` branch) - the
/// call stays unresolved.
#[test]
fn gm774_a_call_through_a_reexported_module_and_a_glob_links_to_the_declaration() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let mut nodes = gm774_idx();
    nodes.push(gm774_use("app", "storage", "idx", "storage"));
    nodes.push(gm774_mod("app::daemon"));
    let diffs = [gm774_diff(nodes), call];

    assert_eq!(
        gm774_landing_at_every_prefix(&diffs, &edge).last(),
        Some(&(GM774_IDX_RECORD.to_string(), true))
    );
}

/// The second reproduction: a crate re-exported under another name,
/// `pub use wirec as wire;`, which the plugin sends as a named row keyed `*`.
///
/// Control: make `Resolver::segment_modules` ignore `hop.names_module` rows -
/// unresolved.
#[test]
fn gm774_a_call_through_a_crate_alias_links_to_the_aliased_crates_declaration() {
    let (call, edge) = gm774_call("core1::wire", "make_edge", true);
    let diffs = [
        gm774_diff(vec![
            gm774_fn("wirec", "make_edge"),
            gm774_use("core1", "wire", "wirec", "*"),
            gm774_mod("core1::daemon"),
        ]),
        call,
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert_eq!(landing.last(), Some(&("Function:wirec.rs:wirec::make_edge".to_string(), true)));
}

/// A plugin that sends no `scopePath` is untouched: the same rows leave the
/// call unresolved, exactly as before.
///
/// Control: have `placeholder_from_row` fill `scope_path` from `scope` when
/// absent - the call links.
#[test]
fn gm774_a_placeholder_without_a_scope_path_stays_unresolved() {
    let (call, edge) = gm774_call("app::storage::schema", "record", false);
    let mut nodes = gm774_idx();
    nodes.push(gm774_use("app", "storage", "idx", "storage"));
    let diffs = [gm774_diff(nodes), call];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing.last().unwrap().1, "{landing:?}");
}

/// A scope that holds nodes is looked up as it always was, `scopePath` or
/// not: a local module's own declaration wins over the re-export beside it.
///
/// Control: make `Resolver::resolve` take step 2 before the plain walk - the
/// call lands on idx's `record`.
#[test]
fn gm774_a_scope_with_its_own_declaration_is_not_rebased() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let mut nodes = gm774_idx();
    nodes.push(gm774_use("app", "storage", "idx", "storage"));
    nodes.push(gm774_fn("app::storage::schema", "record"));
    let diffs = [gm774_diff(nodes), call];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert_eq!(
        landing.last(),
        Some(&("Function:app/storage/schema.rs:app::storage::schema::record".to_string(), true))
    );
}

/// `n` re-export hops from `app`'s `x` to a module `c<n>::x` holding
/// `record`: `app` publishes `x` from `c1`, `c1` publishes `x` from `c2`, and
/// so on. The call asks for `app::x`.
fn gm774_chain(n: usize) -> (Vec<Diff>, String) {
    let (call, edge) = gm774_call("app::x", "record", true);
    let mut nodes = vec![gm774_use("app", "x", "c1", "x"), gm774_mod("app::daemon")];
    for i in 1..n {
        nodes.push(gm774_use(&format!("c{i}"), "x", &format!("c{}", i + 1), "x"));
    }
    nodes.push(gm774_mod(&format!("c{n}::x")));
    nodes.push(gm774_fn(&format!("c{n}::x"), "record"));
    (vec![gm774_diff(nodes), call], edge)
}

/// The re-export depth cap, one budget for a whole scope path: a module
/// eight hops away is reached, one nine hops away is not.
///
/// Control: raise the budget (`MAX_REEXPORT_DEPTH` as the `rebase` budget
/// plus one, or an unbounded loop in `segment_modules`) - the nine-hop call
/// links; lower it by one - the eight-hop call stays unresolved.
#[test]
fn gm774_a_module_eight_re_exports_away_is_reached_and_nine_is_not() {
    let (diffs, edge) = gm774_chain(8);
    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(landing.last().unwrap().1, "eight hops: {landing:?}");

    let (diffs, edge) = gm774_chain(9);
    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing.last().unwrap().1, "nine hops: {landing:?}");
}

/// A re-export cycle ends without a module and without a hang, and a cycle
/// beside a real exit does not stop the exit from being found. The outcome
/// alone cannot tell the visited set from the hop budget (both end the cycle
/// with no module); the next test reads the budget the cycle leaves.
fn gm774_cycle() -> Vec<NodeRecord> {
    vec![
        gm774_use("app", "x", "b", "x"),
        gm774_use("b", "x", "app", "x"),
        gm774_mod("app::daemon"),
        gm774_mod("b::daemon"),
    ]
}

#[test]
fn gm774_a_re_export_cycle_ends_and_does_not_hide_the_exit() {
    let (call, edge) = gm774_call("app::x", "record", true);
    let cycle = gm774_cycle();
    let landing =
        gm774_landing_at_every_prefix(&[gm774_diff(cycle), gm774_call("app::x", "record", true).0], &edge);
    assert!(!landing.last().unwrap().1, "{landing:?}");

    let mut with_exit = gm774_cycle();
    with_exit.push(gm774_use("b", "x", "m", "x"));
    with_exit.push(gm774_mod("m::x"));
    with_exit.push(gm774_fn("m::x", "record"));
    let landing = gm774_landing_at_every_prefix(&[gm774_diff(with_exit), call], &edge);
    assert_eq!(landing.last(), Some(&("Function:m/x.rs:m::x::record".to_string(), true)));
}

/// A cycle in one segment's walk ends by the visited set and leaves the rest
/// of the path's hop budget, which a hop-cap-only walk would spend to zero.
///
/// Control: drop the `visited.insert` check in `segment_modules` - the cycle
/// spends the whole budget and the assertion on it fails.
#[test]
fn gm774_a_re_export_cycle_ends_by_the_visited_set_and_keeps_the_budget() {
    let conn = gm774_full(&[gm774_diff(gm774_cycle())]);
    let rules = bundled_rules();
    let mut resolver = Resolver::new(&conn, &rules).unwrap();
    let (mut budget, mut visited) = (MAX_REEXPORT_DEPTH, HashSet::new());

    let modules =
        resolver.segment_modules("rust", "app", "::", "x", None, &mut budget, &mut visited).unwrap();

    assert!(modules.is_empty(), "{modules:?}");
    assert_eq!(budget, MAX_REEXPORT_DEPTH - 3, "app::x, b::x, then app::x again, already visited");
}

/// Two modules at the shallowest level that names any are ambiguous and the
/// call stays unresolved; a module at a shallower level wins over one a
/// level deeper.
///
/// Control: take the first module instead of requiring exactly one in
/// `rebase_uncached` - the ambiguous call links; ignore the shallowest-level
/// stop in `segment_modules` (`!modules.is_empty()` break) - the second call
/// becomes ambiguous.
#[test]
fn gm774_a_scope_naming_two_modules_is_ambiguous_and_the_shallowest_wins() {
    let (call, edge) = gm774_call("app::x", "record", true);
    let both = vec![
        gm774_use("app", "x", "k1", "x"),
        gm774_use("app", "x", "k2", "x"),
        gm774_mod("k1::x"),
        gm774_mod("k2::x"),
        gm774_fn("k1::x", "record"),
        gm774_fn("k2::x", "record"),
    ];
    let landing =
        gm774_landing_at_every_prefix(&[gm774_diff(both), gm774_call("app::x", "record", true).0], &edge);
    assert!(!landing.last().unwrap().1, "{landing:?}");

    let shallow_and_deep = vec![
        gm774_use("app", "x", "k1", "x"),
        gm774_use("app", "x", "c1", "x"),
        gm774_use("c1", "x", "c2", "x"),
        gm774_mod("k1::x"),
        gm774_mod("c2::x"),
        gm774_fn("k1::x", "record"),
        gm774_fn("c2::x", "record"),
    ];
    let landing = gm774_landing_at_every_prefix(&[gm774_diff(shallow_and_deep), call], &edge);
    assert_eq!(landing.last(), Some(&("Function:k1/x.rs:k1::x::record".to_string(), true)));
}

// --- the same, incrementally ---

/// A real local module replaced by `pub use idx::{storage};` in one diff: the
/// placeholder waiting at the module's scope follows the re-export, as
/// `link_all` does (review finding 1).
///
/// Control: in `Resolver::resolve`, record the scope in `path_scopes` only
/// when it holds no node (the old behaviour) - the incremental edge stays on
/// the deleted module's declaration's placeholder, and the equality fails.
#[test]
fn gm774_a_local_module_replaced_by_a_reexport_relinks_incrementally() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let local = || gm774_fn("app::storage::schema", "record");
    let diffs = [
        gm774_diff({
            let mut nodes = gm774_idx();
            nodes.push(local());
            nodes
        }),
        call,
        Diff {
            delete_node_ids: vec![local().id],
            upsert_nodes: vec![gm774_use("app", "storage", "idx", "storage")],
            ..Default::default()
        },
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert_eq!(landing[1], ("Function:app/storage/schema.rs:app::storage::schema::record".to_string(), true));
    assert_eq!(landing[2], (GM774_IDX_RECORD.to_string(), true));
}

/// The same split over three diffs, for a call that was unresolved before
/// (the local module lacked the name): the module's last member goes, then
/// the re-export arrives.
///
/// Control: as the previous test.
#[test]
fn gm774_a_name_missing_from_a_local_module_links_once_it_is_replaced_by_a_reexport() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let other = || gm774_fn("app::storage::schema", "other");
    let diffs = [
        gm774_diff({
            let mut nodes = gm774_idx();
            nodes.push(other());
            nodes
        }),
        call,
        gm774_delete(&[&other().id]),
        gm774_diff(vec![gm774_use("app", "storage", "idx", "storage")]),
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing[1].1 && !landing[2].1, "{landing:?}");
    assert_eq!(landing[3], (GM774_IDX_RECORD.to_string(), true));
}

/// `pub use idx::*;` links the call; a named `pub use extcrate::storage;`
/// added beside it shadows the glob (ADR 0020) even though it leads nowhere,
/// so the call unlinks, as in `link_all` (review finding 2).
///
/// Control: in `Resolver::segment_modules`'s union mode use `self.hops`
/// instead of `shadowed_hops` - the incremental edge stays linked.
#[test]
fn gm774_a_named_row_added_beside_a_glob_unlinks_the_call_incrementally() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let diffs = [
        gm774_diff({
            let mut nodes = gm774_idx();
            nodes.push(gm774_use("app", "*", "idx", "*"));
            nodes
        }),
        call,
        gm774_diff(vec![gm774_use("app", "storage", "extcrate", "storage")]),
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert_eq!(landing[1], (GM774_IDX_RECORD.to_string(), true));
    assert!(!landing[2].1, "{landing:?}");
}

/// A module declared in `app` (`mod storage;`) whose file is not indexed is
/// still `app`'s module: the glob `pub use idx::*;` does not supply it, and
/// the call stays unresolved - in bulk and incrementally (review finding 4).
///
/// Control: in `Resolver::rebase_uncached` and `rebase_all` use `exists` in
/// place of `module_present` - the call links to idx's `record`.
#[test]
fn gm774_a_declared_module_without_an_indexed_file_is_not_replaced_by_a_glob() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let diffs = [
        gm774_diff({
            let mut nodes = gm774_idx();
            nodes.push(gm774_mod("app::storage"));
            nodes
        }),
        call,
        gm774_diff(vec![gm774_use("app", "*", "idx", "*")]),
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing.last().unwrap().1, "{landing:?}");

    // The declaration arriving after the glob has linked the call unlinks it.
    let late = [
        gm774_diff({
            let mut nodes = gm774_idx();
            nodes.push(gm774_use("app", "*", "idx", "*"));
            nodes
        }),
        gm774_call("app::storage::schema", "record", true).0,
        gm774_diff(vec![gm774_mod("app::storage")]),
    ];
    let landing = gm774_landing_at_every_prefix(&late, &edge);
    assert_eq!(landing[1], (GM774_IDX_RECORD.to_string(), true));
    assert!(!landing[2].1, "{landing:?}");
}

/// Removing the re-export unlinks the call, adding it back relinks it, and
/// a declaration that only arrives later in the resolved module links the
/// call waiting at the alias scope.
///
/// Control: drop trigger 8 (`alias_scopes_changed` in `link_diff`) - the
/// removal leaves the edge linked; drop trigger 9 (`alias_images`) - the late
/// declaration leaves it unresolved.
#[test]
fn gm774_removing_and_adding_a_reexport_or_a_declaration_moves_the_link() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let row = || gm774_use("app", "storage", "idx", "storage");
    let mut without_record = gm774_idx();
    let record = without_record.pop().unwrap();
    without_record.push(gm774_fn("idx::storage::state", "other"));
    let diffs = [
        gm774_diff({
            let mut nodes = without_record;
            nodes.push(row());
            nodes
        }),
        call,
        gm774_diff(vec![record]),
        gm774_delete(&[&row().id]),
        gm774_diff(vec![row()]),
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing[1].1, "unresolved while the name is missing: {landing:?}");
    assert_eq!(landing[2], (GM774_IDX_RECORD.to_string(), true));
    assert!(!landing[3].1, "unlinked with the row gone: {landing:?}");
    assert_eq!(landing[4], (GM774_IDX_RECORD.to_string(), true));
}

/// Trigger 9, exact half: a call `app::storage::schema::T::m()` through
/// `pub use idx::storage;` is a `qualifiedName` placeholder at the alias
/// scope keyed `storage::schema::T::m` - the crate-relative key the Rust
/// plugin builds, spelled like the member's own `qualifiedName` in
/// `idx::storage::schema`. With no declaration of `T` in that module (only
/// the member is there), `heads_of_members` seeds no head, so neither a name
/// image nor `waiting_on_a_head` reaches the placeholder: only the image of
/// the member's exact seed does, and `link_all` links it by the exact key
/// after the rebase.
///
/// Control: in `link_diff`, drop `addresses.extend(exact_images)` - the
/// incremental edge stays unresolved after the member arrives.
#[test]
fn gm774_a_member_whose_head_is_not_declared_beside_it_links_through_its_exact_image() {
    let key = gm774_path("storage::schema::T::m");
    let mut placeholder =
        container_placeholder(gm774_user(), "app::storage::schema", KEY_QUALIFIED_NAME, &key.display());
    {
        let target = placeholder.target.as_mut().unwrap();
        target.key_path = Some(key.clone());
        target.scope_path = Some(gm774_path("app::storage::schema"));
    }
    let caller = member(gm774_user(), "Function", "user::go", Vis::Public);
    let call = usage_edge(&caller.id, "CALLS", &placeholder);
    let edge = call.id.clone();
    let mut method = member(
        At {
            file: "idx/storage/schema.rs",
            language: "rust",
            container: "idx::storage::schema",
            parent: Some("idx::storage"),
        },
        "Function",
        &key.display(),
        Vis::Public,
    );
    method.native_kind = Some("method".to_string());
    method.qualified_path = Some(key);
    let method_id = method.id.clone();
    let diffs = [
        gm774_diff(vec![
            gm774_mod("idx::storage"),
            gm774_mod("idx::storage::schema"),
            gm774_fn("idx::storage::schema", "other"),
            gm774_use("app", "storage", "idx", "storage"),
        ]),
        Diff { upsert_nodes: vec![caller, placeholder], upsert_edges: vec![call], ..Default::default() },
        gm774_diff(vec![method]),
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing[1].1, "unresolved before the member exists: {landing:?}");
    assert_eq!(landing[2], (method_id, true));
}

/// D1(a): the crate-alias row `pub use wirec as wire;` added or removed
/// moves the link of a call through `core1::wire`.
///
/// Control: as the crate-alias test above (`names_module` ignored) for the
/// link; the removal half needs trigger 8.
#[test]
fn gm774_a_crate_alias_row_added_or_removed_moves_the_link() {
    let (call, edge) = gm774_call("core1::wire", "make_edge", true);
    let row = || gm774_use("core1", "wire", "wirec", "*");
    let diffs = [
        gm774_diff(vec![gm774_fn("wirec", "make_edge"), gm774_mod("core1::daemon")]),
        call,
        gm774_diff(vec![row()]),
        gm774_delete(&[&row().id]),
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert!(!landing[1].1 && landing[2].1 && !landing[3].1, "{landing:?}");
}

// --- the table the incremental triggers read ---

fn gm774_alias_rows(conn: &Connection, scope: &str) -> Vec<String> {
    conn.prepare("SELECT resolved FROM scope_aliases WHERE scope = ?1 ORDER BY resolved")
        .unwrap()
        .query_map(params![scope], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

/// `scope_aliases` records every container scope a placeholder with a
/// `scopePath` waits at: a scope that holds a node gets one empty row (so a
/// later re-export replacing it is seen), a scope through a re-export gets
/// the module it means, and a scope whose later segment leads nowhere gets an
/// empty row, not the prefix reached (review findings 1 and 3).
///
/// Control: record the scope only when it holds no node - the local scope has
/// no row; `break` instead of an empty return in `Resolver::rebase_all` -
/// `app::storage::missing` stores `idx::storage`.
#[test]
fn gm774_scope_aliases_hold_a_row_for_every_scope_with_a_path() {
    let mut nodes = gm774_idx();
    nodes.push(gm774_use("app", "storage", "idx", "storage"));
    nodes.push(gm774_fn("app::local", "here"));
    let mut diffs = vec![gm774_diff(nodes)];
    for scope in ["app::storage::schema", "app::local", "app::storage::missing"] {
        diffs.push(gm774_call(scope, "record", true).0);
    }
    let conn = gm774_full(&diffs);

    assert_eq!(gm774_alias_rows(&conn, "app::storage::schema"), ["idx::storage::schema"]);
    assert_eq!(gm774_alias_rows(&conn, "app::local"), [""]);
    assert_eq!(gm774_alias_rows(&conn, "app::storage::missing"), [""]);
}

// --- a crate alias and the globs beside it ---

/// `pub use other::*; pub use wirec as wire;`: the alias names a module, not
/// an item, so in a name walk it does not shadow the glob's function `wire`
/// (review finding 5).
///
/// Control: drop the `module_segment` condition from `shadowed_hops`' check
/// on `names_module` rows (shadow always) - the call stays unresolved.
#[test]
fn gm774_a_crate_alias_does_not_shadow_a_glob_in_a_name_walk() {
    let (call, edge) = gm774_call("app", "wire", false);
    let diffs = [
        gm774_diff(vec![
            gm774_use("app", "*", "other", "*"),
            gm774_use("app", "wire", "wirec", "*"),
            gm774_fn("other", "wire"),
            gm774_fn("wirec", "make_edge"),
        ]),
        call,
    ];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert_eq!(landing.last(), Some(&("Function:other.rs:other::wire".to_string(), true)));
}

/// The other side: in a path segment the same alias does shadow the glob, so
/// `app::storage::schema` goes through `pub use alt as storage;` and not
/// through `pub use idx::*;`.
///
/// Control: shadow nothing for `names_module` rows (`module_segment` ignored
/// the other way) - the alias and the glob both name a module and the call
/// is ambiguous.
#[test]
fn gm774_a_crate_alias_shadows_a_glob_in_a_path_segment() {
    let (call, edge) = gm774_call("app::storage::schema", "record", true);
    let mut nodes = gm774_idx();
    nodes.push(gm774_use("app", "*", "idx", "*"));
    nodes.push(gm774_use("app", "storage", "alt", "*"));
    nodes.push(gm774_mod("alt::schema"));
    nodes.push(gm774_fn("alt::schema", "record"));
    let diffs = [gm774_diff(nodes), call];

    let landing = gm774_landing_at_every_prefix(&diffs, &edge);
    assert_eq!(landing.last(), Some(&("Function:alt/schema.rs:alt::schema::record".to_string(), true)));
}
