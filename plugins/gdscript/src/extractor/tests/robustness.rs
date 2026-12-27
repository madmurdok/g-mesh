//! A malformed or cyclic `extends` must end the lookup, not the process.

use g_mesh_plugin_sdk::wire::EdgeKind;

use crate::testing::{edges, Fixture};

#[test]
fn a_class_extending_a_missing_inner_class_of_itself_extracts() {
    let source = "class_name A\nextends A.Missing\n\nfunc f():\n\tg()\n\tself.h()\n\tvar x := f()\n\tx.k()\n";
    let graph = Fixture::new(&[("a.gd", source)]).extract("a.gd");
    assert!(graph.nodes.iter().any(|node| node.qualified_name == "A.f"), "{:?}", graph.nodes);
}

#[test]
fn two_scripts_extending_each_others_inner_classes_extract() {
    let x = "class_name X\nextends Y.Inner\n\nfunc f(y: Y):\n\tg()\n\ty.h()\n\tvar z := y.h()\n\tz.k()\n";
    let y = "class_name Y\nextends X.Inner2\n\nfunc g():\n\tf()\n\nfunc h() -> X:\n\treturn null\n";
    let fixture = Fixture::new(&[("x.gd", x), ("y.gd", y)]);
    let from_x = fixture.extract("x.gd");
    let from_y = fixture.extract("y.gd");
    assert!(from_x.nodes.iter().any(|node| node.qualified_name == "X.f"));
    assert!(from_y.nodes.iter().any(|node| node.qualified_name == "Y.g"));
    assert!(edges(&from_x, EdgeKind::Calls).contains("X.f -> y.gd::Y.h"));
}

#[test]
fn a_cycle_through_plain_extends_does_not_loop_the_incremental_selection() {
    let mut fixture =
        Fixture::new(&[("x.gd", "class_name X\nextends Y\n"), ("y.gd", "class_name Y\nextends X\n")]);
    let changed = g_mesh_plugin_sdk::RelPath::new("x.gd");
    // The cycle is a Godot error; what is asserted is that the call returns.
    let _ =
        fixture.model.source_changed(&changed, Some("class_name X\nextends Y\n\nfunc added():\n\tpass\n"));
}
