//! What a pass tells the daemon about whether the plugin's engine answered:
//! the typed error of an incomplete whole-project pass that names no files,
//! and `Applied::semantic_complete` of a per-file pass. The supervisor turns
//! the first into "owed" and the second into "ask the whole project again"
//! (`daemon::lifecycle`).

use super::*;

const REASON: &str = "the semantic engine could not be started: no pyright";

/// The plugin side of a reparse of `src/lib.rs` followed by its per-file
/// semantic pass, answered `incomplete` or not.
fn stub_reparse_then_pass(
    mut reader: std::io::PipeReader,
    mut writer: std::io::PipeWriter,
    request_id: RequestId,
    pass_incomplete: bool,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf_reader = BufReader::new(&mut reader);
        let request: ControlEnvelope = read_message(&mut buf_reader).unwrap().unwrap();
        assert!(matches!(request.message, ControlMessage::FileChanged { .. }), "{:?}", request.message);
        let reply = |id: RequestId, incomplete: bool| FileChangeResponse {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: FileChangeDiff::default(),
            incomplete,
            incomplete_reason: incomplete.then(|| REASON.to_string()),
            unfinished_files: None,
        };
        write_message(&mut writer, &reply(request_id, false)).unwrap();
        let request: ControlEnvelope = read_message(&mut buf_reader).unwrap().unwrap();
        let id = request.id.clone().expect("the pass is a request");
        assert!(matches!(request.message, ControlMessage::SemanticPass { .. }), "{:?}", request.message);
        write_message(&mut writer, &reply(id, pass_incomplete)).unwrap();
    })
}

fn reparse(semantic_capable: bool, stub: Option<bool>) -> FileChangeOutcome {
    let (plugin_reader, mut core_writer) = std::io::pipe().unwrap();
    let (core_reader, plugin_writer) = std::io::pipe().unwrap();
    let conn = IndexStore::new(setup_conn());
    let request_id = RequestId::Number(9);
    let plugin = match stub {
        Some(pass_incomplete) => {
            Some(stub_reparse_then_pass(plugin_reader, plugin_writer, request_id.clone(), pass_incomplete))
        }
        None => {
            // The plugin answers the reparse and goes away: a pass that is
            // sent fails, and an incapable plugin is never sent one.
            let structural = FileChangeResponse {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: request_id.clone(),
                result: FileChangeDiff { upsert_nodes: vec![canned_node("n1")], ..Default::default() },
                incomplete: false,
                incomplete_reason: None,
                unfinished_files: None,
            };
            Some(spawn_stub_plugin(
                plugin_reader,
                plugin_writer,
                "src/lib.rs",
                request_id.clone(),
                structural,
                None,
            ))
        }
    };
    let mut buf_reader = BufReader::new(core_reader);
    let outcome = apply_file_change(
        &mut buf_reader,
        &mut core_writer,
        &conn,
        project_root().path(),
        "rust",
        "src/lib.rs",
        request_id,
        &EmbeddingPipeline::disabled(),
        TEST_TIMEOUT,
        TEST_TIMEOUT,
        semantic_capable,
        &mut on_timeout_must_not_fire,
    )
    .unwrap();
    if let Some(plugin) = plugin {
        plugin.join().unwrap();
    }
    outcome
}

/// *Control:* return `semantic_complete: true` unconditionally from
/// `apply_file_change_in` -> the incomplete, failed and incapable cases fail.
#[test]
fn a_per_file_pass_answered_complete_says_so() {
    assert_eq!(
        reparse(true, Some(false)),
        FileChangeOutcome::Applied { reextracted: 0, semantic_complete: true }
    );
}

#[test]
fn a_per_file_pass_answered_incomplete_is_not_complete() {
    assert_eq!(
        reparse(true, Some(true)),
        FileChangeOutcome::Applied { reextracted: 0, semantic_complete: false },
        "an engine that could not start answers incomplete: that must not re-arm anything"
    );
}

#[test]
fn a_per_file_pass_that_failed_or_never_ran_is_not_complete() {
    assert_eq!(reparse(true, None), FileChangeOutcome::Applied { reextracted: 0, semantic_complete: false });
    assert_eq!(reparse(false, None), FileChangeOutcome::Applied { reextracted: 0, semantic_complete: false });
}

/// *Control:* `bail!` with the old untyped message again in
/// `apply_semantic_pass_in` -> the downcast is `None` and this fails.
#[test]
fn an_incomplete_whole_project_pass_with_no_file_list_is_the_typed_error() {
    let (plugin_reader, mut core_writer) = std::io::pipe().unwrap();
    let (core_reader, plugin_writer) = std::io::pipe().unwrap();
    let conn = IndexStore::new(setup_conn());
    let plugin = spawn_semantic_stub(
        plugin_reader,
        plugin_writer,
        Vec::new(),
        FileChangeDiff::default(),
        true,
        Some(REASON),
    );

    let mut buf_reader = BufReader::new(core_reader);
    let err = apply_semantic_pass(
        &mut buf_reader,
        &mut core_writer,
        &conn,
        "rust",
        None,
        Vec::new(),
        RequestId::Number(1),
        &EmbeddingPipeline::disabled(),
        TEST_TIMEOUT,
        &mut on_timeout_must_not_fire,
    )
    .expect_err("an incomplete whole-project pass is not a completed one");
    plugin.join().unwrap();

    let typed =
        err.downcast_ref::<IncompleteWholeProjectPass>().expect("the supervisor recognises it by type");
    assert_eq!(typed.0, REASON);
    assert!(
        err.to_string().contains("incomplete whole-project semantic pass")
            && err.to_string().contains(REASON),
        "the message the status shows is unchanged: {err}"
    );
}

/// A complete whole-project pass is neither an error nor a reason to ask
/// again.
#[test]
fn a_complete_whole_project_pass_is_not_that_error() {
    let (plugin_reader, mut core_writer) = std::io::pipe().unwrap();
    let (core_reader, plugin_writer) = std::io::pipe().unwrap();
    let conn = IndexStore::new(setup_conn());
    let plugin =
        spawn_semantic_stub(plugin_reader, plugin_writer, Vec::new(), FileChangeDiff::default(), false, None);

    let mut buf_reader = BufReader::new(core_reader);
    let outcome = apply_semantic_pass(
        &mut buf_reader,
        &mut core_writer,
        &conn,
        "rust",
        None,
        Vec::new(),
        RequestId::Number(1),
        &EmbeddingPipeline::disabled(),
        TEST_TIMEOUT,
        &mut on_timeout_must_not_fire,
    );
    plugin.join().unwrap();

    assert!(outcome.is_ok(), "{outcome:?}");
}
