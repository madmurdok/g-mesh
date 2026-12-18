//! The text a symbol is embedded as: its doc comment trimmed to its prose
//! outline (the `structured` form), then its signature. Why this form and
//! not the whole doc comment is ADR 0012
//! (`docs/adr/0012-embedded-text-structured.md`).
//!
//! [`text_to_embed`] is the one function production embeds with, and the
//! eval harness's `structured` text form calls it too, so the two cannot
//! drift. [`full_text`] is the untrimmed layout, kept for the eval's `full`
//! and `first-paragraph` forms and as the fallback below.
//!
//! [`structured_doc`] is deterministic and purely syntactic: no model, no
//! network. The input is a stored doc comment (comment markers already
//! stripped by the indexer); the rules apply in this order:
//!
//! 1. **Fenced code** - a line whose trimmed text starts with ` ``` ` or
//!    `~~~` opens a fence, the next line starting with the same marker closes
//!    it; both and everything between are dropped (an unclosed fence runs to
//!    the end). The fence also ends the paragraph it sits in.
//! 2. **Paragraphs** - what is left is split at whitespace-only lines. A
//!    Markdown ATX heading (a line starting, unindented, with 1-6 `#` and a
//!    space) is always a paragraph of its own, even with no blank line
//!    around it.
//! 3. **Dropped sections** - a heading whose text (lowercased, trailing `:`
//!    removed) is in [`DROPPED_SECTIONS`] (`# Arguments`, `# Returns`,
//!    `# Errors`, `# Panics`, `# Examples`, ...) is dropped together with
//!    every paragraph after it, up to the next heading of the same or a
//!    higher level. A paragraph whose first line is one such name alone
//!    followed by `:` or `::` (Google-style `Args:`, `Raises:`; reST
//!    `Usage::`, `Example:`) is dropped whole.
//! 4. **Code paragraphs** - a paragraph whose every non-blank line is
//!    indented by a tab or four spaces (Markdown/Go/reST indented code) and
//!    whose first line is not a list item, or whose first line starts with
//!    `>>>` (a Python doctest), is dropped. Indented list continuations are
//!    not code: their paragraph starts with the list marker.
//! 5. **Tag and field lists** - inside a paragraph, a line starting with
//!    `@` and a letter (JSDoc `@param`, `@returns`, `@throws`, ...) or with
//!    a reST field (`:param x:`, `:rtype:`, `:raises E:`) is dropped with
//!    every line after it in that paragraph: the lines that follow a tag are
//!    its continuation or further tags.
//! 6. **Link-only lines** - a Markdown reference definition
//!    (`` [`Foo`]: https://... ``) or a line that is one URL, optionally in
//!    `<>` and optionally after `See:`/`See`, is dropped.
//! 7. **Short prose** - of the paragraphs still standing, headings are kept,
//!    the first prose paragraph is kept whole (the summary), and every later
//!    one is kept only when it is at most [`SHORT_PARAGRAPH_CHARS`]
//!    characters long.
//!
//! Kept paragraphs are rejoined with a blank line, in their original order.
//!
//! # What is not embedded
//!
//! [`node_text`] decides whether a node gets a vector at all; the text it
//! embeds as is always [`text_to_embed`]'s. It refuses a node
//! [`is_noise`] calls name-only noise: no doc comment, a signature whose
//! only identifier (keywords aside) is the node's own name, and the node is
//! a module declaration (`pub mod x`) or a test (a test file, a `test`/`Test`
//! name, or a Rust inline `tests` module). Such a text says nothing the name
//! does not. A filtered node keeps every structural answer; it is absent only
//! from `search_code`. Why this rule and not body size or all name-only
//! nodes: `docs/design/GM-437-embedding-noise-filter.md`.
//!
//! It also refuses every node of a generated file (`EmbedInput::generated`,
//! a `Code generated ... DO NOT EDIT` or `@generated` header), kept in the
//! graph the same way: `docs/design/GM-646-skip-generated-files.md`.

/// The "short prose" cap: a paragraph after the first is kept only when its
/// text (lines joined by `\n`, ends trimmed) is at most this many `char`s,
/// about two and a half wrapped lines of doc prose.
const SHORT_PARAGRAPH_CHARS: usize = 200;

/// Section names whose heading, or label line, drops the section: the
/// parameter/return/error lists and the examples. Lowercase, without the
/// trailing `:`.
const DROPPED_SECTIONS: &[&str] = &[
    "arguments",
    "args",
    "parameters",
    "params",
    "returns",
    "return",
    "errors",
    "panics",
    "raises",
    "throws",
    "yields",
    "examples",
    "example",
    "usage",
];

