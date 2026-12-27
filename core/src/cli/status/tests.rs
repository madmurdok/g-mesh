use std::fs;

use rusqlite::Connection;

use super::*;
use crate::fsutil::mtime_millis;
use crate::index_health::{discover_source_files, Coverage};
use crate::indexing_status::{EmbedProgress, SemanticProgress, WalkProgress};
use crate::paths::state_dir::project_dir;
use crate::plugin_manifest::DiscoveredPlugins;
use crate::storage::schema;
use crate::storage::schema::SemanticLeftover;

/// The plugins this checkout ships - their real `plugin.toml`s, read from
/// `plugins/` beside `core/` exactly as `plugin_manifest::bundled_roots` finds them in
/// a checkout. Discovery only parses the manifests, so no plugin needs to be
/// built. Deliberately not `default_roots`, which would also read whatever
/// the machine running the tests has under `~/.g-mesh/plugins/`.
fn bundled_plugins() -> DiscoveredPlugins {
    let checkout_root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins");
    plugin_manifest::discover(&[checkout_root]).unwrap()
}

/// A project directory with the given files, and an index database
/// alongside it that no daemon owns.
struct Fixture {
    project: tempfile::TempDir,
    state: tempfile::TempDir,
}

impl Fixture {
    fn new(files: &[(&str, &str)]) -> Self {
        let project = tempfile::tempdir().unwrap();
        for (path, contents) in files {
            let full = project.path().join(path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&full, contents).unwrap();
        }
        Self { project, state: tempfile::tempdir().unwrap() }
    }

    fn root(&self) -> &Path {
        self.project.path()
    }

    fn db_path(&self) -> PathBuf {
        self.state.path().join("index.db")
    }

    /// Opens (creating on first call) the index this fixture's status is
    /// computed against.
    fn index(&self) -> Connection {
        let conn = Connection::open(self.db_path()).unwrap();
        schema::ensure_current(&conn, &crate::plugin_manifest::fingerprint::fixture_indexer_version())
            .unwrap();
        conn
    }

    /// Records the `File` node the plugin would emit for `path`.
    fn index_file(&self, conn: &Connection, path: &str, has_syntax_errors: bool) {
        conn.execute(
            "INSERT INTO nodes (id, kind, name, qualifiedName, filePath, startLine, startCol,
                                    endLine, endCol, language, hasSyntaxErrors)
                 VALUES (?1, 'File', ?1, ?1, ?1, 1, 0, 1, 0, 'typescript', ?2)",
            rusqlite::params![path, has_syntax_errors],
        )
        .unwrap();
    }

    /// Records the on-disk baseline the incremental path would write.
    fn record_baseline(&self, conn: &Connection, path: &str, mtime_millis: i64) {
        conn.execute(
            "INSERT INTO indexed_files (filePath, mtimeMillis, contentHash)
                 VALUES (?1, ?2, 'hash')",
            rusqlite::params![path, mtime_millis],
        )
        .unwrap();
    }

    fn current_mtime(&self, path: &str) -> i64 {
        mtime_millis(&fs::metadata(self.root().join(path)).unwrap()).unwrap()
    }

    fn status(&self) -> IndexStatus {
        index_status(self.root(), &self.db_path(), &bundled_plugins(), Mode::Full).unwrap()
    }
}

#[test]
fn a_project_with_no_index_owes_work_for_every_file_it_has() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;"), ("b.ts", "export const b = 2;")]);

    let status = fixture.status();

    assert_eq!(status.coverage.unwrap().discovered, 2);
    assert_eq!(status.coverage.unwrap().indexed, 0);
    assert_eq!(status.coverage.unwrap().dirty, 2);
    assert!(!status.bulk_indexed);
    assert_eq!(status.coverage.unwrap().ratio(), 0.0);
}

#[test]
fn a_fully_indexed_project_reports_complete_coverage_and_nothing_dirty() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;"), ("src/b.tsx", "export const b = 2;")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);
    fixture.index_file(&conn, "src/b.tsx", false);
    // GM-264: the roll-up `record_bulk_index` now checks fires only once
    // every *present* language (here, just "typescript" - `index_file`'s
    // own doc comment) has its own `language_state.bulkIndexedAt` set -
    // see `storage::schema::record_bulk_index`'s doc comment.
    schema::record_language_bulk_indexed(&conn, "typescript", None).unwrap();
    schema::record_bulk_index(&conn).unwrap();

    let status = fixture.status();

    assert_eq!(status.coverage.unwrap().discovered, 2);
    assert_eq!(status.coverage.unwrap().indexed, 2);
    assert_eq!(status.coverage.unwrap().dirty, 0, "a bulk-indexed file with no baseline is not stale");
    assert!(status.bulk_indexed);
    assert_eq!(status.coverage.unwrap().ratio(), 1.0);
}

/// The acceptance criterion's "known dirty-queue size": one file the
/// index has never seen, and one whose recorded baseline no longer
/// matches what is on disk.
#[test]
fn dirty_counts_never_indexed_files_and_files_whose_baseline_went_stale() {
    let fixture = Fixture::new(&[
        ("fresh.ts", "export const fresh = 1;"),
        ("edited.ts", "export const edited = 1;"),
        ("new.ts", "export const brand_new = 1;"),
    ]);
    let conn = fixture.index();
    fixture.index_file(&conn, "fresh.ts", false);
    fixture.index_file(&conn, "edited.ts", false);
    // `new.ts` deliberately has no node at all.
    fixture.record_baseline(&conn, "fresh.ts", fixture.current_mtime("fresh.ts"));
    // A baseline from before the file was last written.
    fixture.record_baseline(&conn, "edited.ts", fixture.current_mtime("edited.ts") - 10_000);

    let status = fixture.status();

    assert_eq!(status.coverage.unwrap().discovered, 3);
    assert_eq!(status.coverage.unwrap().indexed, 2);
    assert_eq!(status.coverage.unwrap().dirty, 2, "the never-indexed file and the stale one");
    assert!((status.coverage.unwrap().ratio() - 2.0 / 3.0).abs() < f64::EPSILON);
}

#[test]
fn files_the_plugin_could_only_partly_parse_are_listed() {
    let fixture = Fixture::new(&[
        ("broken.ts", "export function ("),
        ("also-broken.ts", "class {"),
        ("fine.ts", "export const fine = 1;"),
    ]);
    let conn = fixture.index();
    fixture.index_file(&conn, "broken.ts", true);
    fixture.index_file(&conn, "also-broken.ts", true);
    fixture.index_file(&conn, "fine.ts", false);

    let status = fixture.status();

    assert_eq!(status.syntax_error_files, vec!["also-broken.ts", "broken.ts"], "sorted");
}

/// The walk has to agree with the one that built the index, or every file
/// the plugin never looked at would read as a permanent coverage hole.
#[test]
fn the_walk_skips_exactly_what_the_plugins_walk_skips() {
    let fixture = Fixture::new(&[
        ("keep.ts", ""),
        ("keep.mjs", ""),
        ("README.md", ""),
        ("styles.css", ""),
        (".gitignore", "ignored/\n"),
        ("ignored/hidden.ts", ""),
        ("node_modules/dep/index.ts", ""),
        ("dist/bundle.js", ""),
        (".git/hooks/pre-commit.js", ""),
        (".claude/worktrees/copy/a.ts", ""),
    ]);

    let mut found: Vec<String> = discover_source_files(fixture.root(), &bundled_plugins())
        .unwrap()
        .into_iter()
        .map(|f| f.relative)
        .collect();
    found.sort();

    assert_eq!(found, vec!["keep.mjs", "keep.ts"]);
}

/// Every discovered language's files count, in coverage and in the dirty
/// queue alike - not only the extensions of the TS plugin.
#[test]
fn rust_and_python_files_count_toward_coverage_and_the_dirty_queue() {
    let fixture = Fixture::new(&[
        ("src/lib.rs", "pub fn a() {}"),
        ("src/edited.rs", "pub fn b() {}"),
        ("app/main.py", "def main(): pass"),
        ("app/new.py", "def new(): pass"),
        ("web/index.ts", "export const a = 1;"),
    ]);
    let conn = fixture.index();
    fixture.index_file(&conn, "src/lib.rs", false);
    fixture.index_file(&conn, "src/edited.rs", false);
    fixture.index_file(&conn, "app/main.py", false);
    fixture.index_file(&conn, "web/index.ts", false);
    // `app/new.py` has no node at all; `src/edited.rs`'s baseline predates
    // its last write.
    fixture.record_baseline(&conn, "src/edited.rs", fixture.current_mtime("src/edited.rs") - 10_000);

    let status = fixture.status();

    assert_eq!(
        status.coverage.unwrap().discovered,
        5,
        "every language's files are discovered, not only JS/TS"
    );
    assert_eq!(status.coverage.unwrap().indexed, 4);
    assert_eq!(status.coverage.unwrap().dirty, 2, "the never-indexed .py and the stale .rs");
}

/// Each language's `[plugin.workspace] exclude_dirs` applies to that
/// language's files only: Rust's `target/` and Python's `.venv/` are not
/// counted, while a Python file under TypeScript's `dist/` and a TypeScript
/// file under Rust's `target/` still are - the plugins that own them walk
/// those directories.
#[test]
fn each_languages_excluded_dirs_hide_only_that_languages_files() {
    let fixture = Fixture::new(&[
        ("src/lib.rs", ""),
        ("target/debug/build/out.rs", ""),
        ("pkg/mod.py", ""),
        (".venv/lib/site.py", ""),
        ("pkg/__pycache__/cached.py", ""),
        ("dist/tool.py", ""),
        ("dist/bundle.js", ""),
        ("target/generated.ts", ""),
    ]);

    let mut found: Vec<String> = discover_source_files(fixture.root(), &bundled_plugins())
        .unwrap()
        .into_iter()
        .map(|f| f.relative)
        .collect();
    found.sort();

    assert_eq!(found, vec!["dist/tool.py", "pkg/mod.py", "src/lib.rs", "target/generated.ts"]);
}

#[test]
fn a_project_with_no_source_files_is_covered_rather_than_dividing_by_zero() {
    let fixture = Fixture::new(&[("README.md", "# nothing to index")]);

    let status = fixture.status();

    assert_eq!(status.coverage.unwrap().discovered, 0);
    assert_eq!(status.coverage.unwrap().ratio(), 1.0);
    assert_eq!(status.coverage.unwrap().dirty, 0);
}

#[test]
fn a_report_renders_every_field_it_was_asked_for() {
    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::Running { pid: 4242 },
        build: BuildState::Current,
        plugins: vec![PluginReport {
            language: "typescript".to_string(),
            state: PluginState::Active { pid: 4243 },
        }],
        suspended_languages: Vec::new(),
        last_used: Some(LastUsed {
            timestamp: "2026-07-31 00:00:00.000".to_string(),
            idle: Duration::from_secs(3 * 60 * 60),
        }),
        index: IndexStatus {
            bulk_indexed: true,
            semantic_pass_completed: true,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 4, indexed: 3, dirty: 1 }),
            syntax_error_files: vec!["src/broken.ts".to_string()],
        },
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };

    let rendered = render(&report);

    assert!(rendered.contains("running (pid 4242)"), "{rendered}");
    assert!(rendered.contains("daemon build:    this build"), "{rendered}");
    assert!(rendered.contains("active (pid 4243)"), "{rendered}");
    assert!(rendered.contains("3 hours ago"), "{rendered}");
    assert!(rendered.contains("75.0% (3/4 source files)"), "{rendered}");
    assert!(rendered.contains("1 awaiting reindex"), "{rendered}");
    assert!(rendered.contains("src/broken.ts"), "{rendered}");
    assert!(rendered.contains("semantic pass:   complete"), "{rendered}");
}

