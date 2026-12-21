//! A failed engine build is retried when the watched directories change, and
//! not before. The builder and the watched directories are `fn` pointers, so
//! each test gets its own statics from `fixture!`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use g_mesh_plugin_sdk::SemanticAnswer;

use super::*;

/// An engine that answers complete and remembers the deadline it was given.
struct Running {
    deadline: &'static Mutex<Option<Instant>>,
}

impl SemanticEngine for Running {
    fn answer(&mut self, _: &[RelPath], _: &SdkIndex) -> Result<SemanticAnswer> {
        Ok(SemanticAnswer::complete(FileChangeDiff::default()))
    }

    fn set_pass_deadline(&mut self, deadline: Option<Instant>) {
        *self.deadline.lock().unwrap() = deadline;
    }
}

/// One set of statics, a builder and a watched-directory function per test.
macro_rules! fixture {
    ($name:ident) => {
        mod $name {
            use super::*;
            pub static BUILDS: AtomicUsize = AtomicUsize::new(0);
            pub static SERVER_INSTALLED: AtomicBool = AtomicBool::new(false);
            pub static WATCHED: Mutex<Option<PathBuf>> = Mutex::new(None);
            pub static DEADLINE: Mutex<Option<Instant>> = Mutex::new(None);

            pub fn build(_root: &Path) -> Result<Box<dyn SemanticEngine>> {
                BUILDS.fetch_add(1, Ordering::SeqCst);
                if SERVER_INSTALLED.load(Ordering::SeqCst) {
                    Ok(Box::new(Running { deadline: &DEADLINE }))
                } else {
                    anyhow::bail!("no language server found")
                }
            }

            pub fn watched() -> Vec<PathBuf> {
                WATCHED.lock().unwrap().iter().cloned().collect()
            }

            #[allow(dead_code)]
            pub fn builds() -> usize {
                BUILDS.load(Ordering::SeqCst)
            }
        }
    };
}

fn ask(engine: &mut Box<dyn SemanticEngine>) -> SemanticAnswer {
    engine.answer(&[], &SdkIndex::new()).unwrap()
}

fn factory_engine(build: EngineBuilder, watched: fn() -> Vec<PathBuf>) -> Box<dyn SemanticEngine> {
    let project = tempfile::tempdir().unwrap();
    reresolving("toy", build, watched)(project.path()).expect("the factory itself never fails")
}

fixture!(working);
fixture!(waiting);
fixture!(unchanged);
fixture!(deadline);
fixture!(still_failing);

#[test]
fn an_engine_that_builds_is_returned_as_is() {
    working::SERVER_INSTALLED.store(true, Ordering::SeqCst);
    let mut engine = factory_engine(working::build, working::watched);
    assert!(ask(&mut engine).complete);
    assert_eq!(working::builds(), 1);
}

/// *Control:* rebuild never (drop the `Awaiting::engine` rebuild) -> the
/// last assertion fails; rebuild on every pass (drop the stamp comparison)
/// -> `unchanged` below fails.
#[test]
fn a_failed_build_answers_incomplete_with_the_reason_then_builds_when_a_server_appears() {
    let watched = tempfile::tempdir().unwrap();
    *waiting::WATCHED.lock().unwrap() = Some(watched.path().to_path_buf());
    let mut engine = factory_engine(waiting::build, waiting::watched);
    assert_eq!(waiting::builds(), 1);

    let answer = ask(&mut engine);
    assert!(!answer.complete);
    assert_eq!(
        answer.reason.as_deref(),
        Some("the semantic engine could not be started: no language server found"),
        "the same words the SDK uses for a failed factory"
    );

    // The install lands: a new version directory in a watched directory.
    waiting::SERVER_INSTALLED.store(true, Ordering::SeqCst);
    std::fs::create_dir(watched.path().join("1.0.0")).unwrap();

    assert!(ask(&mut engine).complete, "the next pass builds the engine and asks it");
    assert_eq!(waiting::builds(), 2);
    assert!(ask(&mut engine).complete);
    assert_eq!(waiting::builds(), 2, "a built engine is kept");
}

