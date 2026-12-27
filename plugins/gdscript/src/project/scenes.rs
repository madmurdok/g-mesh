//! Scenes in the project model: design note sections 9.4 and 9.5.
//!
//! A scene's [`SceneFacts`] are what other files' extraction reads of it:
//! which script each node carries, which scene each node instances, and its
//! base scene. A scene's connections are not facts: only its own extraction
//! reads them.

use std::collections::{BTreeMap, BTreeSet};

use super::ProjectContext;
use crate::syntax::{resolve_resource, ResourcePath};
use crate::tscn::Scene;

/// The most scene hops a node lookup follows.
const MAX_DEPTH: usize = 24;

/// What one node of a scene carries, its paths resolved and not yet
/// case-folded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeFacts {
    /// The script its `script =` line attaches.
    pub script: Option<String>,
    /// The scene its `instance=` instances.
    pub instance: Option<String>,
}

/// What one scene tells the model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SceneFacts {
    /// Each node that attaches a script or instances a scene, by its scene
    /// path (`"."` for the root).
    pub nodes: BTreeMap<String, NodeFacts>,
    /// The scene its root node instances: an inherited scene's base.
    pub base: Option<String>,
    /// Every script and scene path its ext_resources name, resolved,
    /// including paths that do not exist.
    pub paths: BTreeSet<String>,
}

impl SceneFacts {
    /// The facts of `scene`, the file `path` under the Godot root `res_root`.
    pub fn of(scene: &Scene, path: &str, res_root: &str) -> Self {
        let resolved = |id: &str| {
            let resource = scene.ext_resources.get(id)?;
            Some(resolve_resource(&resource.path, path, res_root))
        };
        let mut facts = Self::default();
        for resource in scene.ext_resources.values() {
            if let ResourcePath::Script(target) | ResourcePath::Scene(target) =
                resolve_resource(&resource.path, path, res_root)
            {
                facts.paths.insert(target);
            }
        }
        for node in &scene.nodes {
            let script = match node.script.as_ref().and_then(|(id, _)| resolved(id)) {
                Some(ResourcePath::Script(script)) => Some(script),
                _ => None,
            };
            let instance = match node.instance.as_deref().and_then(resolved) {
                Some(ResourcePath::Scene(instance)) => Some(instance),
                _ => None,
            };
            if node.path == "." {
                facts.base.clone_from(&instance);
            }
            // A node with neither resolves like a missing one, so storing it
            // would only make a plain node edit look like a facts change.
            if script.is_some() || instance.is_some() {
                facts.nodes.entry(node.path.clone()).or_insert(NodeFacts { script, instance });
            }
        }
        facts
    }
}

impl ProjectContext {
    /// The script of the node `node` of the scene `scene`, whose own facts
    /// are `own` (the model's facts for every other scene):
    ///
    /// 1. the node's own `script =` attachment, else, for an instance, the
    ///    root script of the instanced scene;
    /// 2. otherwise the node below the longest prefix of `node` that is an
    ///    instance, looked up in that instanced scene;
    /// 3. otherwise, in an inherited scene, the node looked up in its base.
    ///
    /// At most [`MAX_DEPTH`] scene hops, and a (scene, node) pair is visited
    /// once, so an instance or inheritance cycle ends.
    pub fn node_script(&self, scene: &str, own: &SceneFacts, node: &str) -> Option<String> {
        let mut visited = BTreeSet::new();
        self.node_script_at(scene, own, scene, node, &mut visited, 0)
    }

    fn node_script_at(
        &self,
        own_path: &str,
        own: &SceneFacts,
        scene: &str,
        node: &str,
        visited: &mut BTreeSet<(String, String)>,
        depth: usize,
    ) -> Option<String> {
        if depth > MAX_DEPTH || !visited.insert((scene.to_string(), node.to_string())) {
            return None;
        }
        let facts = match scene == own_path {
            true => own,
            false => self.scenes.get(scene)?,
        };
        let hop = |next: &str, node: &str, visited: &mut BTreeSet<(String, String)>| {
            let next = self.script_path(next).to_string();
            self.node_script_at(own_path, own, &next, node, visited, depth + 1)
        };
        if let Some(found) = facts.nodes.get(node) {
            if let Some(script) = &found.script {
                return Some(self.script_path(script).to_string());
            }
            if let Some(instance) = &found.instance {
                return hop(instance, ".", visited);
            }
        }
        let mut prefix = node;
        while let Some((head, _)) = prefix.rsplit_once('/') {
            prefix = head;
            if let Some(instance) = facts.nodes.get(prefix).and_then(|found| found.instance.as_deref()) {
                return hop(instance, &node[prefix.len() + 1..], visited);
            }
        }
        match (&facts.base, node) {
            (Some(base), node) if node != "." => hop(base, node, visited),
            _ => None,
        }
    }

    /// The scenes whose extraction reads a file of `selected`: the closure
    /// of "a scene names a selected script or scene in its `paths`". A
    /// scene never selects a script.
    pub(crate) fn scene_dependents(&self, selected: &BTreeSet<String>) -> BTreeSet<String> {
        let mut reached: BTreeSet<String> = BTreeSet::new();
        loop {
            let found: Vec<&String> = self
                .scenes
                .iter()
                .filter(|(scene, facts)| {
                    !selected.contains(scene.as_str())
                        && !reached.contains(scene.as_str())
                        && facts.paths.iter().any(|named| {
                            let named = self.script_path(named);
                            selected.contains(named) || reached.contains(named)
                        })
                })
                .map(|(scene, _)| scene)
                .collect();
            if found.is_empty() {
                return reached;
            }
            reached.extend(found.into_iter().cloned());
        }
    }
}