/// The text `doc_comment` and `signature` embed as, or `None` if there is
/// nothing worth embedding.
///
/// The doc comment is trimmed by [`structured_doc`], then laid out by
/// [`full_text`]. A doc comment that trims to nothing on a node with no
/// signature falls back to the untrimmed text, so the set of nodes with a
/// vector is exactly the set [`full_text`] gives one: the trim changes what
/// a node embeds as, never whether it is embedded.
pub fn text_to_embed(doc_comment: Option<&str>, signature: Option<&str>) -> Option<String> {
    let trimmed = doc_comment.map(structured_doc);
    full_text(trimmed.as_deref(), signature).or_else(|| full_text(doc_comment, signature))
}

use g_mesh_index::model::NodeRecord;
pub(crate) use g_mesh_index::storage::embed_row::EmbedRow;
use g_mesh_index::storage::embed_row::NodeText;

/// [`node_text`] as storage's [`NodeText`] seam, tagged with the pipeline's
/// embedding version (`EmbeddingPipeline::text_rule`): what `plan` calls to
/// decide which staged nodes are owed a vector.
#[derive(Debug, Clone, Copy)]
pub struct TextRule<'a> {
    pub version: &'a str,
}

impl NodeText for TextRule<'_> {
    fn embedding_version(&self) -> &str {
        self.version
    }

    fn text(&self, row: &EmbedRow) -> Option<String> {
        node_text(&EmbedInput::from_row(row))
    }
}

/// What [`is_noise`] and [`node_text`] read of a node.
#[derive(Debug, Clone, Copy)]
pub struct EmbedInput<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub qualified_name: &'a str,
    /// Project-relative, `/`-separated.
    pub file_path: &'a str,
    pub doc: Option<&'a str>,
    pub signature: Option<&'a str>,
    /// The node's file is generated code (`nodes.generated`).
    pub generated: bool,
}

impl<'a> From<&'a NodeRecord> for EmbedInput<'a> {
    fn from(node: &'a NodeRecord) -> Self {
        EmbedInput {
            kind: &node.kind,
            name: &node.name,
            qualified_name: &node.qualified_name,
            file_path: &node.file_path,
            doc: node.doc_comment.as_deref(),
            signature: node.signature.as_deref(),
            generated: node.generated,
        }
    }
}

impl<'a> EmbedInput<'a> {
    /// Borrows `row`'s columns; the one constructor for a row read from SQL.
    pub fn from_row(row: &'a EmbedRow) -> Self {
        EmbedInput {
            kind: &row.kind,
            name: &row.name,
            qualified_name: &row.qualified_name,
            file_path: &row.file_path,
            doc: row.doc.as_deref(),
            signature: row.signature.as_deref(),
            generated: row.generated,
        }
    }
}

/// The generation of [`is_noise`]'s rule. An index records the generation
/// whose vectors it last purged (`embedding::backfill`'s one-time noise
/// purge); bump this whenever the rule changes, so every existing index
/// purges the vectors the new rule filters once more.
pub(crate) const NOISE_RULE_VERSION: &str = "1";

/// Words [`is_noise`] does not count as identifiers of a signature, compared
/// lowercased.
const SIGNATURE_KEYWORDS: &[&str] = &[
    "pub", "crate", "super", "in", "fn", "mod", "const", "static", "struct", "enum", "func", "def", "async",
    "let", "export", "self", "mut", "var", "type", "impl", "unsafe", "extern",
];

/// The text `input` embeds as, or `None` when it gets no vector: when
/// [`text_to_embed`] has nothing, when the node's file is generated, or when
/// [`is_noise`] holds.
pub(crate) fn node_text(input: &EmbedInput) -> Option<String> {
    if input.generated || is_noise(input) {
        return None;
    }
    text_to_embed(input.doc, input.signature)
}

/// Whether `input` is name-only noise: no doc comment, a non-blank signature
/// with at most one identifier besides [`SIGNATURE_KEYWORDS`] (the name),
/// and either a `Module` or a test node (see [`is_test`]).
pub fn is_noise(input: &EmbedInput) -> bool {
    if input.doc.is_some_and(|doc| !doc.trim().is_empty()) {
        return false;
    }
    let Some(signature) = input.signature.filter(|s| !s.trim().is_empty()) else { return false };
    if signature_identifiers(signature) > 1 {
        return false;
    }
    input.kind == "Module" || is_test(input)
}

