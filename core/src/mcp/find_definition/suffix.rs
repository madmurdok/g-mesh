//! String rules of the qualifiedName-suffix rung (rung 3.5 of
//! `docs/architecture/symbol-resolution-ladder.md`): which queries enter it,
//! which names its candidates can carry, and whether a candidate's
//! qualifiedName ends in the query at a segment boundary.
//!
//! Matching is by exact spelling. A query written with the wrong separator
//! (`Foo.bar` for `Foo#bar`) matches nothing here, so a Rust getter `T::f`
//! and its field `T.f` can never answer for each other.

/// Every separator any plugin writes between qualifiedName segments.
const ALL_SEPARATORS: [&str; 3] = ["::", ".", "#"];

/// The separators a language's qualifiedNames use. Chosen per candidate
/// rather than once per query, because `#` is part of a Rust raw identifier
/// (`r#async`) and must not count as a boundary there. An unknown language
/// accepts all of them.
fn separators(language: &str) -> &'static [&'static str] {
    match language {
        "rust" => &["::", "."],
        "typescript" | "javascript" => &["#", "."],
        "python" | "go" => &["."],
        _ => &ALL_SEPARATORS,
    }
}

/// Whether `query` is a partial path this rung may answer: it contains at
/// least one separator and none of its segments is empty, so `::read`,
/// `IndexStore::` and `a..b` stay out.
pub(super) fn is_partial_path(query: &str) -> bool {
    let mut rest = query;
    let mut segment_len = 0usize;
    let mut separator_count = 0usize;
    while let Some(c) = rest.chars().next() {
        if let Some(sep) = ALL_SEPARATORS.iter().find(|sep| rest.starts_with(**sep)) {
            if segment_len == 0 {
                return false;
            }
            separator_count += 1;
            segment_len = 0;
            rest = &rest[sep.len()..];
        } else {
            segment_len += 1;
            rest = &rest[c.len_utf8()..];
        }
    }
    separator_count > 0 && segment_len > 0
}

/// The names a matching declaration can carry: the text after the query's
/// last `::`, last `.` and last `#`, deduplicated. All three are kept because
/// the candidate's language is not known yet - `Foo::r#async` names
/// `r#async` in Rust, `*.scss` is a whole TypeScript name.
pub(super) fn last_segments(query: &str) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for sep in ALL_SEPARATORS {
        if let Some(i) = query.rfind(sep) {
            let tail = &query[i + sep.len()..];
            if !tail.is_empty() && !out.contains(&tail) {
                out.push(tail);
            }
        }
    }
    out
}

/// Whether a declaration's `qualified_name` ends in `query` at a segment
/// boundary of its own `language`. `Store::read` does not match
/// `IndexStore::read`: the text before the suffix ends in `x`, not a
/// separator. A Rust trait-impl member `<X as T>::m` also matches through
/// the spelling `X::m` (generic arguments of `X` dropped); `T` is never
/// matched, since that would equate every impl with the trait's own method.
pub(super) fn ends_with_path(qualified_name: &str, name: &str, language: &str, query: &str) -> bool {
    let seps = separators(language);
    at_boundary(qualified_name, query, seps)
        || (language == "rust"
            && trait_impl_self_spelling(qualified_name, name).is_some_and(|s| at_boundary(&s, query, seps)))
}

/// `qualified_name` ends in `query`, and what precedes it is either nothing
/// or ends in one of `seps`.
fn at_boundary(qualified_name: &str, query: &str, seps: &[&str]) -> bool {
    match qualified_name.strip_suffix(query) {
        Some("") => true,
        Some(prefix) => seps.iter().any(|sep| prefix.ends_with(sep)),
        None => false,
    }
}

