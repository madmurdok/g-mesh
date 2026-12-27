//! Godot's text scene format (`.tscn`): design note section 9.3.
//!
//! A hand scanner over lines that reads only what the plugin draws edges
//! from: `[ext_resource]` ids and paths, each `[node]`'s scene path,
//! `instance=` and `script =` line, and each `[connection]`. Every other
//! section and property is skipped without being stored.
//!
//! A line starting with `[` is a section header only outside a property
//! value: the scanner tracks open strings (with `\"` and `\\` escapes) and
//! open `[`/`{`/`(` outside strings, so a multi-line string or dictionary
//! cannot forge a header. The scan has no recursion; a value left open at the
//! end of the file stops it there, keeping what was read before, and a
//! malformed header drops only its own record.

use std::collections::BTreeMap;

/// A value's place in the source: a 0-based line and byte columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

/// An `[ext_resource]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtResource {
    /// Its `type` (`Script`, `PackedScene`); `""` when absent.
    pub kind: String,
    /// Its `path`, as written.
    pub path: String,
    /// Where the `path` value is written.
    pub path_at: Span,
}

/// A `[node]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneNode {
    /// Its path in the scene: `"."` for the root, `name` under the root,
    /// else `parent/name`.
    pub path: String,
    /// The ext_resource id of its `instance=`.
    pub instance: Option<String>,
    /// The ext_resource id of its `script = ExtResource("..")` line, and
    /// where that value is written.
    pub script: Option<(String, Span)>,
}

/// A `[connection]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub signal: String,
    pub signal_at: Span,
    /// The emitting node's path.
    pub from: String,
    /// The receiving node's path.
    pub to: String,
    pub method: String,
    pub method_at: Span,
}

/// What a scene file says, as far as the plugin reads it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scene {
    /// Each `[ext_resource]` by its `id`.
    pub ext_resources: BTreeMap<String, ExtResource>,
    /// Every `[node]`, in source order.
    pub nodes: Vec<SceneNode>,
    pub connections: Vec<Connection>,
}

impl Scene {
    /// The root node: the first node with no `parent`.
    pub fn root(&self) -> Option<&SceneNode> {
        self.nodes.iter().find(|node| node.path == ".")
    }
}

/// The first malformed spot of a scene: a 1-based line and what is wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Malformed {
    pub line: usize,
    pub reason: &'static str,
}

/// The section a property line belongs to.
enum Section {
    /// A `[node]`, by its index in `Scene::nodes`.
    Node(usize),
    Other,
}

/// `source` scanned into its [`Scene`], and its first malformed spot.
pub fn parse(source: &str) -> (Scene, Option<Malformed>) {
    let mut scene = Scene::default();
    let mut malformed: Option<Malformed> = None;
    let mut note = |line: usize, reason: &'static str| {
        malformed.get_or_insert(Malformed { line: line + 1, reason });
    };
    let mut value = ValueState::default();
    let mut section = Section::Other;
    for (index, raw) in source.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if !value.is_open() {
            let indent = line.len() - line.trim_start().len();
            if line[indent..].starts_with('[') {
                section = Section::Other;
                match header(line, indent) {
                    Some(header) => match record(&mut scene, header, index) {
                        Ok(Some(node)) => section = Section::Node(node),
                        Ok(None) => {}
                        Err(reason) => note(index, reason),
                    },
                    None => note(index, "a section header without its closing `]`"),
                }
                continue;
            }
            if let Section::Node(node) = section {
                if let Some(script) = script_property(line) {
                    scene.nodes[node].script.get_or_insert((script.0, Span { line: index, ..script.1 }));
                }
            }
        }
        value.scan(line, index);
    }
    if let Some(opened) = value.opened_at() {
        note(opened, "a value left open at the end of the file");
    }
    (scene, malformed)
}

/// Whether the scan is inside a property value that spans lines.
#[derive(Default)]
struct ValueState {
    in_string: bool,
    depth: usize,
    /// The line the open value started on.
    opened: Option<usize>,
}