/// The backfill's embedding order: every candidate of one tier is embedded
/// before any of the next, in declaration order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EmbedTier {
    /// Not a test, `visibility = 'public'`.
    Public,
    /// Not a test, any other visibility.
    Private,
    /// A test node (see [`is_test`]), whatever its visibility.
    Test,
}

impl EmbedTier {
    /// Every tier, in embedding order.
    pub const ALL: [EmbedTier; 3] = [EmbedTier::Public, EmbedTier::Private, EmbedTier::Test];

    pub fn as_str(self) -> &'static str {
        match self {
            EmbedTier::Public => "public",
            EmbedTier::Private => "private",
            EmbedTier::Test => "test",
        }
    }
}

/// The tier of a node with this `visibility` (`nodes.visibility`). A test
/// node is [`EmbedTier::Test`] whatever its visibility.
pub fn embed_tier(input: &EmbedInput, visibility: &str) -> EmbedTier {
    if is_test(input) {
        EmbedTier::Test
    } else if visibility == "public" {
        EmbedTier::Public
    } else {
        EmbedTier::Private
    }
}

/// A node in a test file, named `test*`/`Test*`, or inside a Rust inline
/// `tests` module.
pub(crate) fn is_test(input: &EmbedInput) -> bool {
    is_test_path(input.file_path)
        || input.name.starts_with("test")
        || input.name.starts_with("Test")
        || input.qualified_name.contains("::tests::")
        || input.qualified_name.starts_with("tests::")
}

/// A test file: a `test`, `tests`, `__tests__` or `testdata` directory
/// anywhere on the path, `*_test.go`, `test_*.py`, `*_test.rs`/`*_tests.rs`,
/// or `*.test.*`/`*.spec.*` with a `js`/`jsx`/`ts`/`tsx` extension.
fn is_test_path(path: &str) -> bool {
    let (dirs, file) = path.rsplit_once('/').unwrap_or(("", path));
    if dirs.split('/').any(|dir| matches!(dir, "test" | "tests" | "__tests__" | "testdata")) {
        return true;
    }
    if file.ends_with("_test.go") || file.ends_with("_test.rs") || file.ends_with("_tests.rs") {
        return true;
    }
    if file.starts_with("test_") && file.ends_with(".py") {
        return true;
    }
    ["js", "jsx", "ts", "tsx"]
        .iter()
        .any(|ext| file.ends_with(&format!(".test.{ext}")) || file.ends_with(&format!(".spec.{ext}")))
}

/// How many ASCII identifiers (`[A-Za-z_][A-Za-z0-9_]*`, matched leftmost
/// as a regex scan would, so `0x1F` holds `x1F`) in `signature` are not
/// [`SIGNATURE_KEYWORDS`]. Counting stops at two.
fn signature_identifiers(signature: &str) -> usize {
    let bytes = signature.as_bytes();
    let mut count = 0;
    let mut at = 0;
    while at < bytes.len() && count < 2 {
        let byte = bytes[at];
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = at;
            while at < bytes.len() && (bytes[at].is_ascii_alphanumeric() || bytes[at] == b'_') {
                at += 1;
            }
            let word = signature[start..at].to_ascii_lowercase();
            if !SIGNATURE_KEYWORDS.contains(&word.as_str()) {
                count += 1;
            }
        } else {
            at += 1;
        }
    }
    count
}

/// The whole doc comment, a blank line, then the signature; either alone when
/// the other is absent; `None` when both are.
///
/// `None` for both inputs, or for both trimming to nothing, are the same
/// case: nothing to say about this symbol beyond what its name already
/// carries, so no row is written at all rather than one embedding an empty
/// or whitespace-only string.
pub fn full_text(doc_comment: Option<&str>, signature: Option<&str>) -> Option<String> {
    let doc_comment = doc_comment.map(str::trim).filter(|s| !s.is_empty());
    let signature = signature.map(str::trim).filter(|s| !s.is_empty());

    match (doc_comment, signature) {
        (Some(doc), Some(sig)) => Some(format!("{doc}\n\n{sig}")),
        (Some(doc), None) => Some(doc.to_string()),
        (None, Some(sig)) => Some(sig.to_string()),
        (None, None) => None,
    }
}