/// An interrupted workspace reindex is named with its language and trigger.
///
/// Control: drop the `pending reindex:` loop from `render` -> not named.
#[test]
fn an_interrupted_workspace_reindex_is_named() {
    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::NotRunning,
        build: BuildState::Current,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed: true,
            semantic_pass_completed: true,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: vec![("rust".to_string(), "Cargo.toml".to_string())],
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 1, indexed: 1, dirty: 0 }),
            syntax_error_files: Vec::new(),
        },
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };

    let rendered = render(&report);

    assert!(rendered.contains("pending reindex: rust (after Cargo.toml changed)"), "{rendered}");
}

/// The gap task 62cc2d0f closes: a walked index whose semantic pass never
/// finished must not read as fully healthy just because `bulk_indexed` is
/// true - `status` is the explicit-surfacing half of the fix (the other
/// half is the daemon retrying on its own next start).
#[test]
fn a_walked_index_with_no_completed_semantic_pass_is_called_out() {
    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::NotRunning,
        build: BuildState::NotRunning,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed: true,
            semantic_pass_completed: false,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 4, indexed: 4, dirty: 0 }),
            syntax_error_files: Vec::new(),
        },
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };

    let rendered = render(&report);

    assert!(
        rendered.contains("semantic pass:   never completed - run `g-mesh reindex` to repair it"),
        "an interrupted semantic pass must be surfaced explicitly, not silently folded into \
         a healthy-looking report:\n{rendered}"
    );
}

/// A language whose last semantic pass failed is named with its recorded
/// reason, read from the index itself, and the generic "never completed"
/// advice is left out for it.
#[test]
fn a_recorded_semantic_pass_failure_is_shown_with_its_reason_instead_of_the_generic_advice() {
    let fixture = Fixture::new(&[("src/a.ts", "export const a = 1;\n")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "src/a.ts", false);
    schema::record_language_bulk_indexed(&conn, "typescript", None).unwrap();
    schema::record_bulk_index(&conn).unwrap();
    schema::record_language_semantic_pass_failure(
        &conn,
        "typescript",
        "the plugin reported an incomplete whole-project semantic pass: the language server exited during the pass",
    )
    .unwrap();

    let index = fixture.status();
    assert_eq!(index.semantic_pass_owed, vec!["typescript".to_string()]);
    let rendered = render(&Report {
        mode: Mode::Full,
        project_root: fixture.root().to_path_buf(),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::NotRunning,
        build: BuildState::NotRunning,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index,
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    });

    assert!(
        rendered.contains(
            "  semantic pass:   typescript failed - the plugin reported an incomplete whole-project semantic \
             pass: the language server exited during the pass\n"
        ),
        "{rendered}"
    );
    assert!(!rendered.contains("never completed"), "{rendered}");
}

/// The advice stays for an owed language with no recorded failure, beside
/// the line for one that has one.
#[test]
fn the_generic_advice_stays_for_an_owed_language_with_no_recorded_failure() {
    let lines = semantic_pass_lines(
        false,
        &["python".to_string(), "rust".to_string()],
        &[("python".to_string(), "the server exited".to_string())],
        &[],
        None,
    );
    assert_eq!(
        lines,
        vec![
            "  semantic pass:   never completed - run `g-mesh reindex` to repair it".to_string(),
            "  semantic pass:   python failed - the server exited".to_string(),
        ]
    );
}

fn leftover(language: &str, residual_files: Option<usize>, never_answered: usize) -> SemanticLeftover {
    SemanticLeftover { language: language.to_string(), residual_files, never_answered }
}

/// A residual language is explained by its own line - how many files its
/// next start asks, or the running daemon while one works - so it carries no
/// "never completed" advice.
#[test]
fn a_residual_language_names_the_files_left_instead_of_the_generic_advice() {
    let owed = ["python".to_string()];
    let leftovers = [leftover("python", Some(2), 0)];

    assert_eq!(
        semantic_pass_lines(false, &owed, &[], &leftovers, None),
        vec!["  semantic pass:   python incomplete - 2 file(s) left, the next daemon start asks only those"
            .to_string()]
    );
    assert_eq!(
        semantic_pass_lines(false, &owed, &[], &leftovers, Some("running - python (0/1 languages done)")),
        vec![
            "  semantic pass:   running - python (0/1 languages done)".to_string(),
            "  semantic pass:   python incomplete - 2 file(s) left, the running daemon asks only those"
                .to_string(),
        ]
    );
}

/// Another owed language with nothing to explain it still gets the advice
/// beside a residual one.
#[test]
fn the_generic_advice_stays_beside_a_residual_language_for_an_unexplained_one() {
    let lines = semantic_pass_lines(
        false,
        &["python".to_string(), "rust".to_string()],
        &[],
        &[leftover("python", Some(1), 0)],
        None,
    );
    assert_eq!(
        lines,
        vec![
            "  semantic pass:   never completed - run `g-mesh reindex` to repair it".to_string(),
            "  semantic pass:   python incomplete - 1 file(s) left, the next daemon start asks only those"
                .to_string(),
        ]
    );
}

/// Files given up are counted as never answered, also once the pass is
/// complete.
#[test]
fn never_answered_files_are_counted_also_when_the_pass_is_complete() {
    assert_eq!(
        semantic_pass_lines(true, &[], &[], &[leftover("rust", None, 3)], None),
        vec![
            "  semantic pass:   complete".to_string(),
            "  semantic pass:   rust: 3 file(s) never answered - asked again when they change".to_string(),
        ]
    );
}

/// `index_status` reads the leftovers from the index, for semantic-pass
/// capable languages only, and `render` prints them.
#[test]
fn the_index_status_reads_and_renders_the_semantic_leftovers() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);
    // The semantic-pass lines are rendered only once a walk has landed.
    schema::record_language_bulk_indexed(&conn, "typescript", None).unwrap();
    schema::record_bulk_index(&conn).unwrap();
    schema::record_language_semantic_residual(&conn, "typescript", &["a.ts".to_string()], "cold").unwrap();
    conn.execute_batch(
        "INSERT INTO semantic_gap_files (language, filePath)
             VALUES ('typescript', 'b.ts'), ('no-such-language', 'x.none');",
    )
    .unwrap();

    let status = fixture.status();

    assert_eq!(status.semantic_leftovers, vec![leftover("typescript", Some(1), 1)]);
    let rendered = render(&report_with(status));
    assert!(
        rendered.contains(
            "  semantic pass:   typescript incomplete - 1 file(s) left, the next daemon start asks only those\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains(
            "  semantic pass:   typescript: 1 file(s) never answered - asked again when they change\n"
        ),
        "{rendered}"
    );
}

/// A pass that was not run because its plugin was asleep is still owed, not
/// failed: status says it is pending and why.
#[test]
fn a_pass_deferred_by_a_sleeping_plugin_reads_as_pending_not_failed() {
    let lines = semantic_pass_lines(
        false,
        &["python".to_string()],
        &[("python".to_string(), crate::daemon::semantic::NOT_RUN_REASON.to_string())],
        &[],
        None,
    );
    assert_eq!(
        lines,
        vec!["  semantic pass:   python pending - its plugin was asleep or memory-suspended; \
             the next daemon start or `g-mesh reindex` asks again"
            .to_string(),]
    );
}

/// While a live daemon works, a deferred pass carries no repair advice: the
/// running daemon is the one that asks again.
#[test]
fn a_deferred_pass_carries_no_reindex_advice_while_a_daemon_works() {
    let lines = semantic_pass_lines(
        false,
        &["python".to_string()],
        &[("python".to_string(), crate::daemon::semantic::NOT_RUN_REASON.to_string())],
        &[],
        Some("running - go (0/2 languages done)"),
    );
    assert_eq!(
        lines,
        vec![
            "  semantic pass:   running - go (0/2 languages done)".to_string(),
            "  semantic pass:   python pending - its plugin was asleep or memory-suspended; \
             the running daemon asks again"
                .to_string(),
        ]
    );
}

/// Task 108: a daemon mid-cold-start-walk (task 105 already made it
/// reachable and answering, not merely running) must not be reported next
/// to a line implying nothing is happening or that a restart is owed - the
/// walk already in progress is exactly what would do the work a "cold
/// start still owed" reading would suggest is missing.
#[test]
fn a_daemon_mid_cold_start_walk_reports_the_walk_in_progress_not_a_cold_start_owed() {
    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::Running { pid: 4242 },
        build: BuildState::Current,
        plugins: vec![PluginReport {
            language: "typescript".to_string(),
            state: PluginState::Active { pid: 4243 },
        }],
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed: false,
            semantic_pass_completed: false,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 4, indexed: 1, dirty: 3 }),
            syntax_error_files: Vec::new(),
        },
        phase: Some("walking".to_string()),
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };

    let rendered = render(&report);

    assert!(rendered.contains("running (pid 4242)"), "{rendered}");
    assert!(rendered.contains("building now"), "{rendered}");
    assert!(
        !rendered.contains("cold start is still owed"),
        "a live daemon is already doing the walk this line would suggest is missing:\n{rendered}"
    );
    assert!(
        rendered.contains("3 awaiting the walk already in progress"),
        "the dirty count must not read as work nobody is doing:\n{rendered}"
    );
}

/// A minimal fixture for the GM-395 slice 2b tests below, which only vary
/// `phase` and `bulk_indexed` - everything else about a live, unwalked
/// project is incidental to what they check.
fn phase_fixture(bulk_indexed: bool, phase: Option<&str>) -> Report {
    Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::Running { pid: 4242 },
        build: BuildState::Current,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed,
            semantic_pass_completed: false,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 4, indexed: if bulk_indexed { 4 } else { 0 }, dirty: 4 }),
            syntax_error_files: Vec::new(),
        },
        phase: phase.map(str::to_string),
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    }
}

/// D13 in `docs/architecture/lazy-indexing.md`: an idle daemon that owns
/// its project but has never been asked to walk it (GM-395's lazy
/// activation) must read as "not indexed yet", not as the pre-GM-395
/// "cold start still owed" - that line implied nothing was happening
/// about it, which a live daemon waiting for the first tool call is not.
#[test]
fn unindexed_phase_reports_not_indexed_yet_rather_than_cold_start_owed() {
    let rendered = render(&phase_fixture(false, Some("unindexed")));
    assert!(
        rendered.contains("index:           not indexed yet - builds on the first tool call"),
        "{rendered}"
    );
    assert!(!rendered.contains("cold start is still owed"), "{rendered}");
    assert!(!rendered.contains("building now"), "an unindexed project is idle, not building:\n{rendered}");
}

/// Every phase, and each no-phase state, prints its own `index:` line.
#[test]
fn every_phase_prints_an_accurate_index_line() {
    let cases = [
        (true, Some("unindexed"), "not indexed yet - builds on the first tool call"),
        (false, Some("walking"), "building now"),
        (true, Some("structural"), "structural index ready; embedding pass not started yet"),
        (true, Some("embedding"), "structural index ready; embeddings being computed"),
        (true, Some("ready"), "ready - every tool answers"),
        (false, Some("failed"), "last build failed - see daemon log; retried on the next tool call"),
        (true, None, "built"),
        (false, None, "building now - first walk in progress, nothing to restart"),
    ];
    for (bulk_indexed, phase, expected) in cases {
        let rendered = render(&phase_fixture(bulk_indexed, phase));
        assert!(
            rendered.contains(&format!("  index:           {expected}\n")),
            "phase {phase:?}:\n{rendered}"
        );
    }
}

