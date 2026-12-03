//! One-shot rewrites of a project's `config.toml`, run by
//! [`super::read_project_config`] before it parses the file.
//!
//! Each migration has a name; once it has run on a project, its name is a
//! line of the `config-migrations` file beside `config.toml`, and it never
//! runs there again, so a value the user writes afterwards is kept. A
//! migration that fails logs one line and leaves the file as it was; the
//! read goes on, so it never fails a start.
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

fn migrate(config_path: &Path) -> Result<()> {
    let marker = marker_path(config_path);
    let done = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", marker.display())),
    };
    if done.lines().any(|line| line.trim() == EMBEDDING_MODEL_DEFAULT) {
        return Ok(());
    }
    let text = match fs::read_to_string(config_path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("failed to read {}", config_path.display())),
    };
    if let Some(migrated) = drop_old_default_model(&text)? {
        write_atomically(config_path, &migrated)?;
    }
    let mut marked = done;
    if !marked.is_empty() && !marked.ends_with('\n') {
        marked.push('\n');
    }
    marked.push_str(EMBEDDING_MODEL_DEFAULT);
    marked.push('\n');
    write_atomically(&marker, &marked)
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

/// Writes `contents` to a temporary file beside `path`, then renames it
/// over `path`, so a reader sees the old file or the new one, never part.
fn write_atomically(path: &Path, contents: &str) -> Result<()> {
    let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = path.with_file_name(format!(".{name}.tmp.{}", std::process::id()));
    fs::write(&tmp, contents).with_context(|| format!("failed to write {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
        .with_context(|| format!("failed to replace {}", path.display()))
}