/// `doc` trimmed by the rules in this module's doc; empty when nothing
/// survives (a doc that is only code, say).
pub(crate) fn structured_doc(doc: &str) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut have_summary = false;
    // The level of the dropped heading whose section is being skipped.
    let mut skipping: Option<usize> = None;
    for block in paragraphs(doc.trim()) {
        if let Some(level) = heading_level(block[0]) {
            if skipping.is_some_and(|skip| level > skip) {
                continue;
            }
            skipping = None;
            if is_dropped_name(heading_text(block[0])) {
                skipping = Some(level);
            } else {
                kept.push(block[0].trim().to_string());
            }
            continue;
        }
        if skipping.is_some() || is_label_line(block[0]) || is_code(&block) {
            continue;
        }
        let lines: Vec<&str> = block
            .iter()
            .copied()
            .take_while(|line| !is_tag_line(line))
            .filter(|line| !is_link_only(line))
            .collect();
        let text = lines.join("\n");
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        if !have_summary || text.chars().count() <= SHORT_PARAGRAPH_CHARS {
            kept.push(text.to_string());
        }
        have_summary = true;
    }
    kept.join("\n\n")
}

/// The doc's lines split into paragraphs: fenced code removed, blank lines
/// as separators, each ATX heading a paragraph of its own.
fn paragraphs(doc: &str) -> Vec<Vec<&str>> {
    let mut out: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut fence: Option<&str> = None;
    for line in doc.lines() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        let marker = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
        if marker.is_some() || line.trim().is_empty() || heading_level(line).is_some() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            if let Some(marker) = marker {
                fence = Some(marker);
            } else if heading_level(line).is_some() {
                out.push(vec![line]);
            }
            continue;
        }
        current.push(line);
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// The level of a Markdown ATX heading: 1-6 `#` at the very start of the
/// line, then a space and some text.
fn heading_level(line: &str) -> Option<usize> {
    let level = line.bytes().take_while(|&b| b == b'#').count();
    let rest = &line[level..];
    ((1..=6).contains(&level) && rest.starts_with(' ') && !rest.trim().is_empty()).then_some(level)
}

fn heading_text(line: &str) -> &str {
    line.trim_start_matches('#').trim()
}

fn is_dropped_name(name: &str) -> bool {
    let name = name.trim().trim_end_matches(':').trim().to_ascii_lowercase();
    DROPPED_SECTIONS.contains(&name.as_str())
}

/// `Args:`, `Returns:`, `Usage::` - a dropped section name alone on the line.
fn is_label_line(line: &str) -> bool {
    let line = line.trim();
    line.ends_with(':') && is_dropped_name(line)
}

fn is_code(block: &[&str]) -> bool {
    if block[0].trim_start().starts_with(">>>") {
        return true;
    }
    !is_list_item(block[0])
        && block
            .iter()
            .filter(|line| !line.trim().is_empty())
            .all(|line| line.starts_with('\t') || line.starts_with("    "))
}

fn is_list_item(line: &str) -> bool {
    let t = line.trim_start();
    if t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") {
        return true;
    }
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") "))
}

/// A JSDoc tag (`@param`) or a reST field (`:param x:`, `:rtype:`).
fn is_tag_line(line: &str) -> bool {
    let t = line.trim_start();
    let mut chars = t.chars();
    match chars.next() {
        Some('@') => chars.next().is_some_and(|c| c.is_ascii_alphabetic()),
        Some(':') => {
            let rest = chars.as_str();
            let name = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
            name > 0 && rest[name..].contains(':')
        }
        _ => false,
    }
}

/// A reference definition, or a line that is one URL (optionally in `<>`,
/// optionally after `See:`/`See`).
fn is_link_only(line: &str) -> bool {
    let t = line.trim();
    if t.starts_with('[') {
        if let Some(end) = t.find("]:") {
            let target = t[end + 2..].trim();
            return end > 1 && !target.is_empty() && !target.contains(char::is_whitespace);
        }
    }
    let t = t.strip_prefix("See:").or_else(|| t.strip_prefix("See ")).unwrap_or(t).trim();
    let t = t.strip_prefix('<').and_then(|s| s.strip_suffix('>')).unwrap_or(t);
    (t.starts_with("https://") || t.starts_with("http://")) && !t.contains(char::is_whitespace)
}

/// The structured-text fixture, shared with `g-mesh`'s eval tests.
#[cfg(any(test, feature = "testkit"))]
#[doc(hidden)]
pub mod fixture {
    /// One case of the fixture `eval/embedding/gm423_text_fixture.py`
    /// writes: a real g-mesh doc comment or a written one, with the text the
    /// Python port of these rules builds for it.
    #[derive(serde::Deserialize)]
    pub struct Case {
        rule: String,
        source: String,
        pub doc: Option<String>,
        pub signature: Option<String>,
        pub expected: Option<String>,
    }