/// A snapshot as the live daemon of [`phase_fixture`] (pid 4242) wrote it.
fn live_snapshot(phase: &str) -> ProgressSnapshot {
    ProgressSnapshot { pid: 4242, phase: phase.to_string(), ..ProgressSnapshot::default() }
}

#[test]
fn a_live_walk_shows_languages_done_and_nodes_so_far_with_an_overall_estimate() {
    let mut report = phase_fixture(false, Some("walking"));
    let mut progress = live_snapshot("walking");
    progress.walk = WalkProgress {
        languages_done: 1,
        languages_total: 4,
        current_language: Some("rust".to_string()),
        items: 48_210,
    };
    report.progress = Some(progress);

    let rendered = render(&report);

    assert!(
        rendered.contains(
            "  index:           building now - walking rust (1/4 languages done), 48,210 nodes and edges so far\n"
        ),
        "{rendered}"
    );
    assert!(rendered.contains("  overall:         ~10% (estimate:"), "{rendered}");
}

#[test]
fn a_running_semantic_pass_is_named_per_language_instead_of_the_repair_advice() {
    let mut report = phase_fixture(true, Some("structural"));
    report.index.semantic_pass_owed = vec!["python".to_string(), "typescript".to_string()];
    let mut progress = live_snapshot("structural");
    progress.semantic = SemanticProgress {
        languages_done: 1,
        languages_total: 2,
        current_language: Some("typescript".to_string()),
    };
    report.progress = Some(progress);

    let rendered = render(&report);

    assert!(
        rendered.contains(
            "  index:           structural index ready; semantic pass running - typescript (1/2 languages done)\n"
        ),
        "{rendered}"
    );
    assert!(
        rendered.contains("  semantic pass:   running - typescript (1/2 languages done)\n"),
        "{rendered}"
    );
    assert!(rendered.contains("  overall:         ~50% (estimate:"), "{rendered}");
    assert!(!rendered.contains("g-mesh reindex"), "{rendered}");
}

/// While a live daemon is still working through the index, the owed pass is
/// its job, so no repair is advised; once it is done (or gone) the advice is
/// back.
#[test]
fn the_repair_advice_is_shown_only_when_no_live_daemon_is_working() {
    let advice = "run `g-mesh reindex` to repair it";
    for phase in ["unindexed", "walking", "structural", "embedding"] {
        let mut report = phase_fixture(true, Some(phase));
        report.index.semantic_pass_owed = vec!["typescript".to_string()];
        let rendered = render(&report);
        assert!(!rendered.contains(advice), "phase {phase:?}:\n{rendered}");
        assert!(
            rendered.contains("  semantic pass:   not completed yet - the running daemon is still indexing"),
            "phase {phase:?}:\n{rendered}"
        );
    }
    for (core, phase) in [
        (CoreState::Running { pid: 4242 }, Some("ready")),
        (CoreState::Running { pid: 4242 }, Some("failed")),
        (CoreState::NotRunning, Some("embedding")),
        (CoreState::NotRunning, None),
    ] {
        let mut report = phase_fixture(true, phase);
        report.core = core;
        report.index.semantic_pass_owed = vec!["typescript".to_string()];
        let rendered = render(&report);
        assert!(rendered.contains(advice), "{core:?} {phase:?}:\n{rendered}");
    }
}

/// The percentage is computed from the counters the daemon itself wrote to
/// its progress file, read back the way `collect` reads them.
#[test]
fn embedding_progress_shows_the_daemons_own_done_and_total_as_a_percentage() {
    let dir = tempfile::tempdir().unwrap();
    let indexing = crate::indexing_status::IndexingStatus::structural();
    indexing.attach_progress_file_every(StateDir::at(dir.path()).progress_file(), Duration::ZERO);
    indexing.set_phase(crate::indexing_status::Phase::Embedding);
    indexing.set_embed_total(1_200);
    indexing.add_embed_done(300);

    let mut report = phase_fixture(true, Some("embedding"));
    report.core = CoreState::Running { pid: std::process::id() };
    report.progress = crate::indexing_status::read_progress(&StateDir::at(dir.path()));
    let rendered = render(&report);

    assert_eq!(indexing.embed_progress(), (300, 1_200));
    assert!(
        rendered.contains(
            "  index:           structural index ready; embeddings being computed - 300/1,200 (25.0%)\n"
        ),
        "{rendered}"
    );
    assert!(rendered.contains("  overall:         ~70% (estimate:"), "{rendered}");
}

/// A progress file whose writer is not the daemon serving the project now -
/// no daemon at all, or a different pid - is not shown as live progress.
#[test]
fn a_progress_file_left_by_a_dead_daemon_is_not_rendered_as_live() {
    let mut stale = live_snapshot("embedding");
    stale.embeddings = EmbedProgress { done: 50, total: 200 };

    let mut no_daemon = phase_fixture(true, Some("embedding"));
    no_daemon.core = CoreState::NotRunning;
    no_daemon.progress = Some(stale.clone());
    let rendered = render(&no_daemon);
    assert!(!rendered.contains("50/200"), "{rendered}");
    assert!(!rendered.contains("embeddings being computed"), "{rendered}");
    assert!(!rendered.contains("overall:"), "{rendered}");
    assert!(
        rendered.contains("  index:           built - no daemon is serving it right now\n"),
        "{rendered}"
    );

    let mut other_daemon = phase_fixture(true, Some("embedding"));
    other_daemon.core = CoreState::Running { pid: 5151 };
    other_daemon.progress = Some(stale);
    let rendered = render(&other_daemon);
    assert!(!rendered.contains("50/200"), "{rendered}");
    assert!(!rendered.contains("overall:"), "{rendered}");
    assert!(
        rendered.contains("  index:           structural index ready; embeddings being computed\n"),
        "{rendered}"
    );
}

#[test]
fn a_dead_project_renders_as_such_without_pretending_to_know_pids() {
    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::NotRunning,
        build: BuildState::NotRunning,
        plugins: vec![PluginReport {
            language: "typescript".to_string(),
            state: PluginState::Orphaned { pid: 99 },
        }],
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed: false,
            semantic_pass_completed: false,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 2, indexed: 0, dirty: 2 }),
            syntax_error_files: Vec::new(),
        },
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };

    let rendered = render(&report);

    assert!(rendered.contains("daemon core:     not running"), "{rendered}");
    assert!(
        !rendered.contains("daemon build:"),
        "a project with no daemon has no build to report on:\n{rendered}"
    );
    assert!(rendered.contains("orphaned (pid 99)"), "{rendered}");
    assert!(rendered.contains("never recorded"), "{rendered}");
    assert!(rendered.contains("never fully walked"), "{rendered}");
    assert!(rendered.contains("syntax errors:   none"), "{rendered}");
}

/// A pid file naming a live process under a live core reads as active;
/// under no core at all it reads as orphaned - `classify_plugin` only
/// ever runs on a pid `plugin_reports` has already confirmed is alive, so
/// there is no "nothing recorded" case left for it to classify (see
/// [`PluginState`]'s doc comment for where that case went).
#[test]
fn a_live_pid_reads_as_active_under_a_core_and_orphaned_without_one() {
    assert_eq!(classify_plugin(7, CoreState::Running { pid: 1 }), PluginState::Active { pid: 7 });
    assert_eq!(
        classify_plugin(7, CoreState::NotAccepting { pid: 1 }),
        PluginState::Active { pid: 7 },
        "a core that is up but not yet accepting connections still counts as serving it"
    );
    assert_eq!(classify_plugin(7, CoreState::NotRunning), PluginState::Orphaned { pid: 7 });

    let described = describe_plugin(PluginState::Orphaned { pid: 7 });
    assert!(described.contains("orphaned"), "{described}");
    assert!(described.contains("g-mesh stop"), "{described}");
}

/// [`plugin_reports`]'s own acceptance criterion: one entry per
/// `plugin-<language>.pid` file actually present, sorted, a dead pid file
/// dropped rather than reported, and a project with none at all reads as
/// an empty list rather than an error - `status` must never panic or fail
/// just because no language has ever been touched yet.
#[test]
fn plugin_reports_lists_one_entry_per_live_pid_file_sorted_by_language() {
    let state = tempfile::tempdir().unwrap();
    let live = std::process::id();
    fs::write(state.path().join("plugin-typescript.pid"), live.to_string()).unwrap();
    fs::write(state.path().join("plugin-python.pid"), live.to_string()).unwrap();
    // A pid nothing alive holds - large, and vanishingly unlikely to
    // collide with a real process on the machine running this test.
    fs::write(state.path().join("plugin-go.pid"), "999999999").unwrap();

    let reports = plugin_reports(state.path(), CoreState::Running { pid: 1 });

    assert_eq!(
        reports,
        vec![
            PluginReport { language: "python".to_string(), state: PluginState::Active { pid: live } },
            PluginReport { language: "typescript".to_string(), state: PluginState::Active { pid: live } },
        ],
        "sorted by language, and the dead go.pid dropped rather than reported: {reports:?}"
    );
}

/// A project nothing has ever spawned a plugin for (or one where every
/// language has since gone idle - the registry removes a language's pid
/// file on every sleep, same as before) renders one summary line, not a
/// per-language guess this command cannot actually back up.
#[test]
fn a_report_with_no_plugin_pid_files_renders_a_summary_line() {
    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::Running { pid: 4242 },
        build: BuildState::Current,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed: true,
            semantic_pass_completed: true,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 0, indexed: 0, dirty: 0 }),
            syntax_error_files: Vec::new(),
        },
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };

    let rendered = render(&report);

    assert!(rendered.contains("none active"), "{rendered}");
    assert!(
        !rendered.contains("plugin ("),
        "no per-language line may be printed when nothing has a pid file:\n{rendered}"
    );
}

/// The whole point of the line: a daemon left behind by an upgrade
/// answers everything else in this report perfectly well, so this is the
/// only place the report can say something is wrong at all.
#[test]
fn a_daemon_left_behind_by_an_upgrade_is_called_out_with_what_to_do_about_it() {
    for (state, expected) in [
        (BuildState::Outdated, "older than this g-mesh"),
        (BuildState::PluginChanged, "holding a plugin that has been rebuilt"),
        (BuildState::Unknown, "published no build stamp"),
    ] {
        let described = describe_build(state).expect("a running daemon always reports a build");
        assert!(described.contains(expected), "{state:?} rendered as {described}");
        assert!(described.contains("g-mesh stop"), "{state:?} must say what to do: {described}");
    }
}

/// A plugin-only rebuild must not be reported as an old core binary: the
/// binary is the one the person asking has just built, and being told
/// otherwise sends them to look at the wrong half of the pipeline.
#[test]
fn a_daemon_holding_a_rebuilt_plugin_is_named_as_that_and_not_as_an_old_binary() {
    let state = tempfile::tempdir().unwrap();
    let mut incumbent = build_stamp::of_running_process().unwrap();
    incumbent.plugin = format!("{}-before", incumbent.plugin);
    build_stamp::write(&StateDir::at(state.path()).build_stamp_file(), &incumbent).unwrap();

    assert_eq!(build_state(CoreState::Running { pid: 1 }, state.path()), BuildState::PluginChanged);
    let described = describe_build(BuildState::PluginChanged).unwrap();
    assert!(!described.contains("older than this g-mesh"), "{described}");
}

