//! tree-sitter-gdscript parsing.

use std::cell::RefCell;

thread_local! {
    static PARSER: RefCell<tree_sitter::Parser> = RefCell::new({
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_gdscript::LANGUAGE.into())
            .expect("tree-sitter-gdscript is ABI-compatible with the workspace's tree-sitter");
        parser
    });
}

/// `source` parsed with this thread's parser. `None` only on a cancellation
/// flag or a parse timeout, neither of which this plugin sets.
pub fn parse(source: &str) -> Option<tree_sitter::Tree> {
    PARSER.with(|parser| parser.borrow_mut().parse(source, None))
}

/// The source text `node` spans.
pub fn text<'s>(node: tree_sitter::Node, source: &'s str) -> &'s str {
    source.get(node.byte_range()).unwrap_or("")
}

/// `text` on one line: every run of whitespace becomes one space, and
/// leading and trailing whitespace is dropped.
pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A `string` literal's value, between its quotes; `None` for any other
/// node and for a literal with an escape, which no resource path needs.
pub fn string_value<'s>(node: tree_sitter::Node, source: &'s str) -> Option<&'s str> {
    if node.kind() != "string" {
        return None;
    }
    let raw = text(node, source);
    let value = ["\"\"\"", "'''", "\"", "'"].iter().find_map(|quote| {
        raw.strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
            .filter(|_| raw.len() >= 2 * quote.len())
    })?;
    (!value.contains('\\')).then_some(value)
}

/// The literal path of `preload("p")` or `load("p")`, with the string node:
/// a call to either with exactly one argument, a plain string.
pub fn resource_call<'t, 's>(
    node: tree_sitter::Node<'t>,
    source: &'s str,
) -> Option<(&'s str, tree_sitter::Node<'t>)> {
    if node.kind() != "call" {
        return None;
    }
    let callee = node.named_child(0)?;
    if callee.kind() != "identifier" || !matches!(text(callee, source), "preload" | "load") {
        return None;
    }
    let arguments = node.child_by_field_name("arguments")?;
    if arguments.named_child_count() != 1 {
        return None;
    }
    let argument = arguments.named_child(0)?;
    Some((string_value(argument, source)?, argument))
}

/// Whether `node`, a child of `parent`, is an identifier that may name a
/// global (a `class_name` or an autoload): not a member after a `.`, not a
/// name a declaration binds (parameter, `for` variable, enumerator,
/// Lua-style dictionary key). The parent is passed in because
/// `Node::parent` walks down from the root.
pub fn is_mention(node: tree_sitter::Node, parent: Option<tree_sitter::Node>) -> bool {
    if node.kind() != "identifier" {
        return false;
    }
    let Some(parent) = parent else { return true };
    let first_named = parent.named_child(0).is_some_and(|first| first.id() == node.id());
    match parent.kind() {
        "attribute" => first_named,
        "attribute_call" | "attribute_subscript" => false,
        "typed_parameter" | "default_parameter" | "typed_default_parameter" => !first_named,
        "for_statement" | "enumerator" | "pair" => {
            parent.child_by_field_name("left").is_none_or(|left| left.id() != node.id())
        }
        _ => true,
    }
}

/// The rightmost operand of `node`, a non-`as` binary operator or a unary
/// operator, descending nested ones. The grammar lifts the trailing segments
/// of an operand's chain (`a or m.g.f(c).h()`) out of the operator, so they
/// act on this operand.
pub fn lifted_operand(node: tree_sitter::Node) -> Option<tree_sitter::Node> {
    let mut operand = match node.kind() {
        "binary_operator" if crate::project::classes::binary_operator(node) != Some("as") => {
            node.child_by_field_name("right")?
        }
        "unary_operator" => node.named_child(0)?,
        _ => return None,
    };
    while let Some(inner) = lifted_operand_step(operand) {
        operand = inner;
    }
    Some(operand)
}

fn lifted_operand_step(node: tree_sitter::Node) -> Option<tree_sitter::Node> {
    match node.kind() {
        "binary_operator" if crate::project::classes::binary_operator(node) != Some("as") => {
            node.child_by_field_name("right")
        }
        "unary_operator" => node.named_child(0),
        _ => None,
    }
}

/// What an `extends` statement names.
pub enum Extends<'s, 't> {
    /// `extends "res://base.gd"` or `extends "base.gd"`.
    Path(&'s str, tree_sitter::Node<'t>),
    /// `extends Enemy` or `extends Enemy.Loot`, as its segments.
    Type(Vec<&'s str>, tree_sitter::Node<'t>),
}

/// The target of `statement`, an `extends_statement`.
pub fn extends_target<'s, 't>(statement: tree_sitter::Node<'t>, source: &'s str) -> Option<Extends<'s, 't>> {
    let target = statement.named_child(0)?;
    match target.kind() {
        "string" => Some(Extends::Path(string_value(target, source)?, target)),
        "type" => {
            let inner = target.named_child(0)?;
            let segments: Vec<&str> = match inner.kind() {
                "identifier" => vec![text(inner, source)],
                "attribute" => {
                    let mut cursor = inner.walk();
                    let parts: Vec<tree_sitter::Node> = inner.named_children(&mut cursor).collect();
                    if parts.iter().any(|part| part.kind() != "identifier") {
                        return None;
                    }
                    parts.iter().map(|part| text(*part, source)).collect()
                }
                _ => return None,
            };
            Some(Extends::Type(segments, target))
        }
        _ => None,
    }
}

/// What a resource path written in a script or a scene names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourcePath {
    /// A `.gd` file inside the index, as an index-relative path. It may not
    /// exist; core links an import onto it only if it does.
    Script(String),
    /// A `.tscn` file inside the index, as an index-relative path. It may
    /// not exist.
    Scene(String),
    /// A path that leaves the index root, or its Godot project.
    Outside,
    /// Neither a script nor a scene (`.png`, `.tres`), or a scheme this
    /// plugin does not resolve (`uid://`, `user://`).
    NotScript,
}

/// `spec`, written in the file `from` (index-relative), resolved: `res://p`
/// against `res_root`, the Godot project's directory (`""` for the index
/// root), and any other relative path against `from`'s directory.
pub fn resolve_resource(spec: &str, from: &str, res_root: &str) -> ResourcePath {
    let (base, rest) = match spec.strip_prefix("res://") {
        Some(rest) => (res_root, rest),
        None if spec.contains("://") => return ResourcePath::NotScript,
        None if spec.starts_with('/') => return ResourcePath::Outside,
        None => (from.rsplit_once('/').map_or("", |(dir, _)| dir), spec),
    };
    let lower = rest.to_ascii_lowercase();
    let kind: fn(String) -> ResourcePath = if lower.ends_with(".gd") {
        ResourcePath::Script
    } else if lower.ends_with(".tscn") {
        ResourcePath::Scene
    } else {
        return ResourcePath::NotScript;
    };
    match normalize(base, rest, res_root) {
        Some(path) => kind(path),
        None => ResourcePath::Outside,
    }
}

/// `rest` joined onto the directory `base`, `.` and `..` folded; `None` when
/// it leaves the index root or `res_root`.
fn normalize(base: &str, rest: &str, res_root: &str) -> Option<String> {
    let mut segments: Vec<&str> = base.split('/').filter(|segment| !segment.is_empty()).collect();
    for segment in rest.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            _ => segments.push(segment),
        }
    }
    let path = segments.join("/");
    is_under(&path, res_root).then_some(path)
}

/// Whether `path` is `dir` or below it; every path is below `""`.
pub fn is_under(path: &str, dir: &str) -> bool {
    dir.is_empty() || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'))
}
