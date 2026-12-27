//! The class table's per-class facts: each class's `extends` and its members,
//! with the declared type of every variable and constant and the declared
//! return type of every function (design note 3.1).
//!
//! Types are kept as written ([`TypeExpr`]), never resolved here: resolving
//! one reads other scripts' facts, which may change after this script was
//! read (`crate::extractor::types` resolves them at extraction time).

use std::collections::BTreeMap;

use tree_sitter::Node;

use crate::syntax::{collapse_whitespace, resolve_resource, resource_call, text, ResourcePath};

/// What a member is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Func,
    StaticFunc,
    Constructor,
    Signal,
    Var,
    Const,
    /// A named `enum`.
    Enum,
    /// An enumerator: a member of the class for an unnamed `enum`, keyed
    /// `Enum.NAME` for a named one.
    Enumerator,
    /// An inner class.
    Class,
}

impl MemberKind {
    /// Whether a call can land on it.
    pub fn is_function(self) -> bool {
        matches!(self, Self::Func | Self::StaticFunc | Self::Constructor)
    }
}

/// A type as a script writes it, or as a `:=` infers it from the value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeExpr {
    /// A written type (`Enemy`, `Enemy.Loot`, `Array[Enemy]`, `int`), or the
    /// class of `Foo.new()` / `x as Foo`.
    Written(String),
    /// The script a `preload`/`load` literal names, index-relative.
    Script(String),
    /// The declared return type of `method`, called on `receiver` (a dotted
    /// name; empty for a bare call).
    Return { receiver: Vec<String>, method: String },
}

/// One member: its kind and, for a variable, constant or function, its
/// declared (or `:=`-inferred) type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub kind: MemberKind,
    pub ty: Option<TypeExpr>,
}

/// One class's facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClassFacts {
    /// Its `extends` target as written, whitespace collapsed, quotes kept
    /// for a path (`Enemy`, `"res://base.gd"`).
    pub extends: Option<String>,
    /// Its members by name (a named enum's enumerators as `Enum.NAME`); the
    /// first declaration of a name wins.
    pub members: BTreeMap<String, Member>,
}

/// Every class of the script `root`: the script class under `""`, each
/// inner class under its dotted path below the script (`Loot`,
/// `Loot.Inner`). `path` is the script's index-relative path and `res_root`
/// its Godot root, for `preload` literals.
pub fn scan_classes(root: Node, source: &str, path: &str, res_root: &str) -> BTreeMap<String, ClassFacts> {
    let mut classes = BTreeMap::new();
    let mut script = ClassFacts::default();
    let mut cursor = root.walk();
    for node in root.named_children(&mut cursor) {
        match node.kind() {
            "class_name_statement" if script.extends.is_none() => {
                script.extends = node.child_by_field_name("extends").map(|node| extends_text(node, source));
            }
            "extends_statement" if script.extends.is_none() => {
                script.extends = Some(extends_text(node, source));
            }
            _ => {}
        }
    }
    let scanner = Scanner { source, path, res_root };
    scanner.members(root, "", script, &mut classes);
    classes
}

/// An `extends_statement`'s target as written, whitespace collapsed.
pub fn extends_text(statement: Node, source: &str) -> String {
    let target = statement.named_child(0).unwrap_or(statement);
    collapse_whitespace(text(target, source))
}

struct Scanner<'s> {
    source: &'s str,
    path: &'s str,
    res_root: &'s str,
}