#[test]
fn a_daemon_that_published_this_builds_stamp_reads_as_current() {
    let state = tempfile::tempdir().unwrap();
    let ours = build_stamp::of_running_process().unwrap();
    build_stamp::write(&StateDir::at(state.path()).build_stamp_file(), &ours).unwrap();

    assert_eq!(build_state(CoreState::Running { pid: 1 }, state.path()), BuildState::Current);
    // Still comparable for a daemon that is up but not answering on its
    // socket: the stamp is published before the bind, not after.
    assert_eq!(build_state(CoreState::NotAccepting { pid: 1 }, state.path()), BuildState::Current);
}

#[test]
fn a_daemon_that_published_an_older_builds_stamp_reads_as_outdated() {
    let state = tempfile::tempdir().unwrap();
    let mut older = build_stamp::of_running_process().unwrap();
    older.exe_mtime_millis -= 24 * 60 * 60 * 1000;
    build_stamp::write(&StateDir::at(state.path()).build_stamp_file(), &older).unwrap();

    assert_eq!(build_state(CoreState::Running { pid: 1 }, state.path()), BuildState::Outdated);
}

/// The state every daemon in the wild is in the first time a build
/// carrying this check meets it.
#[test]
fn a_daemon_that_published_no_stamp_at_all_reads_as_uncomparable() {
    let state = tempfile::tempdir().unwrap();

    assert_eq!(build_state(CoreState::Running { pid: 1 }, state.path()), BuildState::Unknown);
    assert_eq!(build_state(CoreState::NotRunning, state.path()), BuildState::NotRunning);
}

#[test]
fn idle_durations_read_the_way_a_human_would_say_them() {
    assert_eq!(humanize(Duration::from_secs(3)), "just now");
    assert_eq!(humanize(Duration::from_secs(60)), "1 minute ago");
    assert_eq!(humanize(Duration::from_secs(45 * 60)), "45 minutes ago");
    assert_eq!(humanize(Duration::from_secs(2 * 60 * 60)), "2 hours ago");
    assert_eq!(humanize(Duration::from_secs(90 * 24 * 60 * 60)), "90 days ago");
}

/// Task GM-274's status acceptance criterion, exercised end to end
/// through the real production write path rather than a hand-written
/// marker: a real `PluginSupervisor` (over the same memory-hungry fixture
/// `daemon::lifecycle`'s own acceptance test uses) whose process tree is
/// found over an artificially low `memoryLimitMb` writes a real
/// `plugin-<language>.suspended` marker into this project's *actual*
/// state directory (`storage::connection::project_dir`, not an arbitrary
/// tempdir - the same one `collect` resolves for any project), and
/// `status::collect`/`render` - a *separate* process's-worth of code from
/// the daemon that wrote it, reading only off disk - reports it.
///
/// # GM-390: reached through the injected sampler, not the real one
///
/// This used to call `check_memory_limit()`, the real, OS-backed sampler -
/// and so, exactly like `daemon::lifecycle`'s own acceptance test
/// before GM-340 fixed it there, depended on `sysinfo` reporting this
/// fixture's 200MB buffer as over `memoryLimitMb` on *two* consecutive
/// whole-system scans. Seen failing on x86_64-apple-darwin: a first scan
/// read 230MB (over the 100MB limit), the confirming one 30MB - roughly a
/// bare Node process's idle RSS, i.e. the confirming scan did not see the
/// held buffer at all. `daemon::memory`'s own doc comment says why a
/// whole-tree snapshot can move like that between two calls milliseconds
/// apart with nothing about the fixture having changed: a shared runner
/// under other concurrent tests' process churn, or swap pressure, is
/// enough - `process_tree_sample`'s doc comment measured falls of
/// 170-200MB between two such snapshots taken a few milliseconds apart on
/// this repository's own `cargo test --workspace`, under real load.
///
/// What this test is judged on is not "can two real samples confirm each
/// other" - that guard's own decision logic (an unconfirmed reading
/// leaves the plugin running; a confirmed one suspends it; an under-limit
/// reading costs one sample) already has deterministic, seam-driven
/// coverage in `daemon::lifecycle`'s
/// `an_unconfirmed_over_limit_sample_leaves_the_plugin_running` and
/// `a_confirmed_over_limit_sample_suspends_the_language`. This test's own
/// subject is narrower and different: that once a suspension *has*
/// happened, through the real production write path, a status read in a
/// separate process finds it on disk. So the two readings are scripted
/// (both comfortably over the limit, confirming each other every time)
/// rather than left to a real sampler that has already been shown to
/// disagree with itself between calls on a busy machine - deterministic
/// input to the same real write path, not a weaker test.
#[test]
fn a_daemon_suspended_language_is_reported_by_a_separate_status_read() {
    use crate::daemon::plugin_host::PluginSupervisor;
    use crate::embedding::EmbeddingPipeline;
    use crate::plugin_manifest::read_manifest;
    use crate::test_plugin;
    use std::sync::Arc;

    let project = tempfile::tempdir().unwrap();
    let plugins = tempfile::tempdir().unwrap();
    let plugin_dir = test_plugin::install_memory_hungry(plugins.path(), "heavy", &[".heavy-src"]);
    let manifest = read_manifest(&plugin_dir).expect("the fixture manifest must parse");

    let state_dir = project_dir(project.path()).expect("failed to resolve the state directory");
    std::fs::create_dir_all(&state_dir).unwrap();
    let pid_file = state_dir.join("plugin-heavy.pid");

    let supervisor = PluginSupervisor::start(
        project.path(),
        manifest,
        pid_file,
        None,
        Some(100),
        Arc::new(EmbeddingPipeline::disabled()),
    )
    .expect("the fixture plugin must start");

    // The write path this task adds - not a hand-written marker file.
    // GM-390: through the injected sampler (see this test's own doc
    // comment on `check_memory_limit_sampled_by` vs `check_memory_limit`)
    // - two scripted readings, both over the 100MB limit and confirming
    // each other, so the real production write path below still runs off
    // a genuine over-limit-then-confirmed decision, just not off two
    // readings a real, shared-machine sampler can disagree with itself
    // about.
    supervisor.check_memory_limit_sampled_by(|_pid| Some(230));
    assert!(supervisor.is_semantic_suspended(), "the fixture must actually have suspended");

    let report =
        collect(project.path(), Mode::Light).expect("status must still collect over a suspended project");
    assert_eq!(report.suspended_languages.len(), 1, "{:?}", report.suspended_languages);
    assert_eq!(report.suspended_languages[0].language, "heavy");
    assert!(
        report.suspended_languages[0].reason.contains("memoryLimitMb"),
        "{:?}",
        report.suspended_languages[0]
    );

    let rendered = render(&report);
    assert!(rendered.contains("semantic (heavy): suspended"), "{rendered}");
    assert!(rendered.contains("memoryLimitMb"), "{rendered}");

    supervisor.sleep_now("test cleanup");
}

/// The other half: a project nothing ever suspended reports no suspended
/// languages at all, and `render` prints no `semantic (...)` line - the
/// ordinary, overwhelmingly common case must not grow a line nobody asked
/// for.
#[test]
fn a_project_with_no_suspension_marker_reports_none() {
    let state = tempfile::tempdir().unwrap();
    assert_eq!(suspended_language_reports(state.path()), Vec::new());

    let report = Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::NotRunning,
        build: BuildState::NotRunning,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index: IndexStatus {
            bulk_indexed: false,
            semantic_pass_completed: false,
            semantic_pass_owed: Vec::new(),
            semantic_pass_failures: Vec::new(),
            pending_reindex: Vec::new(),
            semantic_pending: Vec::new(),
            semantic_stale: Vec::new(),
            semantic_leftovers: Vec::new(),
            coverage: Some(Coverage { discovered: 0, indexed: 0, dirty: 0 }),
            syntax_error_files: Vec::new(),
        },
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    };
    let rendered = render(&report);
    assert!(!rendered.contains("semantic ("), "{rendered}");
}

/// A report around `index`, with no daemon running.
/// A languages section with nothing recorded, for fixtures about other lines.
fn no_languages() -> LanguagesReport {
    LanguagesReport {
        section: LanguageSection::NoIndex,
        installed: Ok(BTreeMap::new()),
        retries: BTreeMap::new(),
    }
}

fn report_with(index: IndexStatus) -> Report {
    Report {
        mode: Mode::Full,
        project_root: PathBuf::from("/tmp/project"),
        project_id: "a1b2c3d4e5f6a7b8".to_string(),
        state_dir: PathBuf::from("/home/u/.g-mesh/projects/a1b2c3d4e5f6a7b8"),
        core: CoreState::NotRunning,
        build: BuildState::NotRunning,
        plugins: Vec::new(),
        suspended_languages: Vec::new(),
        last_used: None,
        index,
        phase: None,
        front: None,
        progress: None,
        languages: no_languages(),
        embedding_model: None,
        rerank_model: RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: None,
            state: RerankModelState::Present,
        },
        servers: None,
    }
}

/// A language pending after a workspace reindex is named with its file
/// count until its pass completes. Control: drop the `semantic pending:`
/// loop from `render` -> not named.
#[test]
fn a_pending_semantic_pass_is_named_with_its_file_count_until_it_completes() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);
    conn.execute_batch(
        "INSERT INTO semantic_pending (language, since) VALUES ('typescript', '2026-09-26T10:14:03Z');
         INSERT INTO semantic_pending_files (language, filePath) VALUES ('typescript', 'a.ts'), ('typescript', 'b.ts');",
    )
    .unwrap();

    let status = fixture.status();
    assert_eq!(
        status.semantic_pending,
        vec![("typescript".to_string(), "2026-09-26T10:14:03Z".to_string(), 2)]
    );
    let rendered = render(&report_with(status));
    assert!(
        rendered.contains(
            "semantic pending: typescript since 2026-09-26T10:14:03Z - 2 file(s) changed by the reindex have \
             structural edges until its pass finishes; the next daemon start runs it"
        ),
        "{rendered}"
    );

    schema::record_language_semantic_pass(&conn, "typescript").unwrap();
    let rendered = render(&report_with(fixture.status()));
    assert!(!rendered.contains("semantic pending"), "{rendered}");
}

/// A language whose pass after a workspace reindex failed or did not run is
/// no longer pending, but its changed files are named as stale, one line per
/// language, until a pass completes. Control: drop the `semantic stale:`
/// loop from `render` -> not named.
#[test]
fn files_no_pass_rechecked_after_a_reindex_are_named_stale_until_a_pass_completes() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);
    conn.execute_batch(
        "INSERT INTO semantic_pending (language, since) VALUES ('typescript', '2026-09-26T10:14:03Z');
         INSERT INTO semantic_pending_files (language, filePath) VALUES ('typescript', 'a.ts'), ('typescript', 'b.ts');",
    )
    .unwrap();
    schema::record_language_semantic_pass_failure(&conn, "typescript", "not run").unwrap();

    let status = fixture.status();
    assert!(status.semantic_pending.is_empty(), "{:?}", status.semantic_pending);
    assert_eq!(status.semantic_stale, vec![("typescript".to_string(), 2)]);
    let rendered = render(&report_with(status));
    assert!(!rendered.contains("semantic pending"), "{rendered}");
    assert_eq!(rendered.matches("stale since the last reindex").count(), 1, "{rendered}");
    assert!(rendered.contains("typescript: 2 file(s) stale since the last reindex"), "{rendered}");

    schema::record_language_semantic_pass(&conn, "typescript").unwrap();
    let status = fixture.status();
    assert!(status.semantic_stale.is_empty(), "{:?}", status.semantic_stale);
    let rendered = render(&report_with(status));
    assert!(!rendered.contains("stale since the last reindex"), "{rendered}");
}

