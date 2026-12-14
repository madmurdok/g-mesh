//! One-shot rewrites of a project's `config.toml`, run by
//! [`super::read_project_config`] before it parses the file.
//!
//! Each migration has a name; once it has run on a project, its name is a
//! line of the `config-migrations` file beside `config.toml`, and it never
//! runs there again, so a value the user writes afterwards is kept. A
//! migration that fails, or that skips a symlinked config, logs one line,
//! leaves the file as it was and is still marked, so it logs once; the read
//! goes on, so it never fails a start. The rewrite keeps the file's
//! permissions and is abandoned when the file changes while it runs. A
//! config written by this version is marked as it is written
//! ([`mark_written`]): its model line, if any, is a choice.
//!
//! `embedding-model-default`: `g-mesh init` and `g-mesh config` used to
//! write `[embedding] model = "jina-embeddings-v2-base-code"` for a project
//! that never chose a model, which would pin it to jina once the default
//! changes. The migration removes that one line, only in that exact form,
//! and keeps every other byte of the file (ADR 0045).

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

/// The file beside `config.toml` that lists the migrations already run.
const MARKER_FILE: &str = "config-migrations";

const EMBEDDING_MODEL_DEFAULT: &str = "embedding-model-default";

/// The model name `init` wrote for a project that chose none.
const OLD_DEFAULT_MODEL: &str = "jina-embeddings-v2-base-code";

/// The line `init` wrote for it, as `toml::to_string_pretty` formats it.
const OLD_DEFAULT_LINE: &str = "model = \"jina-embeddings-v2-base-code\"";

/// Runs the migrations `config_path` has not had yet. A missing config
/// file is left alone and not marked: there is nothing to migrate, and a
/// config written later by this version has no such line.
pub(super) fn migrate_project_config(config_path: &Path) {
    if let Err(err) = migrate(config_path) {
        crate::log_line!(
            "g-mesh: the one-shot migration {EMBEDDING_MODEL_DEFAULT} of {} failed ({err:#}) - the file \
             is read as it is",
            config_path.display()
        );
    }
}

/// What [`rewrite`] did with the config.
enum Rewrite {
    /// No config file: nothing to migrate, and nothing is marked.
    Missing,
    /// Migrated, or nothing to change: marked.
    Done,
}

/// Marks `config_path`, just written by this version, as migrated, so a
/// model line it holds is never taken for the old default. A failure logs
/// one line.
pub(super) fn mark_written(config_path: &Path) {
    let marked = read_marker(config_path).and_then(|(marker, done)| match done {
        Some(done) => mark(&marker, done),
        None => Ok(()),
    });
    if let Err(err) = marked {
        crate::log_line!(
            "g-mesh: failed to record the migration {EMBEDDING_MODEL_DEFAULT} for {} ({err:#})",
            config_path.display()
        );
    }
}

/// The marker's path and its text, `None` when it already lists the
/// migration.
fn read_marker(config_path: &Path) -> Result<(PathBuf, Option<String>)> {
    let marker = marker_path(config_path);
    let done = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", marker.display())),
    };
    if done.lines().any(|line| line.trim() == EMBEDDING_MODEL_DEFAULT) {
        return Ok((marker, None));
    }
    Ok((marker, Some(done)))
}

/// Writes `done` with the migration's name added to `marker`.
fn mark(marker: &Path, done: String) -> Result<()> {
    let mut marked = done;
    if !marked.is_empty() && !marked.ends_with('\n') {
        marked.push('\n');
    }
    marked.push_str(EMBEDDING_MODEL_DEFAULT);
    marked.push('\n');
    write_atomically(marker, &marked, None)
}

fn migrate(config_path: &Path) -> Result<()> {
    let (marker, Some(done)) = read_marker(config_path)? else {
        return Ok(());
    };
    match rewrite(config_path) {
        Ok(Rewrite::Missing) => return Ok(()),
        Ok(Rewrite::Done) => {}
        Err(err) => crate::log_line!(
            "g-mesh: the one-shot migration {EMBEDDING_MODEL_DEFAULT} of {} was not applied ({err:#}) - \
             the file is read as it is, and the migration is not tried again",
            config_path.display()
        ),
    }
    mark(&marker, done)
}

/// Drops the old default model line from `config_path`, if it has one. A
/// symlinked config is refused unchanged: the rename would replace the
/// link with a regular file.
fn rewrite(config_path: &Path) -> Result<Rewrite> {
    match fs::symlink_metadata(config_path) {
        Ok(meta) if meta.file_type().is_symlink() => bail!("it is a symbolic link"),
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Rewrite::Missing),
        Err(err) => return Err(err).with_context(|| format!("failed to inspect {}", config_path.display())),
    }
    let text = match fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Rewrite::Missing),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", config_path.display())),
    };
    if let Some(migrated) = drop_old_default_model(&text)? {
        write_atomically(config_path, &migrated, Some(&text))?;
    }
    Ok(Rewrite::Done)
}

fn marker_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name(MARKER_FILE)
}

