//! The resolution facts of a [`ProjectContext`] ([`GdFacts`]) and what a
//! `project.godot` or `.gdignore` save changed ([`resolution_delta`]).
//!
//! A `project.godot` decides two things extraction reads: where the Godot
//! roots are (every `res://` path and the class table's scoping) and the
//! autoloads. A root that appears or vanishes re-roots files in ways no
//! narrower answer tracks, so it answers `Unknown`; a changed autoload
//! selects the scripts of its root that mention its name. A `.gdignore`
//! appearing or vanishing hides or shows scripts and their `class_name`s,
//! which also answers `Unknown`.

use std::collections::{BTreeMap, BTreeSet};

use g_mesh_plugin_sdk::wire::{PathScope, ResolutionDelta};
use serde::{Deserialize, Serialize};

use super::ProjectContext;

/// The facts' format. A blob of another version is unreadable, which answers
/// `Unknown`.
const FORMAT: u32 = 2;

/// What a [`ProjectContext`]'s extraction reads from `project.godot` files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GdFacts {
    format: u32,
    roots: Vec<String>,
    autoloads: BTreeMap<String, BTreeMap<String, Option<String>>>,
    ignored_dirs: Vec<String>,
}

impl GdFacts {
    /// The facts of `project`.
    pub fn of(project: &ProjectContext) -> Self {
        Self {
            format: FORMAT,
            roots: project.godot_roots().iter().cloned().collect(),
            autoloads: project.autoloads().clone(),
            ignored_dirs: project.ignored_dirs().iter().cloned().collect(),
        }
    }

    /// The opaque blob core stores.
    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("resolution facts always serialize")
    }

    /// The facts `blob` holds, or `None` for a blob of another format.
    pub fn decode(blob: &str) -> Option<Self> {
        serde_json::from_str::<Self>(blob).ok().filter(|facts| facts.format == FORMAT)
    }
}

/// What a `project.godot` save changed, `previous` being the facts the index
/// was built from and `project` the reloaded model: `Unknown` when the Godot
/// roots or the `.gdignore` directories differ or `previous` is unreadable, otherwise every script that
/// mentions an autoload added, removed or re-pointed in its root.
pub fn resolution_delta(previous: &str, project: &ProjectContext) -> ResolutionDelta {
    let Some(old) = GdFacts::decode(previous) else {
        return ResolutionDelta::Unknown {
            reason: "the previous resolution facts are unreadable".to_string(),
        };
    };
    let new = GdFacts::of(project);
    if old.roots != new.roots {
        return ResolutionDelta::Unknown { reason: "a Godot project root appeared or vanished".to_string() };
    }
    if old.ignored_dirs != new.ignored_dirs {
        return ResolutionDelta::Unknown { reason: "a .gdignore appeared or vanished".to_string() };
    }
    let empty = BTreeMap::new();
    let mut files: BTreeSet<&str> = BTreeSet::new();
    for root in old.autoloads.keys().chain(new.autoloads.keys()) {
        let before = old.autoloads.get(root).unwrap_or(&empty);
        let after = new.autoloads.get(root).unwrap_or(&empty);
        for name in before.keys().chain(after.keys()) {
            if before.get(name) != after.get(name) {
                files.extend(project.mentioning(root, name));
            }
        }
    }
    if files.is_empty() {
        return ResolutionDelta::Unchanged;
    }
    ResolutionDelta::Affected {
        files: files
            .into_iter()
            .map(|file| PathScope { under: file.to_string(), not_under: Vec::new() })
            .collect(),
        imports: Vec::new(),
    }
}