// ---------------------------------------------------------------------
// GM-514: files reached through links (docs/architecture/
// gm-514-core-symlink-table.md, section 5)
// ---------------------------------------------------------------------

#[cfg(unix)]
fn link(fixture: &Fixture, relative: &str, target: &str) {
    let path = fixture.root().join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(target, path).unwrap();
}

#[cfg(unix)]
fn discovered(fixture: &Fixture) -> Vec<String> {
    let mut found: Vec<String> = discover_source_files(fixture.root(), &bundled_plugins())
        .unwrap()
        .into_iter()
        .map(|file| file.relative)
        .collect();
    found.sort();
    found
}

/// B4 + M5: a file reached only through `src/api -> ../gen` (`gen/`
/// gitignored) is discovered under the link's spelling, matches the index
/// row the plugin writes there, and is not dirty: its mtime is read through
/// the link, which is the target's, as the plugin's baseline records it.
///
/// Control: `.follow_links(false)` in `g_mesh_walk`'s walker
/// (walk/src/lib.rs) - discovered is 1, short by the alias.
#[cfg(unix)]
#[test]
fn an_alias_only_file_is_discovered_and_indexed_under_the_link_and_not_dirty() {
    let fixture = Fixture::new(&[
        (".gitignore", "gen/\n"),
        ("gen/a.ts", "export const a = 1;"),
        ("src/main.ts", "export const m = 1;"),
    ]);
    link(&fixture, "src/api", "../gen");
    let real_mtime = fixture.current_mtime("gen/a.ts");
    assert_eq!(fixture.current_mtime("src/api/a.ts"), real_mtime, "M5: read through the link");

    let conn = fixture.index();
    for path in ["src/main.ts", "src/api/a.ts"] {
        fixture.index_file(&conn, path, false);
    }
    fixture.record_baseline(&conn, "src/main.ts", fixture.current_mtime("src/main.ts"));
    // The plugin's baseline: `fs::metadata` through the spelling it indexed.
    fixture.record_baseline(&conn, "src/api/a.ts", real_mtime);
    schema::record_language_bulk_indexed(&conn, "typescript", None).unwrap();
    schema::record_bulk_index(&conn).unwrap();

    assert_eq!(discovered(&fixture), vec!["src/api/a.ts", "src/main.ts"]);
    let status = fixture.status();
    assert_eq!(status.coverage.unwrap().discovered, 2);
    assert_eq!(status.coverage.unwrap().indexed, 2);
    assert_eq!(status.coverage.unwrap().dirty, 0);
}

/// B5: a file reachable plainly and through a link (`app -> lib`, `app`
/// first in walk order) is counted once, under its plain spelling.
///
/// Control: skip the winner pass in `g_mesh_walk` (`LinkGuard::finish`
/// keeps every walked entry) - `app/x.ts` is counted too.
#[cfg(unix)]
#[test]
fn a_file_reachable_through_a_link_and_plainly_is_counted_once_under_its_plain_spelling() {
    let fixture = Fixture::new(&[("lib/x.ts", "export const x = 1;")]);
    link(&fixture, "app", "lib");

    assert_eq!(discovered(&fixture), vec!["lib/x.ts"]);
    assert_eq!(fixture.status().coverage.unwrap().discovered, 1);
}

/// B10: `src/dep -> ../node_modules/foo` (`node_modules/` gitignored): the
/// TypeScript file under it is not TypeScript's (its real spelling is under
/// TypeScript's `exclude_dirs`), while a Rust file there, which Rust does
/// not exclude, is discovered under the link - so the walk did follow it.
///
/// Control: drop the `real_path` arm in
/// `DiscoveredPlugins::indexing_language` - `src/dep/x.ts` is discovered.
#[cfg(unix)]
#[test]
fn a_file_under_a_link_into_a_languages_excluded_dir_is_not_that_languages() {
    let fixture = Fixture::new(&[
        (".gitignore", "node_modules/\n"),
        ("node_modules/foo/x.ts", "export const x = 1;"),
        ("node_modules/foo/lib.rs", "pub fn f() {}"),
        ("src/main.ts", "export const m = 1;"),
    ]);
    link(&fixture, "src/dep", "../node_modules/foo");

    assert_eq!(discovered(&fixture), vec!["src/dep/lib.rs", "src/main.ts"]);
}

// ---------------------------------------------------------------------
// Light and full status, the languages block, `--json`
// (docs/architecture/gm-500-status-language-outcomes.md)
// ---------------------------------------------------------------------

/// A report with nothing indexed and `languages` as given.
fn languages_report(section: LanguageSection, installed: &[(&str, &str)]) -> Report {
    let mut report = report_with(Fixture::new(&[]).status());
    report.mode = Mode::Light;
    report.index.coverage = None;
    report.languages = LanguagesReport {
        section,
        installed: Ok(installed.iter().map(|(l, v)| (l.to_string(), v.to_string())).collect()),
        retries: BTreeMap::new(),
    };
    report
}

fn languages_json(report: &Report) -> serde_json::Value {
    json::to_json(report)["languages"].clone()
}

/// Light mode does not walk the project: on the same project and index,
/// `Full` counts the files on disk and `Light` leaves coverage unknown.
/// Control: `index_status`'s `Mode::Light` arm walks (`Some(discover_source_files(..)?)`)
/// -> light coverage is `Some`.
#[test]
fn light_mode_leaves_coverage_unchecked_where_full_walks_the_project() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;"), ("b.ts", "export const b = 2;")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);

    let full = index_status(fixture.root(), &fixture.db_path(), &bundled_plugins(), Mode::Full).unwrap();
    assert_eq!(full.coverage, Some(Coverage { discovered: 2, indexed: 1, dirty: 1 }));

    let light = index_status(fixture.root(), &fixture.db_path(), &bundled_plugins(), Mode::Light).unwrap();
    assert_eq!(light.coverage, None, "light mode must not walk the project");
    assert_eq!(IndexStatus { coverage: full.coverage, ..light }, full, "everything else is the same read");

    // The same with no index at all: full owes every file, light says nothing.
    let unindexed = Fixture::new(&[("a.ts", "export const a = 1;")]);
    let light =
        index_status(unindexed.root(), &unindexed.db_path(), &bundled_plugins(), Mode::Light).unwrap();
    assert_eq!(light.coverage, None);
}

/// Light renders `not checked` in place of the coverage and dirty lines, and
/// its JSON has `coverage: null` beside `mode: "light"`; full renders both
/// lines and the counts. Control: delete the `None` arm's `writeln` in
/// `render` -> no `not checked` line; map `"coverage"` to `Value::Null`
/// unconditionally in `json::index` -> the full JSON has no counts.
#[test]
fn light_and_full_render_and_encode_coverage_differently() {
    let light = languages_report(LanguageSection::NoIndex, &[]);
    let rendered = render(&light);
    assert!(rendered.contains("  index coverage:  not checked - `g-mesh status --full`"), "{rendered}");
    assert!(!rendered.contains("dirty files:"), "{rendered}");
    let encoded = json::to_json(&light);
    assert_eq!(encoded["mode"], "light");
    assert_eq!(encoded["formatVersion"], json::FORMAT_VERSION);
    assert!(encoded["index"]["coverage"].is_null(), "{encoded}");

    let mut full = light;
    full.mode = Mode::Full;
    full.index.coverage = Some(Coverage { discovered: 4, indexed: 3, dirty: 2 });
    let rendered = render(&full);
    assert!(rendered.contains("  index coverage:  75.0% (3/4 source files)"), "{rendered}");
    assert!(rendered.contains("dirty files:"), "{rendered}");
    assert!(!rendered.contains("not checked"), "{rendered}");
    let encoded = json::to_json(&full);
    assert_eq!(encoded["mode"], "full");
    assert_eq!(
        encoded["index"]["coverage"],
        serde_json::json!({ "discovered": 4, "indexed": 3, "dirty": 2 })
    );
}

/// The JSON's top-level and `index` key sets are the contract `formatVersion`
/// versions. Control: rename any key in `json::to_json` -> this fails.
#[test]
fn the_json_report_has_exactly_the_documented_keys() {
    let encoded = json::to_json(&languages_report(LanguageSection::NoIndex, &[]));
    let keys = |value: &serde_json::Value| value.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        keys(&encoded),
        [
            "daemon",
            "formatVersion",
            "front",
            "index",
            "languageServers",
            "languages",
            "lastUsed",
            "mode",
            "plugins",
            "projectId",
            "projectRoot",
            "rerankModel",
            "stateDir",
            "suspended"
        ]
    );
    assert_eq!(
        keys(&encoded["index"]),
        ["bulkIndexed", "coverage", "phase", "progress", "semanticPass", "syntaxErrorFiles"]
    );
    assert_eq!(keys(&encoded["languages"]), ["outcomes", "pluginDiscoveryError", "state"]);
}

/// Every recorded outcome is one row, with the installed plugin's version or
/// its absence, and a plugin installed since the walk is a row of its own.
/// Controls: in `LanguagesReport::rows` set `plugin_version: None` -> no
/// `(plugin 1.2.0)`; delete the loop over `installed` -> no `typescript`
/// row; delete `describe_language_row`'s `if let Some(installed)` return ->
/// `go` reads as absent with an install command.
#[test]
fn recorded_outcomes_render_with_the_installed_plugin_beside_each() {
    let report = languages_report(
        LanguageSection::Recorded(vec![
            ("go".to_string(), LanguageOutcome::PluginAbsent { files: Some(3) }),
            ("java".to_string(), LanguageOutcome::PluginAbsent { files: None }),
            (
                "python".to_string(),
                LanguageOutcome::Failed { error: "spawn failed\n  no such file".to_string() },
            ),
            ("rust".to_string(), LanguageOutcome::Indexed { files: 1 }),
            ("zig".to_string(), LanguageOutcome::Indexed { files: 12 }),
        ]),
        &[("rust", "1.2.0"), ("typescript", "0.9.0"), ("java", "2.0.0")],
    );

    assert_eq!(
        language_lines(&report.languages),
        [
            "  languages:       5 recorded by the last walk".to_string(),
            "    go:            plugin absent - 3 file(s) not indexed; install it with `g-mesh plugins install go`"
                .to_string(),
            "    java:          plugin absent at the last walk; 2.0.0 installed since - the next daemon start \
             re-walks"
                .to_string(),
            "    python:        failed (plugin no longer installed) - not in the index: spawn failed: no such file"
                .to_string(),
            "    rust:          indexed, 1 file (plugin 1.2.0)".to_string(),
            "    typescript:    installed 0.9.0 - not in the last walk".to_string(),
            "    zig:           indexed, 12 files (plugin no longer installed)".to_string(),
        ]
    );
    let rendered = render(&report);
    let languages = rendered.find("  languages:").expect("a languages block");
    let syntax = rendered.find("  syntax errors:").expect("a syntax errors line");
    assert!(languages < syntax, "the languages block precedes syntax errors: {rendered}");

    let encoded = languages_json(&report);
    assert_eq!(encoded["state"], "recorded");
    assert!(encoded["pluginDiscoveryError"].is_null());
    assert_eq!(
        encoded["outcomes"],
        serde_json::json!([
            { "language": "go", "outcome": "plugin_absent", "files": 3, "pluginVersion": null,
              "installCommand": "g-mesh plugins install go" },
            { "language": "java", "outcome": "plugin_absent", "files": null, "pluginVersion": "2.0.0",
              "installCommand": null },
            { "language": "python", "outcome": "failed", "pluginVersion": null,
              "error": "spawn failed: no such file", "causes": ["spawn failed", "no such file"] },
            { "language": "rust", "outcome": "indexed", "files": 1, "pluginVersion": "1.2.0" },
            { "language": "typescript", "outcome": "not_in_last_walk", "pluginVersion": "0.9.0" },
            { "language": "zig", "outcome": "indexed", "files": 12, "pluginVersion": null },
        ])
    );
}