    impl Case {
        pub fn label(&self) -> String {
            format!("{} ({})", self.rule, self.source)
        }
    }

    pub fn fixture() -> Vec<Case> {
        serde_json::from_str(include_str!("testdata/structured_text.json")).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::fixture;
    use super::*;

    // Every test names its control: the code change that must make it fail.

    /// Production's text equals the Python port's on real doc comments and on
    /// every rule, so the eval runs scored with either describe what ships.
    /// Control: making `text_to_embed` return `full_text(doc_comment,
    /// signature)` fails every trimmed case.
    #[test]
    fn matches_the_python_port_on_the_fixture() {
        let cases = fixture();
        assert!(cases.len() >= 20, "fixture has {} cases", cases.len());
        for case in cases {
            let text = text_to_embed(case.doc.as_deref(), case.signature.as_deref());
            assert_eq!(text, case.expected, "{}", case.label());
        }
    }

    /// The embedded text is the structured doc, then the signature: fenced
    /// code, a Google-style `Args:` section, a dropped `# Examples` heading
    /// and a long later paragraph all go; the summary, a kept heading and a
    /// short paragraph stay. Control: making `text_to_embed` return
    /// `full_text(doc_comment, signature)` fails it.
    #[test]
    fn text_to_embed_embeds_the_structured_doc_before_the_signature() {
        let long = "word ".repeat(60);
        let doc = format!(
            "Opens the file.\n\n```\nlet f = open(p);\n```\n\nArgs:\n    path: where.\n\n{long}\n\n# Safety\n\nCall once.\n\n# Examples\n\nIt opens."
        );
        assert_eq!(
            text_to_embed(Some(&doc), Some("fn open(path: &Path)")).as_deref(),
            Some("Opens the file.\n\n# Safety\n\nCall once.\n\nfn open(path: &Path)")
        );
    }

    /// A doc that trims to nothing still embeds: alone, as its untrimmed self;
    /// with a signature, as the signature. So the trim never changes which
    /// nodes get a vector. Control: dropping `text_to_embed`'s `.or_else(..)`
    /// fails the first assertion.
    #[test]
    fn a_doc_that_trims_to_nothing_keeps_its_node_embeddable() {
        let code = "```\nfn main() {}\n```";
        assert_eq!(text_to_embed(Some(code), None).as_deref(), Some(code));
        assert_eq!(text_to_embed(Some(code), Some("fn main()")).as_deref(), Some("fn main()"));
        assert_eq!(text_to_embed(None, None), None);
        assert_eq!(text_to_embed(Some(" \n"), Some("\t")), None);
    }

    /// Control: making `structured_doc` return `doc.trim().to_string()`
    /// fails this and every drop test below.
    #[test]
    fn keeps_first_paragraph_headings_and_short_prose() {
        let long = "word ".repeat(50);
        let doc = format!(
            "Summary line\ncontinued.\n\n# Why\n\nShort reason.\n\n{long}\n\n## How it works\n\nAlso short."
        );
        assert_eq!(
            structured_doc(&doc),
            "Summary line\ncontinued.\n\n# Why\n\nShort reason.\n\n## How it works\n\nAlso short."
        );
    }

    /// The first paragraph is kept whole, later ones only up to the cap.
    /// Control: dropping `!have_summary ||` from the keep condition fails the
    /// first assertion; changing `<=` to `<` fails the second.
    #[test]
    fn cap_applies_after_the_first_paragraph_only() {
        let long = "a".repeat(SHORT_PARAGRAPH_CHARS + 1);
        let exact = "b".repeat(SHORT_PARAGRAPH_CHARS);
        assert_eq!(structured_doc(&format!("{long}\n\n{long}")), long);
        assert_eq!(structured_doc(&format!("S.\n\n{exact}\n\n{long}")), format!("S.\n\n{exact}"));
    }

    /// Control: removing the fence branch in `paragraphs` (so fenced lines
    /// are ordinary lines) fails it.
    #[test]
    fn drops_fenced_code() {
        let doc = "Escapes bytes.\n\n```\nuse grep_cli::escape;\n\nassert_eq!(x, y);\n```\nAfter.\n\n~~~rust\nlet a = 1;\n~~~";
        assert_eq!(structured_doc(doc), "Escapes bytes.\n\nAfter.");
        // An unclosed fence runs to the end.
        assert_eq!(structured_doc("S.\n\n```\ncode\n\nmore code"), "S.");
    }

    /// Control: making `is_code` return `false` fails it; dropping the
    /// `!is_list_item` guard fails the list-continuation case.
    #[test]
    fn drops_indented_code_and_doctests_but_not_list_continuations() {
        let go = "Param returns the value.\n\n\trouter.GET(\"/user/:id\", func(c *gin.Context) {\n\t    id := c.Param(\"id\")\n\t})";
        assert_eq!(structured_doc(go), "Param returns the value.");
        let py = "Sends it.\n\n>>> import requests\n>>> requests.get(url)";
        assert_eq!(structured_doc(py), "Sends it.");
        let md = "S.\n\n    let x = 1;\n    let y = 2;";
        assert_eq!(structured_doc(md), "S.");
        // Indented four spaces, so only the list-item guard keeps it.
        let list = "S.\n\n    - an item\n      continued";
        assert_eq!(structured_doc(list), "S.\n\n- an item\n      continued");
    }

    /// Control: making `is_dropped_name` return `false` fails it.
    #[test]
    fn drops_rust_parameter_and_example_sections() {
        let doc = "Opens it.\n\n# Arguments\n\n* `path` - where.\n\n# Errors\n\nWhen missing.\n\n# Safety\n\nCall once.\n\n# Examples\n\nThis shows it.\n\n## Detail\n\nNested, still dropped.\n\n# Notes\n\nKept.";
        assert_eq!(structured_doc(doc), "Opens it.\n\n# Safety\n\nCall once.\n\n# Notes\n\nKept.");
        // A heading directly followed by text, with no blank line.
        assert_eq!(structured_doc("S.\n\n# Panics\nIf empty.\n# Notes\nKept."), "S.\n\n# Notes\n\nKept.");
    }

    /// Control: making `is_label_line` return `false` fails it.
    #[test]
    fn drops_python_label_sections() {
        let google = "Parses it.\n\nArgs:\n    text: the input.\n\nReturns:\n    The tree.\n\nRaises:\n    ValueError: when bad.";
        assert_eq!(structured_doc(google), "Parses it.");
        let rest = "The adapter.\n\nUsage::\n\n  >>> import requests\n  >>> s = requests.Session()";
        assert_eq!(structured_doc(rest), "The adapter.");
    }

    /// Control: making `is_tag_line` return `false` fails it.
    #[test]
    fn drops_jsdoc_tags_and_rest_fields() {
        let js = "Calculates the deltas.\n\n@param prev - Previous.\n@param next - Next.\n\n@returns The delta\n  spanning lines.";
        assert_eq!(structured_doc(js), "Calculates the deltas.");
        let js_inline = "Updates it.\n@param a first\n@returns new instance";
        assert_eq!(structured_doc(js_inline), "Updates it.");
        let py = "Sends it.\n\n:param request: The request.\n:param timeout: How long\n    to wait.\n:rtype: Response";
        assert_eq!(structured_doc(py), "Sends it.");
    }

    /// Control: making `is_link_only` return `false` fails it.
    #[test]
    fn drops_link_only_lines() {
        let doc = "Reads it.\n\nSee: <https://learn.microsoft.com/wsl>\n\nMore in [`None`].\n[`None`]: https://doc.rust-lang.org/std/option\nhttps://example.com/x";
        assert_eq!(structured_doc(doc), "Reads it.\n\nMore in [`None`].");
        // A line that merely contains a link is prose.
        assert_eq!(structured_doc("See https://x.y for details."), "See https://x.y for details.");
    }

    /// Control: making `structured_doc` return `doc.to_string()` fails the
    /// code-only case; a panic on an empty `paragraphs` result fails the
    /// empty ones.
    #[test]
    fn empty_and_code_only_docs_yield_nothing() {
        assert_eq!(structured_doc(""), "");
        assert_eq!(structured_doc("  \n\t\n"), "");
        assert_eq!(structured_doc("```\nfn main() {}\n```"), "");
        assert_eq!(structured_doc("# Examples\n\nIt runs.\n\n```\nrun();\n```"), "");
    }

    /// A node as the noise rule sees it: `(kind, name, qualifiedName,
    /// filePath, doc, signature)`.
    type Node = (&'static str, &'static str, &'static str, &'static str, Option<&'static str>, &'static str);

    fn input(node: &Node) -> EmbedInput<'static> {
        let (kind, name, qualified_name, file_path, doc, signature) = *node;
        EmbedInput {
            kind,
            name,
            qualified_name,
            file_path,
            doc,
            signature: Some(signature),
            generated: false,
        }
    }