/// `prefix::<X as T>::name` respelled `prefix::X::name`, with `X`'s own
/// generic arguments dropped (`<Foo<A> as From<B>>` gives `Foo`). `None`
/// when the segment before `name` is not a trait-impl segment. Angle
/// brackets nest, so ` as ` splits only at depth one.
fn trait_impl_self_spelling(qualified_name: &str, name: &str) -> Option<String> {
    let owner = qualified_name.strip_suffix(name)?.strip_suffix("::")?;
    if !owner.ends_with('>') {
        return None;
    }
    let bytes = owner.as_bytes();
    let mut depth = 0i32;
    let mut open = None;
    for i in (0..bytes.len()).rev() {
        match bytes[i] {
            b'>' => depth += 1,
            b'<' => {
                depth -= 1;
                if depth == 0 {
                    open = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let open = open?;
    let before = &owner[..open];
    if !before.is_empty() && !before.ends_with("::") {
        return None;
    }
    let inner = &owner[open + 1..owner.len() - 1];
    let mut depth = 0i32;
    for (i, c) in inner.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ' ' if depth == 0 && inner[i..].starts_with(" as ") => {
                let self_type = inner[..i].trim();
                let base = self_type.split('<').next().unwrap_or(self_type).trim();
                return (!base.is_empty()).then(|| format!("{before}{base}::{name}"));
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_enters_only_with_a_separator_and_no_empty_segment() {
        assert!(is_partial_path("IndexStore::read"));
        assert!(is_partial_path("index_store::IndexStore::read"));
        assert!(is_partial_path("Foo#bar"));
        assert!(is_partial_path("Ledger.total"));
        assert!(is_partial_path("Foo::r#async"));
        assert!(!is_partial_path("read"));
        assert!(!is_partial_path("::read"));
        assert!(!is_partial_path("IndexStore::"));
        assert!(!is_partial_path("a..b"));
        assert!(!is_partial_path(".b"));
    }

    #[test]
    fn last_segments_cover_every_separator_once() {
        assert_eq!(last_segments("IndexStore::read"), vec!["read"]);
        assert_eq!(last_segments("Foo::r#async"), vec!["r#async", "async"]);
        assert_eq!(last_segments("m::T.f"), vec!["T.f", "f"]);
        assert_eq!(last_segments("Foo#bar"), vec!["bar"]);
    }

    #[test]
    fn the_suffix_must_start_at_a_segment_boundary() {
        assert!(ends_with_path("storage::IndexStore::read", "read", "rust", "IndexStore::read"));
        assert!(!ends_with_path("storage::IndexStore::read", "read", "rust", "Store::read"));
    }

    #[test]
    fn separators_are_the_candidate_languages_own() {
        assert!(ends_with_path("gaps::Ledger.total", "total", "rust", "Ledger.total"));
        assert!(ends_with_path("a-b.Foo#bar", "bar", "typescript", "Foo#bar"));
        assert!(ends_with_path("ns.ShapeCache.get", "get", "typescript", "ShapeCache.get"));
        assert!(ends_with_path("pkg.mod.Klass.meth", "meth", "python", "Klass.meth"));
        assert!(ends_with_path("render.Server.Close", "Close", "go", "Server.Close"));
        // `#` is not a Rust boundary: `r#async` is one identifier.
        assert!(!ends_with_path("m::r#async", "r#async", "rust", "async"));
        assert!(ends_with_path("m::Foo::r#async", "r#async", "rust", "Foo::r#async"));
        // `::` is neither a Python nor a Go boundary, `#` not a Python one.
        assert!(!ends_with_path("a::b.c", "c", "python", "b.c"));
        assert!(!ends_with_path("a::b.c", "c", "go", "b.c"));
        assert!(!ends_with_path("a#b.c", "c", "python", "b.c"));
        // `::` is not a TypeScript boundary.
        assert!(!ends_with_path("a::Foo#bar", "bar", "typescript", "Foo#bar"));
    }

    #[test]
    fn a_trait_impl_segment_matches_its_self_type_not_its_trait() {
        let qn = "ipc::unix::<Stream as Read>::read";
        assert!(ends_with_path(qn, "read", "rust", "Stream::read"));
        assert!(ends_with_path(qn, "read", "rust", "unix::Stream::read"));
        assert!(ends_with_path(qn, "read", "rust", "<Stream as Read>::read"));
        assert!(!ends_with_path(qn, "read", "rust", "Read::read"));
        let generic = "conv::<Foo<A> as From<B>>::from";
        assert!(ends_with_path(generic, "from", "rust", "Foo::from"));
        // Only Rust spells trait impls this way.
        assert!(!ends_with_path(qn, "read", "typescript", "Stream::read"));
    }
}