impl ValueState {
    fn is_open(&self) -> bool {
        self.in_string || self.depth > 0
    }

    fn opened_at(&self) -> Option<usize> {
        self.is_open().then_some(self.opened).flatten()
    }

    fn scan(&mut self, line: &str, index: usize) {
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            let was_open = self.is_open();
            if self.in_string {
                match c {
                    '\\' => {
                        chars.next();
                    }
                    '"' => self.in_string = false,
                    _ => {}
                }
            } else {
                match c {
                    '"' => self.in_string = true,
                    '[' | '{' | '(' => self.depth += 1,
                    ']' | '}' | ')' => self.depth = self.depth.saturating_sub(1),
                    _ => {}
                }
            }
            if !was_open && self.is_open() {
                self.opened = Some(index);
            }
        }
    }
}

/// One header value.
#[derive(Debug, Clone)]
struct Value {
    /// A quoted string's content (unescaped), the quoted argument of a call
    /// (`ExtResource("1")`), or the raw text of a bare token or list.
    text: String,
    at: Span,
}

/// A section header `[tag key=value ...]`.
struct Header {
    tag: String,
    values: Vec<(String, Value)>,
}

impl Header {
    fn get(&self, key: &str) -> Option<&Value> {
        self.values.iter().find(|(name, _)| name == key).map(|(_, value)| value)
    }

    fn text(&self, key: &str) -> Option<String> {
        self.get(key).map(|value| value.text.clone())
    }
}

/// The header on `line`, whose `[` is at byte `start`; `None` when it does
/// not close on this line.
fn header(line: &str, start: usize) -> Option<Header> {
    let bytes = line.as_bytes();
    let mut at = start + 1;
    let tag_start = at;
    while at < bytes.len() && !bytes[at].is_ascii_whitespace() && bytes[at] != b']' {
        at += 1;
    }
    let tag = line[tag_start..at].to_string();
    let mut values = Vec::new();
    loop {
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        match bytes.get(at) {
            None => return None,
            Some(b']') => return Some(Header { tag, values }),
            Some(_) => {}
        }
        let key_start = at;
        while at < bytes.len() && bytes[at] != b'=' && bytes[at] != b']' && !bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let key = line[key_start..at].to_string();
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        if bytes.get(at) != Some(&b'=') {
            // A bare word with no value: skipped.
            continue;
        }
        at += 1;
        while at < bytes.len() && bytes[at].is_ascii_whitespace() {
            at += 1;
        }
        let (value, next) = header_value(line, at)?;
        at = next;
        values.push((key, value));
    }
}

/// The value starting at byte `at` of `line`, and the byte after it.
fn header_value(line: &str, at: usize) -> Option<(Value, usize)> {
    let bytes = line.as_bytes();
    match bytes.get(at)? {
        b'"' => {
            let (text, end) = quoted(line, at)?;
            Some((Value { text, at: Span { line: 0, start: at + 1, end: end - 1 } }, end))
        }
        b'[' | b'{' | b'(' => {
            let end = balanced_end(line, at)?;
            Some((Value { text: line[at..end].to_string(), at: Span { line: 0, start: at, end } }, end))
        }
        _ => {
            let mut end = at;
            while bytes.get(end).is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') {
                end += 1;
            }
            if bytes.get(end) == Some(&b'(') {
                let close = balanced_end(line, end)?;
                let inner = line[end + 1..close - 1].trim();
                let text = match inner.starts_with('"') {
                    true => quoted(inner, 0).map(|(text, _)| text).unwrap_or_default(),
                    false => inner.to_string(),
                };
                return Some((Value { text, at: Span { line: 0, start: at, end: close } }, close));
            }
            while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b']' {
                end += 1;
            }
            Some((Value { text: line[at..end].to_string(), at: Span { line: 0, start: at, end } }, end))
        }
    }
}