    /// The design note's dropped examples are noise and embed as nothing.
    /// Control: `is_noise` returning `false` fails every case.
    #[test]
    fn the_notes_dropped_examples_are_noise() {
        let dropped: &[Node] = &[
            (
                "Module",
                "semantic",
                "crate::embedding::semantic",
                "core/src/embedding/mod.rs",
                None,
                "pub mod semantic",
            ),
            ("Module", "tests", "crate::cli::stop::tests", "core/src/cli/stop.rs", None, "mod tests"),
            ("Module", "x", "crate::x", "core/src/lib.rs", None, "pub(crate) mod x"),
            ("Function", "test_trim", "crate::text::test_trim", "core/src/text.rs", None, "fn test_trim()"),
            (
                "Function",
                "an_escalated_shutdown_says_so",
                "crate::cli::stop::tests::an_escalated_shutdown_says_so",
                "core/src/cli/stop.rs",
                None,
                "fn an_escalated_shutdown_says_so()",
            ),
            (
                "Method",
                "test_invalid",
                "validators.Checks.test_invalid",
                "pkg/validators.py",
                None,
                "def test_invalid(self)",
            ),
            ("Function", "testX", "testX", "src/x.ts", None, "testX()"),
            // A blank doc is no doc.
            ("Module", "blank", "crate::blank", "core/src/lib.rs", Some(" \n\t"), "pub mod blank"),
        ];
        for node in dropped {
            assert!(is_noise(&input(node)), "{node:?} must be noise");
            assert_eq!(node_text(&input(node)), None, "{node:?} must embed as nothing");
        }
    }