impl Scanner<'_> {
    /// Fills `class` (the class at `local`) from `container`'s children and
    /// stores it, inner classes included.
    fn members(
        &self,
        container: Node,
        local: &str,
        mut class: ClassFacts,
        classes: &mut BTreeMap<String, ClassFacts>,
    ) {
        let mut cursor = container.walk();
        let children: Vec<Node> = container.named_children(&mut cursor).collect();
        for node in children {
            let name = node.child_by_field_name("name").map(|name| text(name, self.source));
            let (name, member) = match node.kind() {
                "function_definition" => {
                    let is_static = {
                        let mut cursor = node.walk();
                        let found = node.children(&mut cursor).any(|child| child.kind() == "static_keyword");
                        found
                    };
                    let kind = if is_static { MemberKind::StaticFunc } else { MemberKind::Func };
                    let ty = node.child_by_field_name("return_type").map(|ty| self.written(ty));
                    (name, Member { kind, ty })
                }
                "constructor_definition" => {
                    (Some("_init"), Member { kind: MemberKind::Constructor, ty: None })
                }
                "class_definition" => {
                    let Some(name) = name.filter(|name| !name.is_empty()) else { continue };
                    let inner_local = match local {
                        "" => name.to_string(),
                        _ => format!("{local}.{name}"),
                    };
                    let inner = ClassFacts {
                        extends: node
                            .child_by_field_name("extends")
                            .map(|node| extends_text(node, self.source)),
                        members: BTreeMap::new(),
                    };
                    if let Some(body) = node.child_by_field_name("body") {
                        self.members(body, &inner_local, inner, classes);
                    } else {
                        classes.insert(inner_local, inner);
                    }
                    (Some(name), Member { kind: MemberKind::Class, ty: None })
                }
                "enum_definition" => {
                    let named = name.filter(|name| !name.is_empty());
                    self.enumerators(node, named, &mut class);
                    match named {
                        Some(name) => (Some(name), Member { kind: MemberKind::Enum, ty: None }),
                        None => continue,
                    }
                }
                "signal_statement" => (name, Member { kind: MemberKind::Signal, ty: None }),
                "variable_statement" | "export_variable_statement" | "onready_variable_statement" => {
                    (name, Member { kind: MemberKind::Var, ty: self.declared(node, false) })
                }
                "const_statement" => {
                    (name, Member { kind: MemberKind::Const, ty: self.declared(node, true) })
                }
                _ => continue,
            };
            if let Some(name) = name.filter(|name| !name.is_empty()) {
                class.members.entry(name.to_string()).or_insert(member);
            }
        }
        classes.insert(local.to_string(), class);
    }

    /// The enumerators of `node`, as members of `class`: by name for an
    /// unnamed enum, as `Enum.NAME` for a named one.
    fn enumerators(&self, node: Node, enum_name: Option<&str>, class: &mut ClassFacts) {
        let Some(list) = node.child_by_field_name("body") else { return };
        let mut cursor = list.walk();
        for enumerator in list.named_children(&mut cursor).filter(|child| child.kind() == "enumerator") {
            if let Some(name) = enumerator.child_by_field_name("left").map(|left| text(left, self.source)) {
                if !name.is_empty() {
                    let member = Member { kind: MemberKind::Enumerator, ty: None };
                    let key = match enum_name {
                        Some(enum_name) => format!("{enum_name}.{name}"),
                        None => name.to_string(),
                    };
                    class.members.entry(key).or_insert(member);
                }
            }
        }
    }

    /// A variable's or constant's type: the written one, or what `:=`
    /// infers. A constant's plain `=` value is read too (`const L =
    /// preload(...)`): a constant is never reassigned.
    fn declared(&self, node: Node, constant: bool) -> Option<TypeExpr> {
        let value = node.child_by_field_name("value");
        match node.child_by_field_name("type") {
            Some(ty) if ty.kind() == "type" => Some(self.written(ty)),
            Some(ty) if ty.kind() == "inferred_type" => value.and_then(|value| self.value_type(value)),
            _ if constant => value.and_then(|value| self.value_type(value)),
            _ => None,
        }
    }

    fn written(&self, ty: Node) -> TypeExpr {
        TypeExpr::Written(collapse_whitespace(text(ty, self.source)))
    }

    /// What a value's type can be read as without resolving anything.
    fn value_type(&self, value: Node) -> Option<TypeExpr> {
        value_type(value, self.source, self.path, self.res_root)
    }
}

/// The [`TypeExpr`] an initializer `value` gives: `Foo.new()`, `x as Foo`,
/// `Foo.make()`, `make()`, `preload("res://x.gd")` (and its `.new()`).
pub fn value_type(value: Node, source: &str, path: &str, res_root: &str) -> Option<TypeExpr> {
    match value.kind() {
        "parenthesized_expression" => value_type(value.named_child(0)?, source, path, res_root),
        "binary_operator" => {
            let operator = binary_operator(value)?;
            let right = value.child_by_field_name("right")?;
            (operator == "as").then(|| TypeExpr::Written(collapse_whitespace(text(right, source))))
        }
        "call" => {
            if let Some((spec, _)) = resource_call(value, source) {
                return match resolve_resource(spec, path, res_root) {
                    ResourcePath::Script(script) => Some(TypeExpr::Script(script)),
                    _ => None,
                };
            }
            let callee = value.named_child(0)?;
            (callee.kind() == "identifier")
                .then(|| TypeExpr::Return { receiver: Vec::new(), method: text(callee, source).to_string() })
        }
        "attribute" => {
            let mut cursor = value.walk();
            let parts: Vec<Node> = value.named_children(&mut cursor).collect();
            let (last, head) = parts.split_last()?;
            if last.kind() != "attribute_call" || head.is_empty() {
                return None;
            }
            let method = text(last.named_child(0)?, source);
            if head.len() == 1 && head[0].kind() == "call" && method == "new" {
                return value_type(head[0], source, path, res_root);
            }
            if head.iter().any(|part| part.kind() != "identifier") {
                return None;
            }
            let receiver: Vec<String> = head.iter().map(|part| text(*part, source).to_string()).collect();
            Some(match method {
                "new" => TypeExpr::Written(receiver.join(".")),
                _ => TypeExpr::Return { receiver, method: method.to_string() },
            })
        }
        _ => None,
    }
}

/// The operator of a `binary_operator` node (`as`, `is`, `+`).
pub fn binary_operator(node: Node) -> Option<&'static str> {
    let mut cursor = node.walk();
    let found = node.children(&mut cursor).find(|child| !child.is_named()).map(|child| child.kind());
    found
}
