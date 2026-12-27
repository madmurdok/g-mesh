//! A scene's edges: design note section 9.4.
//!
//! A scene is its `File` node alone, the source of every edge:
//!
//! ```text
//! [node ...] script = ExtResource("1")    # IMPORTS to the script's file, and
//!                                         #   REFERENCES to its script class
//! [node ... instance=ExtResource("2")]    # IMPORTS to the instanced scene
//! [connection signal=S from=F to=T method=M]
//!                                         # REFERENCES to M, a function of T's
//!                                         #   script class or its extends chain,
//!                                         #   and to S, a signal of F's
//! ```
//!
//! A node's script is found through instanced and base scenes
//! ([`ProjectContext::node_script`]). A handler or signal no project script
//! declares (an engine method or signal, a stale connection) draws nothing.
//! Every target is in another file, so every edge is onto a placeholder.

use g_mesh_plugin_sdk::wire::{EdgeKind, PlaceholderTarget, Range};
use g_mesh_plugin_sdk::{log_line, CharColumns, GraphEmitter, PlaceholderKind};

use super::bodies::{remote_class, remote_member};
use super::imports::file_import;
use super::types::{ClassRef, Resolver};
use crate::project::classes::MemberKind;
use crate::project::{ProjectContext, ScriptFacts};
use crate::syntax::ResourcePath;
use crate::tscn::{self, Span};
use crate::LANGUAGE;

/// Emits every edge of the scene `path`, and marks it as having syntax
/// errors when its source is malformed.
pub(super) fn emit_scene(
    emitter: &mut GraphEmitter,
    columns: &CharColumns,
    project: &ProjectContext,
    path: &str,
    source: &str,
) {
    let (scene, malformed) = tscn::parse(source);
    let own = project.scene_facts(path, source);
    let no_facts = ScriptFacts::default();
    let resolver = Resolver::new(project, path, &no_facts);
    let file = emitter.file_id().to_string();
    let range = |span: Span| columns.range((span.line, span.start), (span.line, span.end));
    let mut unresolved_uids = 0usize;
    for resource in scene.ext_resources.values() {
        if resource.path.starts_with("uid://") {
            unresolved_uids += 1;
        }
    }
    for node in &scene.nodes {
        let resource = |id: &str| {
            let resource = scene.ext_resources.get(id)?;
            Some((resource, project.resolve_resource(&resource.path, path)))
        };
        if let Some((id, at)) = &node.script {
            if let Some((resource, ResourcePath::Script(script))) = resource(id) {
                file_import(emitter, &script, &resource.path, range(resource.path_at));
                let (name, target) = remote_class(&resolver, &ClassRef::script_class(&script));
                reference(emitter, &file, &name, target, range(*at));
            }
        }
        if let Some((resource, ResourcePath::Scene(instanced))) = node.instance.as_deref().and_then(resource)
        {
            file_import(emitter, &instanced, &resource.path, range(resource.path_at));
        }
    }
    for connection in &scene.connections {
        let member = |node: &str, name: &str, wanted: fn(MemberKind) -> bool| {
            let script = project.node_script(path, &own, node)?;
            resolver
                .find_member(&ClassRef::script_class(&script), name)
                .filter(|found| wanted(found.member.kind))
        };
        if let Some(found) = member(&connection.to, &connection.method, MemberKind::is_function) {
            let (name, target) = remote_member(&resolver, &found);
            reference(emitter, &file, &name, target, range(connection.method_at));
        }
        if let Some(found) = member(&connection.from, &connection.signal, |kind| kind == MemberKind::Signal) {
            let (name, target) = remote_member(&resolver, &found);
            reference(emitter, &file, &name, target, range(connection.signal_at));
        }
    }
    if let Some(malformed) = &malformed {
        emitter.mark_syntax_errors();
        log_line!("[{LANGUAGE}] {path}:{}: {}; kept the records before it", malformed.line, malformed.reason);
    }
    if unresolved_uids > 0 {
        log_line!("[{LANGUAGE}] {path}: {unresolved_uids} uid:// resource path(s) not resolved");
    }
}

/// A `REFERENCES` edge from the scene's `File` node onto a placeholder.
fn reference(emitter: &mut GraphEmitter, file: &str, name: &str, target: PlaceholderTarget, range: Range) {
    let to = emitter.placeholder(PlaceholderKind::PendingSymbol, name, target, range);
    emitter.placeholder_edge(EdgeKind::References, file, &to);
}