    /// The design note's kept examples, any documented node, and a Go test
    /// taking `t *testing.T` (three identifiers besides `func`) keep their
    /// `text_to_embed` text. `pid` sits in a `tests` module so only its
    /// second identifier (`u32`; `self` is a keyword) keeps it.
    /// Control: `signature_identifiers` returning 1 fails `pid` and `TestX`.
    #[test]
    fn the_notes_kept_examples_keep_their_text() {
        let kept: &[Node] = &[
            (
                "Method",
                "pid",
                "crate::daemon::tests::Fake::pid",
                "core/src/daemon/x.rs",
                None,
                "fn pid(&self) -> u32",
            ),
            (
                "Method",
                "PATCH",
                "gin.IRoutes.PATCH",
                "routergroup.go",
                None,
                "PATCH(string, ...HandlerFunc) IRoutes",
            ),
            ("Constant", "STRUCTURAL", "crate::STRUCTURAL", "core/src/lib.rs", None, "const STRUCTURAL: u8"),
            ("Struct", "BulkRun", "crate::BulkRun", "core/src/lib.rs", None, "struct BulkRun"),
            ("Function", "getDateTime", "getDateTime", "src/utils/date.ts", None, "getDateTime()"),
            ("Function", "TestX", "x.TestX", "pkg/x_test.go", None, "func TestX(t *testing.T)"),
            (
                "Module",
                "semantic",
                "crate::semantic",
                "core/src/lib.rs",
                Some("Semantic search."),
                "pub mod semantic",
            ),
            (
                "Function",
                "test_trim",
                "crate::tests::test_trim",
                "tests/text.rs",
                Some("Trims."),
                "fn test_trim()",
            ),
        ];
        for node in kept {
            let (.., doc, signature) = *node;
            assert!(!is_noise(&input(node)), "{node:?} must not be noise");
            assert_eq!(node_text(&input(node)), text_to_embed(doc, Some(signature)), "{node:?}");
            assert!(node_text(&input(node)).is_some(), "{node:?} must embed");
        }
    }

    /// An undocumented zero-arg `run` is noise in a test file and not in a
    /// source file; the test-path patterns hold, and near misses do not.
    /// Control: `is_test_path` returning `false` fails every test path.
    #[test]
    fn a_name_only_fn_is_noise_in_a_test_file_only() {
        let run_in = |path: &'static str| -> Node { ("Function", "run", "foo::run", path, None, "fn run()") };
        let test_paths = [
            "tests/foo.rs",
            "core/tests/it/foo.rs",
            "src/test/x.rs",
            "web/__tests__/a.tsx",
            "pkg/testdata/a.go",
            "pkg/server_test.go",
            "pkg/test_server.py",
            "src/foo_test.rs",
            "src/foo_tests.rs",
            "web/a.test.ts",
            "web/a.spec.jsx",
            "web/a.test.js",
            "web/a.spec.tsx",
        ];
        for path in test_paths {
            assert!(is_noise(&input(&run_in(path))), "{path} is a test path");
        }
        let source_paths = [
            "src/foo.rs",
            "src/latest/x.rs",
            "src/testing/x.rs",
            "src/contest.rs",
            "src/tests.rs",
            "pkg/server_test.py",
            "pkg/test_server.rs",
            "web/a.test.css",
            "web/atest.ts",
        ];
        for path in source_paths {
            assert!(!is_noise(&input(&run_in(path))), "{path} is not a test path");
        }
    }