/// The states with no rows say which kind of empty they are, in text and in
/// JSON, and list no rows even with plugins installed. Control: in
/// `language_lines`, print one header for every empty state -> the headers
/// no longer differ.
#[test]
fn each_state_without_rows_names_itself_in_text_and_json() {
    let cases = [
        (LanguageSection::NoIndex, "none recorded - no index yet", "no_index"),
        (
            LanguageSection::NoneRecorded,
            "none recorded - no walk has finished on this index; run `g-mesh reindex`",
            "none_recorded",
        ),
        (
            LanguageSection::WalkInProgress,
            "not recorded yet - the walk in progress records them when it finishes",
            "walk_in_progress",
        ),
        (
            LanguageSection::PredatesOutcomes { schema_version: Some("12".to_string()) },
            "not recorded - this index predates per-language outcomes (schema 12); the next daemon start \
             rebuilds it",
            "predates_outcomes",
        ),
    ];
    for (section, header, state) in cases {
        let report = languages_report(section, &[("rust", "1.2.0")]);
        assert_eq!(language_lines(&report.languages), [format!("  languages:       {header}")], "{state}");
        let encoded = languages_json(&report);
        assert_eq!(encoded["state"], state);
        assert_eq!(encoded["outcomes"], serde_json::json!([]), "{state}");
    }
    let predates = languages_json(&languages_report(
        LanguageSection::PredatesOutcomes { schema_version: Some("12".to_string()) },
        &[],
    ));
    assert_eq!(predates["schemaVersion"], "12");

    // A front prints no languages block at all.
    let front = languages_report(LanguageSection::Front, &[]);
    assert!(language_lines(&front.languages).is_empty());
    assert_eq!(languages_json(&front)["state"], "front");
}

/// A failed plugin discovery drops every version clause (nothing is known
/// about what is installed) and is named on its own line and in
/// `pluginDiscoveryError`.
#[test]
fn a_failed_plugin_discovery_is_named_and_drops_the_version_clauses() {
    let mut report = languages_report(
        LanguageSection::Recorded(vec![("rust".to_string(), LanguageOutcome::Indexed { files: 2 })]),
        &[],
    );
    report.languages.installed = Err("bad plugin.toml".to_string());

    assert_eq!(
        language_lines(&report.languages),
        [
            "  languages:       1 recorded by the last walk".to_string(),
            "    rust:          indexed, 2 files".to_string(),
            "  plugins:         discovery failed - bad plugin.toml".to_string(),
        ]
    );
    let encoded = languages_json(&report);
    assert_eq!(encoded["pluginDiscoveryError"], "bad plugin.toml");
    assert_eq!(encoded["outcomes"][0]["pluginVersion"], serde_json::Value::Null);
}

/// `language_section` reads which state the index is in: no file, a table
/// with rows, an empty table with and without a live walk, and an index from
/// before the table existed. Controls: always `NoneRecorded` when empty ->
/// the live-walk case fails; remove the `sqlite_master` probe -> the
/// pre-13 case errors on the missing table.
#[test]
fn language_section_tells_every_index_state_apart() {
    let fixture = Fixture::new(&[]);
    assert_eq!(language_section(&fixture.db_path(), false).unwrap(), LanguageSection::NoIndex);

    let conn = fixture.index();
    assert_eq!(language_section(&fixture.db_path(), false).unwrap(), LanguageSection::NoneRecorded);
    assert_eq!(language_section(&fixture.db_path(), true).unwrap(), LanguageSection::WalkInProgress);

    let outcomes = BTreeMap::from([("go".to_string(), LanguageOutcome::PluginAbsent { files: Some(1) })]);
    schema::record_language_outcomes(&conn, &outcomes).unwrap();
    let recorded =
        LanguageSection::Recorded(vec![("go".to_string(), LanguageOutcome::PluginAbsent { files: Some(1) })]);
    assert_eq!(language_section(&fixture.db_path(), false).unwrap(), recorded);
    assert_eq!(language_section(&fixture.db_path(), true).unwrap(), recorded, "rows win over a live walk");

    conn.execute_batch("DROP TABLE language_outcome; UPDATE meta SET schema_version = '12' WHERE id = 1;")
        .unwrap();
    assert_eq!(
        language_section(&fixture.db_path(), false).unwrap(),
        LanguageSection::PredatesOutcomes { schema_version: Some("12".to_string()) }
    );
}

/// A failed language whose plugin is installed says its retry state: the
/// retry the next start makes, or that the retries are used up; one whose
/// plugin is gone says neither (a removed plugin re-walks everything). In
/// JSON, `retries`/`maxRetries` only beside an installed plugin.
///
/// Controls: drop the retry clause in `describe_language_row` (the text
/// assertions fail); add `retries` regardless of `plugin_version` in
/// `json::outcome` (go's entry gains the keys).
#[test]
fn a_failed_language_says_its_retry_state_only_when_its_plugin_is_installed() {
    let failed = |error: &str| LanguageOutcome::Failed { error: error.to_string() };
    let mut report = languages_report(
        LanguageSection::Recorded(vec![
            ("go".to_string(), failed("go gone")),
            ("python".to_string(), failed("spawn failed\n  no such file")),
            ("rust".to_string(), failed("boom")),
        ]),
        &[("python", "0.3.0"), ("rust", "1.2.0")],
    );
    report.languages.retries = BTreeMap::from([("python".to_string(), 2), ("rust".to_string(), 1)]);

    let lines = language_lines(&report.languages);
    let line = |language: &str| {
        lines
            .iter()
            .find(|line| line.trim_start().starts_with(&format!("{language}:")))
            .unwrap_or_else(|| panic!("no {language} line: {lines:?}"))
            .clone()
    };
    assert!(
        line("rust")
            .ends_with("failed (plugin 1.2.0) - not in the index: boom; retry 2 of 2 on the next start"),
        "{lines:?}"
    );
    assert!(
        line("python").ends_with(
            "failed (plugin 0.3.0) - not in the index: spawn failed: no such file; retries used up - run \
             `g-mesh reindex`"
        ),
        "{lines:?}"
    );
    assert!(
        line("go").ends_with("failed (plugin no longer installed) - not in the index: go gone"),
        "{lines:?}"
    );

    let outcomes = languages_json(&report)["outcomes"].clone();
    let entry = |language: &str| {
        outcomes.as_array().unwrap().iter().find(|entry| entry["language"] == language).unwrap().clone()
    };
    assert_eq!((entry("rust")["retries"].clone(), entry("rust")["maxRetries"].clone()), (1.into(), 2.into()));
    assert_eq!(entry("python")["retries"], 2);
    assert!(entry("go").get("retries").is_none() && entry("go").get("maxRetries").is_none(), "{outcomes}");
}

/// `language_retries` reads the counts from an index file, and an index
/// from before the retry table reads as none rather than failing the report.
#[test]
fn language_retries_reads_the_counts_and_none_from_an_index_without_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let current = dir.path().join("current.db");
    let conn = rusqlite::Connection::open(&current).unwrap();
    schema::apply(&conn).unwrap();
    schema::begin_language_retry(&conn, "python").unwrap();
    drop(conn);
    assert_eq!(language_retries(&current), BTreeMap::from([("python".to_string(), 1)]));

    let older = dir.path().join("older.db");
    let conn = rusqlite::Connection::open(&older).unwrap();
    conn.execute("CREATE TABLE language_outcome (language TEXT PRIMARY KEY)", []).unwrap();
    drop(conn);
    assert!(language_retries(&older).is_empty());
}

// --- the rerank model line ------------------------------------------------

fn rerank_report(rerank_model: RerankStatus) -> Report {
    let mut report = report_with(IndexStatus {
        bulk_indexed: true,
        semantic_pass_completed: true,
        semantic_pass_owed: Vec::new(),
        semantic_pass_failures: Vec::new(),
        pending_reindex: Vec::new(),
        semantic_pending: Vec::new(),
        semantic_stale: Vec::new(),
        semantic_leftovers: Vec::new(),
        coverage: None,
        syntax_error_files: Vec::new(),
    });
    report.rerank_model = rerank_model;
    report
}

fn daemon_said(outcome: RerankOutcome, dir: Option<&str>) -> RerankStatus {
    RerankStatus::Daemon(OutcomeRecord {
        pid: 4242,
        outcome,
        dir: dir.map(PathBuf::from),
        variant: None,
        fallback: false,
        unpublished: None,
        unfitted: false,
    })
}

/// The rendered `rerank model:` line's text.
fn rerank_line(status: RerankStatus) -> String {
    let rendered = render(&rerank_report(status));
    rendered
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("rerank model:"))
        .unwrap_or_else(|| panic!("no rerank model line:\n{rendered}"))
        .trim()
        .to_string()
}

