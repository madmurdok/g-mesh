//! Picking up a language server installed after the engine failed to start,
//! without a daemon restart
//! ([ADR 0046](../../../docs/adr/0046-language-servers-provisioned-on-command.md)).
//!
//! The SDK runs a plugin's engine factory once; when it fails (no server to
//! resolve) the language stays structural for the process's life.
//! [`reresolving`] wraps a plugin's engine builder so that a failed build
//! becomes an engine that answers each pass incomplete with the build's error,
//! and builds again on a pass that finds the watched directories changed: the
//! managed servers directory and its direct children (where
//! `g-mesh servers install` renames a finished version into place), plus any
//! the plugin names (rustup's toolchain `bin` directories for Rust). A pass
//! with nothing changed costs a few `read_dir`s and `stat`s; nothing is
//! ever downloaded here.

use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use anyhow::Result;
use g_mesh_plugin_sdk::{RelPath, SdkIndex, SemanticAnswer, SemanticEngine, SemanticEngineFactory};
use g_mesh_wire::FileChangeDiff;

use crate::resolve::servers_dir;

/// A plugin's engine builder: the body its factory would have been.
pub type EngineBuilder = fn(&Path) -> Result<Box<dyn SemanticEngine>>;

/// The factory for `language`'s `build`: its engine when it builds, else an
/// engine that builds again once the managed servers directory, or a
/// directory `also_watched` returns, has changed. `also_watched` is called at
/// each check, so a directory that appears later is seen.
pub fn reresolving(
    language: &'static str,
    build: EngineBuilder,
    also_watched: fn() -> Vec<PathBuf>,
) -> SemanticEngineFactory {
    Box::new(move |root: &Path| {
        // Taken before the build, so an install that lands during it is a
        // change the next pass sees.
        let stamp = Stamp::now(also_watched);
        match build(root) {
            Ok(engine) => Ok(engine),
            Err(err) => {
                g_mesh_plugin_sdk::log_line!(
                    "[{language}] the semantic engine could not be started ({err:#}) - answering \
                     structurally until a language server is installed (`g-mesh servers install`)"
                );
                Ok(Box::new(Awaiting {
                    language,
                    root: root.to_path_buf(),
                    build,
                    also_watched,
                    stamp,
                    failure: failure(&err),
                    engine: None,
                    deadline: None,
                }) as Box<dyn SemanticEngine>)
            }
        }
    })
}

/// The reason every pass reports while no engine runs; the same words the
/// SDK uses for a failed factory.
fn failure(err: &anyhow::Error) -> String {
    format!("the semantic engine could not be started: {err:#}")
}

/// The modification times of the watched directories (`None`: absent), and
/// the entries of the server directories and of the directories the plugin
/// names: an install within the same second as the last stamp leaves the
/// times unchanged on a filesystem with one-second times, but not the
/// entries.
#[derive(Debug, PartialEq, Eq)]
struct Stamp {
    times: Vec<(PathBuf, Option<SystemTime>)>,
    entries: Vec<PathBuf>,
}

impl Stamp {
    fn now(also_watched: fn() -> Vec<PathBuf>) -> Self {
        let mut dirs = Vec::new();
        let mut entries = Vec::new();
        if let Some(root) = servers_dir() {
            for server in non_dot_children(&root) {
                entries.extend(non_dot_children(&server));
                dirs.push(server);
            }
            dirs.push(root);
        }
        for dir in also_watched() {
            entries.extend(non_dot_children(&dir));
            dirs.push(dir);
        }
        dirs.sort();
        entries.sort();
        let times = dirs
            .into_iter()
            .map(|dir| {
                let modified = std::fs::metadata(&dir).and_then(|meta| meta.modified()).ok();
                (dir, modified)
            })
            .collect();
        Self { times, entries }
    }
}

/// The entries of `dir` whose name does not start with `.`; none when it
/// cannot be read.
fn non_dot_children(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .map(|entry| entry.path())
        .collect()
}

/// The engine a failed build stands in with.
struct Awaiting {
    language: &'static str,
    root: PathBuf,
    build: EngineBuilder,
    also_watched: fn() -> Vec<PathBuf>,
    stamp: Stamp,
    failure: String,
    engine: Option<Box<dyn SemanticEngine>>,
    /// Core's deadline for the next pass, handed to an engine built later.
    deadline: Option<Instant>,
}

impl Awaiting {
    /// The built engine, building it first when the watched directories
    /// changed since the last attempt.
    fn engine(&mut self) -> Option<&mut Box<dyn SemanticEngine>> {
        if self.engine.is_none() {
            let now = Stamp::now(self.also_watched);
            if now != self.stamp {
                self.stamp = now;
                match (self.build)(&self.root) {
                    Ok(mut engine) => {
                        g_mesh_plugin_sdk::log_line!(
                            "[{}] the language servers on disk changed - the semantic engine is built now",
                            self.language
                        );
                        engine.set_pass_deadline(self.deadline);
                        self.engine = Some(engine);
                    }
                    Err(err) => {
                        g_mesh_plugin_sdk::log_line!(
                            "[{}] the language servers on disk changed, but the semantic engine still \
                             could not be started ({err:#})",
                            self.language
                        );
                        self.failure = failure(&err);
                    }
                }
            }
        }
        self.engine.as_mut()
    }
}

impl SemanticEngine for Awaiting {
    fn answer(&mut self, files: &[RelPath], index: &SdkIndex) -> Result<SemanticAnswer> {
        match self.engine() {
            Some(engine) => engine.answer(files, index),
            None => Ok(SemanticAnswer::incomplete_because(FileChangeDiff::default(), self.failure.clone())),
        }
    }

    fn workspace_changed(&mut self) {
        if let Some(engine) = self.engine.as_mut() {
            engine.workspace_changed();
        }
    }

    fn prepare(&mut self) {
        if let Some(engine) = self.engine() {
            engine.prepare();
        }
    }

    fn set_pass_deadline(&mut self, deadline: Option<Instant>) {
        self.deadline = deadline;
        if let Some(engine) = self.engine.as_mut() {
            engine.set_pass_deadline(deadline);
        }
    }
}

#[cfg(test)]
mod tests;