    /// A name-only fn inside an inline `tests` module (`::tests::` inside
    /// the qualified name, or `tests::` at its start) is noise; one taking a
    /// param is not, nor is a module merely ending in `tests`.
    /// Control: dropping the `::tests::` clause fails `crate::m::tests::`;
    /// dropping the `tests::` prefix clause fails `tests::checks_it`.
    #[test]
    fn a_name_only_fn_in_an_inline_tests_module_is_noise_unless_it_takes_a_param() {
        let at = |qualified_name: &'static str, signature: &'static str| -> Node {
            ("Function", "checks_it", qualified_name, "src/m.rs", None, signature)
        };
        assert!(is_noise(&input(&at("crate::m::tests::checks_it", "fn checks_it()"))));
        assert!(is_noise(&input(&at("tests::checks_it", "fn checks_it()"))));
        assert!(!is_noise(&input(&at("crate::m::tests::checks_it", "fn checks_it(x: u8)"))));
        assert!(!is_noise(&input(&at("crate::contests::checks_it", "fn checks_it()"))));
        assert!(!is_noise(&input(&at("attests::checks_it", "fn checks_it()"))));
    }

    /// A node of a generated file embeds as nothing, though the same node
    /// unflagged has text (a documented, signed function: no noise).
    /// Control: drop `input.generated ||` from `node_text`.
    #[test]
    fn a_generated_node_has_no_text_to_embed() {
        let node: Node = (
            "Function",
            "get_name",
            "pb::User::get_name",
            "pb/user.pb.go",
            Some("GetName returns the user's name."),
            "func (x *User) GetName() string",
        );
        let plain = input(&node);
        assert!(node_text(&plain).is_some(), "sanity: the unflagged node embeds");
        let generated = EmbedInput { generated: true, ..input(&node) };
        assert_eq!(node_text(&generated), None);
    }

    /// A non-test node is public or private by its visibility, and
    /// a test node is a test whatever its visibility; the tiers embed in the
    /// order public, private, test.
    /// Controls: drop `embed_tier`'s `is_test` branch (a public test node
    /// reads Public); compare `visibility != "private"` instead of
    /// `== "public"` (a `file` node reads Public).
    #[test]
    fn embed_tier_classifies_public_private_and_test_and_test_wins() {
        let lib: Node =
            ("Function", "read", "crate::io::read", "core/src/io.rs", Some("Reads."), "pub fn read()");
        assert_eq!(embed_tier(&input(&lib), "public"), EmbedTier::Public);
        for visibility in ["file", "container", "private", ""] {
            assert_eq!(embed_tier(&input(&lib), visibility), EmbedTier::Private, "{visibility:?}");
        }
        let tests: &[Node] = &[
            (
                "Function",
                "reads_it",
                "crate::reads_it",
                "core/tests/it/io.rs",
                Some("Checks it."),
                "fn reads_it()",
            ),
            (
                "Function",
                "test_read",
                "crate::io::test_read",
                "core/src/io.rs",
                Some("Checks it."),
                "fn test_read()",
            ),
            ("Class", "TestRead", "TestRead", "src/io.ts", Some("Checks it."), "class TestRead"),
            (
                "Function",
                "reads_it",
                "crate::io::tests::reads_it",
                "core/src/io.rs",
                Some("Checks it."),
                "fn reads_it()",
            ),
        ];
        for node in tests {
            for visibility in ["public", "file", "container"] {
                assert_eq!(embed_tier(&input(node), visibility), EmbedTier::Test, "{node:?} {visibility:?}");
            }
        }
        assert_eq!(EmbedTier::ALL, [EmbedTier::Public, EmbedTier::Private, EmbedTier::Test]);
        assert!(EmbedTier::Public < EmbedTier::Private && EmbedTier::Private < EmbedTier::Test);
    }
}