fn write_outcome(state_dir: &Path, pid: u32, outcome: &str) {
    std::fs::write(
        StateDir::at(state_dir).rerank_outcome_file(),
        format!(r#"{{"pid":{pid},"outcome":"{outcome}","dir":"/models/rerank"}}"#),
    )
    .unwrap();
}

/// The live daemon's record is reported as its own, whichever live state
/// the core is in.
///
/// *Control:* drop the pid filter in `rerank_status` -> the stale-pid case
/// below reports the leftover as the daemon's.
#[test]
fn the_live_daemons_own_outcome_is_reported() {
    let state = tempfile::tempdir().unwrap();
    write_outcome(state.path(), 4242, "absent");
    let expected = OutcomeRecord {
        pid: 4242,
        outcome: RerankOutcome::Absent,
        dir: Some(PathBuf::from("/models/rerank")),
        variant: None,
        fallback: false,
        unpublished: None,
        unfitted: false,
    };
    for core in [
        CoreState::Running { pid: 4242 },
        CoreState::NotAccepting { pid: 4242 },
        CoreState::Wedged { pid: 4242 },
    ] {
        assert_eq!(
            rerank_status(core, state.path(), EmbedVariant::DEFAULT),
            RerankStatus::Daemon(expected.clone()),
            "{core:?}"
        );
    }
}

/// A record left by another pid, or with no daemon running, falls back to
/// the on-disk check and says whether a daemon is alive; so does a live
/// daemon that has not resolved its rerank yet.
#[test]
fn a_leftover_record_falls_back_to_the_on_disk_check() {
    let state = tempfile::tempdir().unwrap();
    let alive = |status: RerankStatus| match status {
        RerankStatus::OnDisk { daemon_alive, .. } => daemon_alive,
        other => panic!("expected the on-disk fallback, got {other:?}"),
    };
    assert!(
        alive(rerank_status(CoreState::Running { pid: 7 }, state.path(), EmbedVariant::DEFAULT)),
        "no record yet"
    );
    write_outcome(state.path(), 4242, "loaded");
    assert!(
        alive(rerank_status(CoreState::Running { pid: 7 }, state.path(), EmbedVariant::DEFAULT)),
        "another pid's record"
    );
    assert!(!alive(rerank_status(CoreState::NotRunning, state.path(), EmbedVariant::DEFAULT)), "no daemon");
    std::fs::write(StateDir::at(state.path()).rerank_outcome_file(), "garbage").unwrap();
    assert!(
        alive(rerank_status(CoreState::Running { pid: 4242 }, state.path(), EmbedVariant::DEFAULT)),
        "an unreadable record"
    );
}

/// Each daemon outcome's wording: absent and failed are told apart, both
/// name `g-mesh model fetch`, and a failed load never reads as present.
///
/// *Control:* render `RerankOutcome::Failed` with the `Absent` text ->
/// the failed line has no "failed to load" and no directory.
#[test]
fn each_daemon_outcome_has_its_own_wording() {
    assert_eq!(rerank_line(daemon_said(RerankOutcome::Loaded, Some("/m"))), "loaded");
    assert!(rerank_line(daemon_said(RerankOutcome::Off, None)).starts_with("disabled ("));

    let absent = rerank_line(daemon_said(RerankOutcome::Absent, Some("/m")));
    assert!(absent.starts_with("missing - "), "{absent}");
    assert!(absent.contains("`g-mesh model fetch`"), "{absent}");
    assert!(absent.contains("`g-mesh stop`"), "{absent}");
    assert!(!absent.contains("failed"), "{absent}");

    let failed = rerank_line(daemon_said(RerankOutcome::Failed, Some("/models/rerank")));
    assert!(failed.starts_with("failed to load (see the daemon log)"), "{failed}");
    assert!(failed.contains("delete /models/rerank"), "{failed}");
    assert!(failed.contains("`g-mesh model fetch`"), "{failed}");
    assert!(!failed.contains("present"), "{failed}");
    assert!(!failed.starts_with("missing"), "{failed}");

    let no_dir = rerank_line(daemon_said(RerankOutcome::Failed, None));
    assert!(no_dir.starts_with("failed to load (see the daemon log)"), "{no_dir}");
    assert!(!no_dir.contains("present"), "{no_dir}");
}

/// The on-disk fallback is labelled as such, with whether a daemon runs.
#[test]
fn the_on_disk_fallback_is_labelled() {
    let on_disk = |daemon_alive, state| {
        rerank_line(RerankStatus::OnDisk {
            daemon_alive,
            variant: RerankVariant::L6,
            unpublished: None,
            state,
        })
    };
    assert_eq!(
        on_disk(false, RerankModelState::Missing),
        "no daemon running; on disk: missing - run `g-mesh model fetch`; model l6"
    );
    assert!(
        on_disk(true, RerankModelState::Present).starts_with("not loaded yet; on disk: present ("),
        "{}",
        on_disk(true, RerankModelState::Present)
    );
    assert!(on_disk(false, RerankModelState::Disabled).starts_with("no daemon running; on disk: disabled ("));
}

/// A front returns before the index lines; the rerank line is still there.
#[test]
fn a_front_still_reports_the_rerank_model() {
    let mut report = rerank_report(daemon_said(RerankOutcome::Absent, None));
    report.front = Some(FrontSummary { projects: 2, truncated: false });
    let rendered = render(&report);
    assert!(rendered.contains("rerank model:    missing - "), "{rendered}");
}

/// `rerankModel` in the JSON: the daemon's outcome word or the on-disk
/// word, the other one null.
///
/// *Control:* emit the on-disk word for a `Daemon` status too -> the
/// daemon arm's `onDisk` is not null.
#[test]
fn the_json_names_the_daemon_outcome_or_the_on_disk_state() {
    let json = |status| json::to_json(&rerank_report(status))["rerankModel"].clone();
    for (outcome, word) in [
        (RerankOutcome::Off, "off"),
        (RerankOutcome::Absent, "absent"),
        (RerankOutcome::Failed, "failed"),
        (RerankOutcome::Loaded, "loaded"),
    ] {
        assert_eq!(
            json(daemon_said(outcome, None)),
            serde_json::json!({ "daemon": word, "onDisk": null, "variant": null, "fallback": false, "unpublished": null })
        );
    }
    for (state, word) in [
        (RerankModelState::Present, "present"),
        (RerankModelState::Missing, "missing"),
        (RerankModelState::Disabled, "disabled"),
    ] {
        for daemon_alive in [false, true] {
            assert_eq!(
                json(RerankStatus::OnDisk {
                    daemon_alive,
                    variant: RerankVariant::L6,
                    unpublished: None,
                    state
                }),
                serde_json::json!({ "daemon": null, "onDisk": word, "variant": "l6", "fallback": false, "unpublished": null })
            );
        }
    }
}

// --- the rerank line for an unpublished variant -----------------------------

const STAND_IN_NOTE: &str =
    "(qat is not published yet, so l6 stands in at its own beta; G_MESH_RERANK_BETA applies to qat only)";
const QAT_WORDS: &str =
    "qat (not published yet; loaded only with G_MESH_RERANK_MODEL_DIR and G_MESH_RERANK_BETA set)";

fn daemon_record(
    outcome: RerankOutcome,
    dir: Option<&str>,
    variant: RerankVariant,
    unpublished: Option<RerankVariant>,
) -> RerankStatus {
    RerankStatus::Daemon(OutcomeRecord {
        pid: 4242,
        outcome,
        dir: dir.map(PathBuf::from),
        variant: Some(variant),
        fallback: false,
        unpublished,
        unfitted: false,
    })
}

/// `l6` standing in for `qat`: the daemon's line and the on-disk line both
/// say so, and that the beta knob is `qat`'s only.
///
/// *Control:* make `with_unpublished_note` return `line` unchanged -> no
/// note.
#[test]
fn the_rerank_line_says_when_l6_stands_in_for_an_unpublished_qat() {
    crate::embedding::rerank::pretend_unpublished(|| {
        assert_eq!(
            rerank_line(daemon_record(
                RerankOutcome::Loaded,
                Some("/m"),
                RerankVariant::L6,
                Some(RerankVariant::Qat)
            )),
            format!("loaded: model l6 {STAND_IN_NOTE}")
        );
        let on_disk = rerank_line(RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: Some(RerankVariant::Qat),
            state: RerankModelState::Present,
        });
        assert!(on_disk.starts_with("no daemon running; on disk: present"), "{on_disk}");
        assert!(on_disk.ends_with(&format!("model l6 {STAND_IN_NOTE}")), "{on_disk}");
        assert_eq!(
            rerank_line(daemon_record(RerankOutcome::Loaded, Some("/m"), RerankVariant::L6, None)),
            "loaded: model l6"
        );
    });
}

/// `qat` itself loaded (the measurement setup) is named as unpublished,
/// with the two settings that load it.
#[test]
fn a_loaded_qat_is_named_as_the_measurement_setup() {
    crate::embedding::rerank::pretend_unpublished(|| {
        assert_eq!(
            rerank_line(daemon_record(RerankOutcome::Loaded, Some("/m"), RerankVariant::Qat, None)),
            format!("loaded: model {QAT_WORDS}")
        );
    });
}

/// For an unpublished variant that is missing or failed, the line never
/// sends the reader to `g-mesh model fetch` or to delete its directory: it
/// says the fetch cannot add it and where its files go. A published one
/// keeps that advice.
///
/// *Control:* drop `if !unpublished` from the `Failed` arm of
/// `describe_outcome` -> the `qat` line says to delete `/m`.
#[test]
fn an_unpublished_variant_is_never_sent_to_model_fetch() {
    crate::embedding::rerank::pretend_unpublished(|| {
        let lines = [
            rerank_line(daemon_record(RerankOutcome::Absent, Some("/m"), RerankVariant::Qat, None)),
            rerank_line(daemon_record(RerankOutcome::Failed, Some("/m"), RerankVariant::Qat, None)),
            rerank_line(RerankStatus::OnDisk {
                daemon_alive: true,
                variant: RerankVariant::Qat,
                unpublished: None,
                state: RerankModelState::Missing,
            }),
        ];
        for line in &lines {
            assert!(!line.contains("run `g-mesh model fetch`"), "{line}");
            assert!(!line.contains("delete"), "{line}");
            assert!(line.contains(QAT_WORDS), "{line}");
        }
        for line in [&lines[0], &lines[2]] {
            assert!(
                line.contains(
                    "`g-mesh model fetch` cannot add a model that is not published; put its files in \
                     G_MESH_RERANK_MODEL_DIR"
                ),
                "{line}"
            );
        }

        let l6_failed =
            rerank_line(daemon_record(RerankOutcome::Failed, Some("/m"), RerankVariant::L6, None));
        assert!(l6_failed.contains("delete /m, run `g-mesh model fetch`"), "{l6_failed}");
        let l6_absent =
            rerank_line(daemon_record(RerankOutcome::Absent, Some("/m"), RerankVariant::L6, None));
        assert!(l6_absent.contains("run `g-mesh model fetch`"), "{l6_absent}");
    });
}

/// `rerankModel.unpublished` names the variant `l6` stands in for, in both
/// arms.
///
/// *Control:* emit `null` for `unpublished` in the on-disk arm of
/// `json::rerank_model` -> that arm reads null.
#[test]
fn the_json_names_the_unpublished_variant_in_both_arms() {
    let json = |status| json::to_json(&rerank_report(status))["rerankModel"].clone();
    assert_eq!(
        json(daemon_record(RerankOutcome::Loaded, Some("/m"), RerankVariant::L6, Some(RerankVariant::Qat))),
        serde_json::json!({ "daemon": "loaded", "onDisk": null, "variant": "l6", "fallback": false, "unpublished": "qat" })
    );
    assert_eq!(
        json(RerankStatus::OnDisk {
            daemon_alive: false,
            variant: RerankVariant::L6,
            unpublished: Some(RerankVariant::Qat),
            state: RerankModelState::Missing,
        }),
        serde_json::json!({ "daemon": null, "onDisk": "missing", "variant": "l6", "fallback": false, "unpublished": "qat" })
    );
}

// ---------------------------------------------------------------------
// The `index_health` read model: its reads leave a missing index missing,
// trust only languages a plugin can pass, and keep the MCP overview's
// three reads apart.
// ---------------------------------------------------------------------

