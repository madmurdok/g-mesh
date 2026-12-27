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