/// `text` without the `[embedding]` table's `model` line when that line is
/// exactly [`OLD_DEFAULT_LINE`] (surrounding blanks aside); `None` when
/// there is no such line. The result must parse to the same TOML minus that
/// key, or the file is refused unchanged.
pub(super) fn drop_old_default_model(text: &str) -> Result<Option<String>> {
    let before: toml::Table = toml::from_str(text).context("the config does not parse")?;
    let model = before.get("embedding").and_then(|table| table.get("model"));
    if model.and_then(toml::Value::as_str) != Some(OLD_DEFAULT_MODEL) {
        return Ok(None);
    }
    let mut table = String::new();
    let mut kept = String::with_capacity(text.len());
    let mut dropped = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim();
        if content.starts_with('[') {
            table = content.to_string();
        }
        if table == "[embedding]" && content == OLD_DEFAULT_LINE {
            dropped += 1;
            continue;
        }
        kept.push_str(line);
    }
    if dropped != 1 {
        return Ok(None);
    }
    let after: toml::Table =
        toml::from_str(&kept).context("the config without the model line does not parse")?;
    let mut expected = before;
    if let Some(toml::Value::Table(embedding)) = expected.get_mut("embedding") {
        embedding.remove("model");
    }
    if after != expected {
        bail!("removing the model line changed more than that key");
    }
    Ok(Some(kept))
}

/// Writes `contents` to a temporary file beside `path`, with `path`'s
/// permissions when it exists, then renames it over `path`, so a reader
/// sees the old file or the new one, never part. With `expected`, `path`
/// is read again just before the rename and left alone, with an error,
/// when it no longer holds `expected`: another writer got there first.
fn write_atomically(path: &Path, contents: &str, expected: Option<&str>) -> Result<()> {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
    let replaced = write_and_check(path, &tmp, contents, expected).and_then(|()| {
        fs::rename(&tmp, path).with_context(|| format!("failed to replace {}", path.display()))
    });
    if replaced.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    replaced
}