#[test]
fn nothing_is_rebuilt_while_the_watched_directories_are_unchanged() {
    let watched = tempfile::tempdir().unwrap();
    *unchanged::WATCHED.lock().unwrap() = Some(watched.path().to_path_buf());
    let mut engine = factory_engine(unchanged::build, unchanged::watched);

    // A server that would build now, but nothing on disk says it changed.
    unchanged::SERVER_INSTALLED.store(true, Ordering::SeqCst);
    for _ in 0..3 {
        assert!(!ask(&mut engine).complete);
    }

    assert_eq!(unchanged::builds(), 1, "the failed build is not retried on every pass");
}

#[test]
fn core_s_deadline_reaches_an_engine_built_later() {
    let watched = tempfile::tempdir().unwrap();
    *deadline::WATCHED.lock().unwrap() = Some(watched.path().to_path_buf());
    let mut engine = factory_engine(deadline::build, deadline::watched);
    let at = Instant::now() + std::time::Duration::from_secs(60);
    engine.set_pass_deadline(Some(at));

    deadline::SERVER_INSTALLED.store(true, Ordering::SeqCst);
    std::fs::create_dir(watched.path().join("1.0.0")).unwrap();
    assert!(ask(&mut engine).complete);

    assert_eq!(*deadline::DEADLINE.lock().unwrap(), Some(at));
}

#[test]
fn a_rebuild_that_fails_again_reports_its_own_reason_and_waits_for_the_next_change() {
    let watched = tempfile::tempdir().unwrap();
    *still_failing::WATCHED.lock().unwrap() = Some(watched.path().to_path_buf());
    let mut engine = factory_engine(still_failing::build, still_failing::watched);

    std::fs::create_dir(watched.path().join("1.0.0")).unwrap();
    assert!(!ask(&mut engine).complete);
    assert_eq!(still_failing::builds(), 2, "the change caused one more attempt");
    assert!(!ask(&mut engine).complete);
    assert_eq!(still_failing::builds(), 2, "and the failure it ended in waits for the next change");
}

/// An install within the same one-second timestamp leaves every directory's
/// modification time as it was; the entries still tell the two stamps apart.
///
/// *Control:* drop `entries` from `Stamp` (compare `times` only) -> equal.
#[test]
fn a_version_directory_that_appears_changes_the_stamp_even_when_the_mtime_does_not() {
    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    fn watched() -> Vec<PathBuf> {
        DIR.lock().unwrap().iter().cloned().collect()
    }
    let dir = tempfile::tempdir().unwrap();
    *DIR.lock().unwrap() = Some(dir.path().to_path_buf());
    let before_time = std::fs::metadata(dir.path()).unwrap().modified().unwrap();
    let before = Stamp::now(watched);

    std::fs::create_dir(dir.path().join("1.0.0")).unwrap();
    // As on a filesystem with whole-second times: the directory looks untouched.
    open_for_times(dir.path()).set_modified(before_time).unwrap();
    let after = Stamp::now(watched);

    assert_eq!(before.times, after.times, "the times are the same, by construction");
    assert_ne!(before, after);
    assert_eq!(Stamp::now(watched), after, "and a stamp of an unchanged tree is stable");
}

#[test]
fn dot_entries_such_as_a_staging_directory_do_not_change_the_stamp() {
    static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
    fn watched() -> Vec<PathBuf> {
        DIR.lock().unwrap().iter().cloned().collect()
    }
    let dir = tempfile::tempdir().unwrap();
    *DIR.lock().unwrap() = Some(dir.path().to_path_buf());
    let before = Stamp::now(watched);
    std::fs::create_dir(dir.path().join(".staging-1")).unwrap();
    // Only the time can differ; the entries ignore dot names.
    assert_eq!(before.entries, Stamp::now(watched).entries);
}

/// Opens a file or a directory so its times can be set: Windows opens a
/// directory only with `FILE_FLAG_BACKUP_SEMANTICS`, and setting a time needs
/// write access there.
fn open_for_times(path: &std::path::Path) -> std::fs::File {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new().write(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).unwrap()
    }
    #[cfg(not(windows))]
    {
        std::fs::File::open(path).unwrap()
    }
}