/// The unescaped content of the string whose opening quote is at byte `at`,
/// and the byte after its closing quote; `None` when it does not close.
fn quoted(line: &str, at: usize) -> Option<(String, usize)> {
    let mut text = String::new();
    let mut chars = line[at + 1..].char_indices();
    while let Some((offset, c)) = chars.next() {
        match c {
            '\\' => {
                let (_, escaped) = chars.next()?;
                text.push(escaped);
            }
            '"' => return Some((text, at + 1 + offset + 1)),
            _ => text.push(c),
        }
    }
    None
}

/// The byte after the bracket matching the one at byte `at`, skipping
/// strings; `None` when it does not close on this line.
fn balanced_end(line: &str, at: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut chars = line[at..].char_indices();
    while let Some((offset, c)) = chars.next() {
        if in_string {
            match c {
                '\\' => {
                    chars.next();
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '[' | '{' | '(' => depth += 1,
            ']' | '}' | ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at + offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Stores `header`'s record, written on line `index`. Returns the index of
/// a new node (its `script =` line may follow), or why the record was
/// dropped.
fn record(scene: &mut Scene, header: Header, index: usize) -> Result<Option<usize>, &'static str> {
    let on_line = |value: &Value| Span { line: index, ..value.at };
    match header.tag.as_str() {
        "ext_resource" => {
            let (Some(id), Some(path)) = (header.text("id"), header.get("path")) else {
                return Err("an [ext_resource] without its `id` or `path`");
            };
            let resource = ExtResource {
                kind: header.text("type").unwrap_or_default(),
                path: path.text.clone(),
                path_at: on_line(path),
            };
            scene.ext_resources.insert(id, resource);
            Ok(None)
        }
        "node" => {
            let Some(name) = header.text("name") else { return Err("a [node] without its `name`") };
            let path = match header.text("parent").as_deref() {
                None => ".".to_string(),
                Some(".") => name,
                Some(parent) => format!("{parent}/{name}"),
            };
            let instance = header.text("instance");
            scene.nodes.push(SceneNode { path, instance, script: None });
            Ok(Some(scene.nodes.len() - 1))
        }
        "connection" => {
            let (Some(signal), Some(from), Some(to), Some(method)) =
                (header.get("signal"), header.text("from"), header.text("to"), header.get("method"))
            else {
                return Err("a [connection] without its `signal`, `from`, `to` or `method`");
            };
            scene.connections.push(Connection {
                signal: signal.text.clone(),
                signal_at: on_line(signal),
                from,
                to,
                method: method.text.clone(),
                method_at: on_line(method),
            });
            Ok(None)
        }
        _ => Ok(None),
    }
}

/// The ext_resource id of a `script = ExtResource("id")` line, and where its
/// value is written (line 0: the caller sets it).
fn script_property(line: &str) -> Option<(String, Span)> {
    let (key, _) = line.split_once('=')?;
    if key.trim() != "script" {
        return None;
    }
    let after = key.len() + 1;
    let start = after + (line[after..].len() - line[after..].trim_start().len());
    let (value, end) = header_value(line, start)?;
    if !line[start..end].starts_with("ExtResource") || value.text.is_empty() {
        return None;
    }
    Some((value.text, Span { line: 0, start, end }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes(scene: &Scene) -> Vec<(&str, Option<&str>, Option<&str>)> {
        scene
            .nodes
            .iter()
            .map(|node| {
                (
                    node.path.as_str(),
                    node.instance.as_deref(),
                    node.script.as_ref().map(|(id, _)| id.as_str()),
                )
            })
            .collect()
    }

    #[test]
    fn ext_resources_of_both_id_styles_and_their_path_spans() {
        let source = "[gd_scene load_steps=3 format=3 uid=\"uid://abc\"]\n\n\
            [ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1_ab12c\"]\n\
            [ext_resource type=\"PackedScene\" uid=\"uid://x\" path=\"res://b.tscn\" id=\"2\"]\n\
            [ext_resource path=\"res://c.png\" type=\"Texture2D\" id=3]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        assert_eq!(scene.ext_resources.len(), 3);
        let first = &scene.ext_resources["1_ab12c"];
        assert_eq!((first.kind.as_str(), first.path.as_str()), ("Script", "res://a.gd"));
        let at = first.path_at;
        assert_eq!(at.line, 2);
        assert_eq!(&source.split('\n').nth(2).unwrap()[at.start..at.end], "res://a.gd");
        assert_eq!(scene.ext_resources["2"].path, "res://b.tscn");
        assert_eq!(scene.ext_resources["3"].kind, "Texture2D");
    }

    #[test]
    fn node_paths_for_the_root_a_child_and_a_grandchild() {
        let source = "[node name=\"Root\" type=\"Control\"]\n\
            [node name=\"Child\" type=\"Control\" parent=\".\"]\n\
            [node name=\"Grand\" type=\"Label\" parent=\"Child\"]\n\
            [node name=\"Deep\" type=\"Label\" parent=\"Child/Grand\"]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        let paths: Vec<&str> = scene.nodes.iter().map(|node| node.path.as_str()).collect();
        assert_eq!(paths, [".", "Child", "Child/Grand", "Child/Grand/Deep"]);
        assert_eq!(scene.root().map(|node| node.path.as_str()), Some("."));
    }

    #[test]
    fn a_script_line_binds_to_the_node_above_it_and_an_instance_id_is_kept() {
        let source = "[node name=\"Root\" type=\"Control\"]\n\
            script = ExtResource(\"1_a\")\n\
            \n\
            [node name=\"Plain\" type=\"Label\" parent=\".\"]\n\
            text = \"x\"\n\
            \n\
            [node name=\"Row\" parent=\".\" instance=ExtResource(\"2_b\")]\n\
            \n\
            [node name=\"Late\" type=\"Label\" parent=\".\"]\n\
            script = ExtResource(\"3\")\n";
        let (scene, _) = parse(source);
        assert_eq!(
            nodes(&scene),
            [
                (".", None, Some("1_a")),
                ("Plain", None, None),
                ("Row", Some("2_b"), None),
                ("Late", None, Some("3"))
            ]
        );
        let (id, at) = scene.nodes[0].script.clone().unwrap();
        assert_eq!(id, "1_a");
        assert_eq!(at.line, 1);
        assert_eq!(&source.split('\n').nth(1).unwrap()[at.start..at.end], "ExtResource(\"1_a\")");
    }

    #[test]
    fn a_script_line_after_a_non_node_section_binds_to_no_node() {
        let source = "[node name=\"Root\" type=\"Control\"]\n[sub_resource type=\"X\" id=\"s\"]\nscript = ExtResource(\"1\")\n";
        let (scene, _) = parse(source);
        assert_eq!(nodes(&scene), [(".", None, None)]);
    }

    #[test]
    fn a_connection_keeps_its_fields_and_the_method_span() {
        let source = "[connection signal=\"gui_input\" from=\"Status\" to=\".\" method=\"_on_gui_input\" binds= [7] flags=18]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        let [connection] = scene.connections.as_slice() else { panic!("{scene:?}") };
        assert_eq!(
            (connection.signal.as_str(), connection.from.as_str(), connection.to.as_str()),
            ("gui_input", "Status", ".")
        );
        assert_eq!(connection.method, "_on_gui_input");
        let at = connection.method_at;
        assert_eq!(&source[at.start..at.end], "_on_gui_input");
    }

    #[test]
    fn a_bracket_line_inside_a_multi_line_string_is_not_a_header() {
        let source = "[node name=\"A\" type=\"Label\"]\n\
            text = \"one\n\
            [node name=\\\"Forged\\\" parent=\\\".\\\"]\n\
            [connection signal=\\\"s\\\" from=\\\".\\\" to=\\\".\\\" method=\\\"m\\\"]\n\
            \"\n\
            [node name=\"B\" type=\"Label\" parent=\".\"]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        assert_eq!(nodes(&scene), [(".", None, None), ("B", None, None)]);
        assert!(scene.connections.is_empty());
    }

    #[test]
    fn a_bracket_line_inside_a_multi_line_dictionary_is_not_a_header() {
        let source = "[node name=\"A\" type=\"Label\"]\n\
            metadata/x = {\n\
            \"a\": 1,\n\
            [node name=\"Forged\" parent=\".\"]\n\
            [connection signal=\"s\" from=\".\" to=\".\" method=\"m\"]\n\
            }\n\
            script = ExtResource(\"1\")\n\
            [node name=\"B\" type=\"Label\" parent=\".\"]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        assert_eq!(nodes(&scene), [(".", None, Some("1")), ("B", None, None)]);
        assert!(scene.connections.is_empty());
    }

    #[test]
    fn an_escaped_quote_and_backslash_do_not_end_a_string_early() {
        // `\\` ends the escape, so the quote after it closes the string; `\"` does not.
        let source = "[node name=\"A\" type=\"Label\"]\n\
            text = \"a \\\" b\n\
            [node name=\"Forged1\" parent=\".\"]\n\
            c\"\n\
            other = \"back \\\\\"\n\
            [node name=\"B\" parent=\".\"]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        assert_eq!(nodes(&scene), [(".", None, None), ("B", None, None)]);
    }

    #[test]
    fn a_value_left_open_at_the_end_keeps_the_records_before_it() {
        let source = "[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1\"]\n\
            [node name=\"A\" type=\"Label\"]\n\
            script = ExtResource(\"1\")\n\
            text = \"never closed\n\
            [node name=Forged parent=.]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(scene.ext_resources.len(), 1);
        assert_eq!(nodes(&scene), [(".", None, Some("1"))]);
        let malformed = malformed.expect("an open value is malformed");
        assert_eq!(malformed.line, 4);
    }

    #[test]
    fn an_open_dictionary_at_the_end_is_malformed() {
        let (scene, malformed) = parse("[node name=\"A\" type=\"Label\"]\nmetadata/x = {\n\"a\": 1,\n");
        assert_eq!(scene.nodes.len(), 1);
        assert_eq!(malformed.map(|malformed| malformed.line), Some(2));
    }

    #[test]
    fn a_malformed_header_drops_only_its_own_record() {
        let source = "[node name=\"A\" type=\"Label\"]\n\
            [ext_resource type=\"Script\" id=\"1\"]\n\
            [node type=\"Label\" parent=\".\"]\n\
            [connection signal=\"s\" from=\".\" to=\".\"]\n\
            [node name=\"Unclosed\" parent=\".\"\n\
            [node name=\"B\" parent=\".\"]\n";
        let (scene, malformed) = parse(source);
        assert_eq!(nodes(&scene), [(".", None, None), ("B", None, None)]);
        assert!(scene.ext_resources.is_empty() && scene.connections.is_empty());
        assert_eq!(malformed.map(|malformed| malformed.line), Some(2));
    }

    #[test]
    fn crlf_line_endings_and_unknown_sections_are_read() {
        let source = "[gd_scene format=3]\r\n[ext_resource type=\"Script\" path=\"res://a.gd\" id=\"1\"]\r\n[sub_resource type=\"X\" id=\"s\"]\r\nv = PackedByteArray(1, 2)\r\n[node name=\"A\" type=\"Label\"]\r\nscript = ExtResource(\"1\")\r\n";
        let (scene, malformed) = parse(source);
        assert_eq!(malformed, None);
        assert_eq!(scene.ext_resources["1"].path, "res://a.gd");
        assert_eq!(nodes(&scene), [(".", None, Some("1"))]);
    }

    #[test]
    fn garbage_and_empty_input_do_not_panic() {
        for source in [
            "",
            "[",
            "[]",
            "]]]",
            "[node",
            "\"",
            "{{{",
            "[node name=\"",
            "script =",
            "\u{feff}[node name=\"é\"]",
        ] {
            let _ = parse(source);
        }
    }
}