fn write_and_check(path: &Path, tmp: &Path, contents: &str, expected: Option<&str>) -> Result<()> {
    fs::write(tmp, contents).with_context(|| format!("failed to write {}", tmp.display()))?;
    match fs::metadata(path) {
        Ok(meta) => fs::set_permissions(tmp, meta.permissions())
            .with_context(|| format!("failed to set the permissions of {}", tmp.display()))?,
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
    if let Some(expected) = expected {
        let now = fs::read_to_string(path).with_context(|| format!("failed to read {}", path.display()))?;
        if now != expected {
            bail!("{} changed while it was being migrated", path.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config as `g-mesh init` wrote it before, with a comment and a
    /// table after the model line.
    const INIT_WRITTEN: &str = "# my project\n[plugin]\nidleTimeoutMinutes = 60\n\n[embedding]\nmodel = \
                                \"jina-embeddings-v2-base-code\"\n\n[daemon]\ncoreIdleTimeoutHours = 24\n";

    /// [`INIT_WRITTEN`] without its model line.
    const MIGRATED: &str =
        "# my project\n[plugin]\nidleTimeoutMinutes = 60\n\n[embedding]\n\n[daemon]\ncoreIdleTimeoutHours = 24\n";

    /// A project state directory holding `config.toml` with `text`.
    fn config_with(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn marked(config_path: &Path) -> bool {
        fs::read_to_string(marker_path(config_path))
            .is_ok_and(|text| text.lines().any(|line| line == EMBEDDING_MODEL_DEFAULT))
    }

    /// No temporary file of the atomic write is left beside the config.
    fn assert_no_temp_files(dir: &Path) {
        let left: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp."))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Exactly the line `init` wrote goes; every other byte stays, CRLF and
    /// a missing final newline included.
    #[test]
    fn exactly_the_init_written_line_is_removed() {
        assert_eq!(drop_old_default_model(INIT_WRITTEN).unwrap().as_deref(), Some(MIGRATED));
        assert_eq!(
            drop_old_default_model(&INIT_WRITTEN.replace('\n', "\r\n")).unwrap(),
            Some(MIGRATED.replace('\n', "\r\n"))
        );
        assert_eq!(
            drop_old_default_model("[embedding]\nmodel = \"jina-embeddings-v2-base-code\"")
                .unwrap()
                .as_deref(),
            Some("[embedding]\n")
        );
        assert_eq!(
            drop_old_default_model("[embedding]\n  model = \"jina-embeddings-v2-base-code\"  \n[x]\n")
                .unwrap()
                .as_deref(),
            Some("[embedding]\n[x]\n")
        );
    }

    /// The same line in another table is not the init-written one, and is
    /// kept beside the removed one.
    ///
    /// *Control:* drop the `table == "[embedding]"` condition in
    /// `drop_old_default_model` -> both lines match and nothing is removed.
    #[test]
    fn the_same_line_in_another_table_is_kept() {
        let text = "[x]\nmodel = \"jina-embeddings-v2-base-code\"\n\n[embedding]\nmodel = \
                    \"jina-embeddings-v2-base-code\"\n";
        assert_eq!(
            drop_old_default_model(text).unwrap().as_deref(),
            Some("[x]\nmodel = \"jina-embeddings-v2-base-code\"\n\n[embedding]\n")
        );
    }

    /// Every other form of a model setting is a choice, or not the line
    /// `init` wrote, and is left alone.
    #[test]
    fn every_other_form_is_left_alone() {
        for text in [
            "[embedding]\nmodel = \"g-mesh-coderankembed-ft\"\n",
            "[embedding]\nmodel = \"jina\"\n",
            "[embedding]\nmodel = \"jina-embeddings-v2-base-code\" # chosen\n",
            "[embedding]\n# model = \"jina-embeddings-v2-base-code\"\n",
            "[embedding]\nmodel = 'jina-embeddings-v2-base-code'\n",
            "[embedding]\nmodel=\"jina-embeddings-v2-base-code\"\n",
            "embedding.model = \"jina-embeddings-v2-base-code\"\n",
            "[embedding]\n",
            "[x]\nmodel = \"jina-embeddings-v2-base-code\"\n",
            "",
        ] {
            assert_eq!(drop_old_default_model(text).unwrap(), None, "{text:?}");
        }
        assert!(drop_old_default_model("[embedding]\nmodel = \"jina-embeddings-v2-base-code\"\nbroken =\n")
            .is_err());
    }

    /// The migration runs once per config: a model line written after it
    /// is the user's and survives every later read.
    ///
    /// *Control:* skip the marker check in `migrate` -> the second run
    /// removes the user's line.
    #[test]
    fn the_migration_runs_once_and_a_later_line_is_kept() {
        let (dir, path) = config_with(INIT_WRITTEN);
        migrate(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), MIGRATED);
        assert!(marked(&path));
        assert_no_temp_files(dir.path());

        fs::write(&path, INIT_WRITTEN).unwrap();
        migrate(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), INIT_WRITTEN, "the user's line must be kept");
    }

    /// A marker listing other migrations gains this one on its own line.
    #[test]
    fn the_marker_keeps_the_migrations_it_lists() {
        let (_dir, path) = config_with(INIT_WRITTEN);
        fs::write(marker_path(&path), "some-other-migration").unwrap();
        migrate(&path).unwrap();
        assert_eq!(
            fs::read_to_string(marker_path(&path)).unwrap(),
            format!("some-other-migration\n{EMBEDDING_MODEL_DEFAULT}\n")
        );
    }

    /// No config: nothing to migrate, nothing marked, no directory made.
    #[test]
    fn a_missing_config_is_not_marked() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("config.toml");
        migrate(&path).unwrap();
        assert!(!dir.path().join("state").exists());
    }

    /// A rewrite that fails is still marked, so the migration logs once and
    /// is not tried on every read; the file is left as it was.
    ///
    /// *Control:* `?` on the rewrite's result in `migrate` (mark only after
    /// a success) -> no marker.
    #[test]
    fn a_failed_rewrite_is_marked_and_leaves_the_file() {
        let broken = "[embedding]\nmodel = \"jina-embeddings-v2-base-code\"\nbroken =\n";
        let (_dir, path) = config_with(broken);
        migrate(&path).unwrap();
        assert!(marked(&path), "a failure must be marked");
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }

    /// A config changed between the migration's read and its rename keeps
    /// the other writer's content, and the rewrite fails.
    ///
    /// *Control:* drop the `expected` re-read in `write_and_check` -> the
    /// concurrent content is overwritten.
    #[test]
    fn a_config_changed_while_migrating_keeps_the_other_writers_content() {
        let (dir, path) = config_with(INIT_WRITTEN);
        let migrated = drop_old_default_model(INIT_WRITTEN).unwrap().unwrap();
        let concurrent = "[embedding]\nmodel = \"my-model\"\n";
        fs::write(&path, concurrent).unwrap();

        let err = write_atomically(&path, &migrated, Some(INIT_WRITTEN)).unwrap_err();
        assert!(format!("{err:#}").contains("changed while it was being migrated"), "{err:#}");
        assert_eq!(fs::read_to_string(&path).unwrap(), concurrent);
        assert_no_temp_files(dir.path());
    }

    /// A symlinked config is not replaced by a regular file: the link and
    /// its target stay as they were, and the migration is marked.
    ///
    /// *Control:* drop the symlink refusal in `rewrite` -> the link becomes
    /// a regular file.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_config_is_skipped_but_marked() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("shared.toml");
        fs::write(&target, INIT_WRITTEN).unwrap();
        let path = dir.path().join("config.toml");
        std::os::unix::fs::symlink(&target, &path).unwrap();

        migrate(&path).unwrap();
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_symlink(), "the link must stay a link");
        assert_eq!(fs::read_to_string(&target).unwrap(), INIT_WRITTEN);
        assert!(marked(&path));
    }

    /// The rewritten config keeps the original's permissions.
    ///
    /// *Control:* drop the `set_permissions` call in `write_and_check` ->
    /// the file takes the umask's mode.
    #[cfg(unix)]
    #[test]
    fn the_rewrite_keeps_the_configs_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = config_with(INIT_WRITTEN);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        migrate(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), MIGRATED);
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