/// No status read conjures an index: with no `index.db`, the full and light
/// status, the language section, the retry counts and the last-used read all
/// answer without creating one. Control: add `SQLITE_OPEN_CREATE` to
/// `storage::connection::open_existing` -> `language_retries` creates it.
#[test]
fn no_status_read_creates_a_missing_index() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;")]);
    let plugins = bundled_plugins();

    let full = index_status(fixture.root(), &fixture.db_path(), &plugins, Mode::Full).unwrap();
    let light = index_status(fixture.root(), &fixture.db_path(), &plugins, Mode::Light).unwrap();
    let section = language_section(&fixture.db_path(), false).unwrap();
    let retries = language_retries(&fixture.db_path());
    let last_used = crate::gc::last_used::read_from_project_dir(fixture.state.path()).unwrap();

    assert_eq!(full.coverage, Some(Coverage { discovered: 1, indexed: 0, dirty: 1 }));
    assert_eq!(light.coverage, None);
    assert_eq!(section, LanguageSection::NoIndex);
    assert!(retries.is_empty());
    assert!(last_used.is_none());
    assert!(!fixture.db_path().exists(), "a status read created {}", fixture.db_path().display());
    assert_eq!(fs::read_dir(fixture.state.path()).unwrap().count(), 0, "nothing written beside it either");
}

/// Pending and stale semantic files are reported only for a language some
/// installed plugin can run the semantic pass for: a recorded language with
/// no such plugin is dropped from both. Control: drop the
/// `capable.contains(&language) &&` guard from `index_health::semantic_pending`
/// and `semantic_stale` -> the unknown language is listed.
#[test]
fn pending_and_stale_semantic_files_name_only_languages_a_plugin_can_pass() {
    let fixture = Fixture::new(&[("a.ts", "export const a = 1;")]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);
    conn.execute_batch(
        "INSERT INTO semantic_pending (language, since) VALUES
             ('typescript', '2026-09-26T10:14:03Z'), ('no-such-language', '2026-09-26T10:14:03Z');
         INSERT INTO semantic_pending_files (language, filePath) VALUES
             ('typescript', 'a.ts'), ('no-such-language', 'x.none');",
    )
    .unwrap();

    let status = fixture.status();
    assert_eq!(
        status.semantic_pending,
        vec![("typescript".to_string(), "2026-09-26T10:14:03Z".to_string(), 1)]
    );

    schema::record_language_semantic_pass_failure(&conn, "typescript", "not run").unwrap();
    schema::record_language_semantic_pass_failure(&conn, "no-such-language", "not run").unwrap();
    let status = fixture.status();
    assert!(status.semantic_pending.is_empty(), "{:?}", status.semantic_pending);
    assert_eq!(status.semantic_stale, vec![("typescript".to_string(), 1)]);
}

/// `language_overview` returns the three reads the MCP instructions use,
/// each its own `Result`: a missing `language_retry` table fails only the
/// retries, a missing `language_outcome` table only the outcomes. Control:
/// read the retries with `language_retries_if_present` (a gone table reads
/// as no retries) -> `retries` is `Ok`.
#[test]
fn the_language_overview_reads_each_part_on_its_own() {
    let fixture = Fixture::new(&[]);
    let conn = fixture.index();
    fixture.index_file(&conn, "a.ts", false);
    let outcomes = BTreeMap::from([("typescript".to_string(), LanguageOutcome::Indexed { files: 1 })]);
    schema::record_language_outcomes(&conn, &outcomes).unwrap();
    schema::begin_language_retry(&conn, "typescript").unwrap();

    let overview = crate::index_health::language_overview(&conn);
    assert_eq!(overview.present.unwrap(), vec![("typescript".to_string(), false)]);
    assert_eq!(
        overview.outcomes.unwrap(),
        vec![("typescript".to_string(), LanguageOutcome::Indexed { files: 1 })]
    );
    assert_eq!(overview.retries.unwrap(), BTreeMap::from([("typescript".to_string(), 1)]));

    conn.execute("DROP TABLE language_retry", []).unwrap();
    let overview = crate::index_health::language_overview(&conn);
    assert!(overview.retries.is_err(), "a gone retry table must read as a failure, not as no retries");
    assert_eq!(overview.present.unwrap(), vec![("typescript".to_string(), false)]);
    assert_eq!(overview.outcomes.unwrap().len(), 1);

    conn.execute("DROP TABLE language_outcome", []).unwrap();
    let overview = crate::index_health::language_overview(&conn);
    assert!(overview.outcomes.is_err());
    assert_eq!(overview.present.unwrap(), vec![("typescript".to_string(), false)]);
}

// --- the embedding model line and the unfitted rerank stand-in -------------

/// The rendered `embedding model:` line's text for `model`.
fn embedding_line(model: Option<ResolvedModel>) -> String {
    let mut report = rerank_report(daemon_record(RerankOutcome::Loaded, Some("/m"), RerankVariant::L6, None));
    report.embedding_model = model;
    let rendered = render(&report);
    rendered
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("embedding model:"))
        .unwrap_or_else(|| panic!("no embedding model line:\n{rendered}"))
        .trim()
        .to_string()
}

fn resolved(variant: EmbedVariant, stand_in: Option<StandIn>) -> ResolvedModel {
    ResolvedModel { name: variant.name().to_string(), variant: Some(variant), dir_override: None, stand_in }
}

/// The embedding line names the model loaded, and the variant it stands in
/// for and why.
///
/// *Control:* make `describe_embedding` ignore `stand_in` -> the stand-in
/// lines are the bare name.
#[test]
fn the_embedding_line_names_the_model_and_its_stand_in() {
    assert_eq!(embedding_line(Some(resolved(EmbedVariant::Jina, None))), "jina-embeddings-v2-base-code");
    assert_eq!(
        embedding_line(Some(resolved(EmbedVariant::Jina, Some(StandIn::Unpublished(EmbedVariant::Cre))))),
        "jina-embeddings-v2-base-code (stand-in for g-mesh-coderankembed-ft: not published)"
    );
    assert_eq!(
        embedding_line(Some(resolved(EmbedVariant::Jina, Some(StandIn::NotFetched(EmbedVariant::Cre))))),
        "jina-embeddings-v2-base-code (stand-in for g-mesh-coderankembed-ft: not fetched - run `g-mesh model \
         fetch`, then restart the daemon (`g-mesh stop`))"
    );
    let custom =
        ResolvedModel { name: "my-model".to_string(), variant: None, dir_override: None, stand_in: None };
    assert_eq!(embedding_line(Some(custom)), "my-model");
    assert_eq!(embedding_line(None), "unknown (the project's config.toml cannot be read)");
}

/// `l6` standing in for a published `qat` with no beta fitted over the
/// loaded embedding: the daemon's line and the on-disk line name the
/// missing blend weight, not publication.
///
/// *Control:* always call `with_unpublished_note` in `describe_rerank` ->
/// the lines say "not published".
#[test]
fn the_rerank_line_names_an_unfitted_stand_in() {
    let record = RerankStatus::Daemon(OutcomeRecord {
        pid: 4242,
        outcome: RerankOutcome::Loaded,
        dir: Some(PathBuf::from("/m")),
        variant: Some(RerankVariant::L6),
        fallback: false,
        unpublished: Some(RerankVariant::Qat),
        unfitted: true,
    });
    let daemon = rerank_line(record);
    assert!(
        daemon.contains("qat has no blend weight fitted over the loaded embedding's cosines"),
        "{daemon}"
    );
    assert!(!daemon.contains("not published"), "{daemon}");

    let on_disk = rerank_line(RerankStatus::OnDisk {
        daemon_alive: false,
        variant: RerankVariant::L6,
        unpublished: Some(RerankVariant::Qat),
        state: RerankModelState::Present,
    });
    assert!(
        on_disk.contains("qat has no blend weight fitted over the loaded embedding's cosines"),
        "{on_disk}"
    );
    assert!(!on_disk.contains("not published"), "{on_disk}");
}

// ---------------------------------------------------------------------------
// Language servers (ADR 0046)

fn servers_report_fixture() -> ServersReport {
    use crate::language_servers::{Found, Language, Presence};
    let presence = |language, server, found, version: Option<&str>| Presence {
        language,
        server,
        found,
        version: version.map(str::to_string),
    };
    ServersReport {
        dir: PathBuf::from("/home/u/.g-mesh/servers"),
        servers: vec![
            presence(
                Language::Python,
                "pyright",
                Found::Managed {
                    version: "1.0.0".into(),
                    current: Some(false),
                    path: PathBuf::from("/home/u/.g-mesh/servers/pyright/1.0.0/x.js"),
                },
                None,
            ),
            presence(Language::Typescript, "vtsls", Found::Missing { no_node: false }, None),
            presence(
                Language::Rust,
                "rust-analyzer",
                Found::Rustup { path: PathBuf::from("/r/bin/rust-analyzer") },
                Some("rust-analyzer 1.2.3"),
            ),
            presence(Language::Go, "go", Found::Toolchain { path: PathBuf::from("/usr/bin/go") }, None),
        ],
    }
}

/// *Control:* delete the `if let Some(servers)` block in `render` -> the text
/// has no `language servers:` line and this fails.
#[test]
fn the_text_status_lists_each_language_server_and_how_to_fix_a_missing_one() {
    let mut report = phase_fixture(true, None);
    report.servers = Some(servers_report_fixture());

    let text = render(&report);

    assert!(text.contains("  language servers: /home/u/.g-mesh/servers\n"), "{text}");
    assert!(text.contains("    python: pyright 1.0.0 (g-mesh managed, /home/u/.g-mesh/servers/pyright/1.0.0/x.js; the pin is newer: run g-mesh servers install python)\n"), "{text}");
    assert!(text.contains("    typescript: MISSING - run g-mesh servers install typescript\n"), "{text}");
    assert!(text.contains("    rust: rust-analyzer 1.2.3 (rustup, /r/bin/rust-analyzer)\n"), "{text}");
    assert!(text.contains("    go: go (your Go toolchain, /usr/bin/go)\n"), "{text}");
}

#[test]
fn a_report_with_no_servers_directory_prints_no_servers_block() {
    let report = phase_fixture(true, None);
    assert!(report.servers.is_none());
    assert!(!render(&report).contains("language servers"));
}

#[test]
fn the_json_status_carries_languageservers_with_one_row_per_language() {
    let mut report = phase_fixture(true, None);
    report.servers = Some(servers_report_fixture());

    let encoded = json::to_json(&report);

    let servers = &encoded["languageServers"];
    assert_eq!(servers["dir"], "/home/u/.g-mesh/servers");
    let rows = servers["servers"].as_array().unwrap();
    assert_eq!(
        rows.iter().map(|row| row["language"].as_str().unwrap()).collect::<Vec<_>>(),
        ["python", "typescript", "rust", "go"]
    );
    let keys: Vec<_> = rows[0].as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["current", "fix", "found", "language", "path", "server", "version"]);

    // Stale managed: found, not current, with the fix.
    assert_eq!(rows[0]["found"], "managed");
    assert_eq!(rows[0]["version"], "1.0.0");
    assert_eq!(rows[0]["current"], false);
    assert_eq!(rows[0]["fix"], "run g-mesh servers install python");
    // Missing: no path, with the fix.
    assert_eq!(rows[1]["found"], "missing");
    assert!(rows[1]["path"].is_null());
    assert_eq!(rows[1]["fix"], "run g-mesh servers install typescript");
    // Present elsewhere: no fix.
    assert_eq!(rows[2]["found"], "rustup");
    assert_eq!(rows[2]["version"], "rust-analyzer 1.2.3");
    assert!(rows[2]["fix"].is_null());
    assert_eq!(rows[3]["found"], "toolchain");
    assert!(rows[3]["fix"].is_null());
}

#[test]
fn the_json_status_says_null_when_there_is_no_servers_directory() {
    let encoded = json::to_json(&phase_fixture(true, None));
    assert!(encoded["languageServers"].is_null());
}
