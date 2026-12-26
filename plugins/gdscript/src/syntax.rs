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
