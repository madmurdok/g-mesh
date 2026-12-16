"""Tests of export_mechanical.mechanical_candidates and the byte-identity of main's output
(docs/design/GM-761-round2.md section 12, behaviour 1). The reference is the inline predicate
main carried before it was moved into mechanical_candidates, kept here as `legacy_candidates`.
A toy snapshot; no sqlite, no checkout.

Run: python -m pytest eval/embedding/test_gm761_export_mechanical.py
"""
import json
import re
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import export_mechanical as EM  # noqa: E402
from check_queries import LANGUAGE  # noqa: E402
from sample_targets import TEST_PATH, TEST_QNAME, embeddable  # noqa: E402


def legacy_candidates(rs, language):
    """The inline predicate of export_mechanical.main before GM-761, verbatim."""
    names = {}
    for r in rs:
        if embeddable(r["docComment"], r["signature"]):
            names.setdefault(r["name"], []).append(r)
    cands = [
        r
        for r in rs
        if r["language"] == language
        and r["kind"] in ("Function", "Type", "Variable")
        and embeddable(r["docComment"], r["signature"])
        and not TEST_PATH.search(r["filePath"])
        and not TEST_QNAME.search(r["qualifiedName"])
        and len(r["name"]) >= 4
        and re.fullmatch(r"[A-Za-z_$][A-Za-z0-9_$]*", r["name"])
        and len(names[r["name"]]) <= 3
    ]
    seen, unique = set(), []
    for r in cands:
        if r["name"] not in seen:
            seen.add(r["name"])
            unique.append(r)
    return unique, names


def row(name, kind="Function", language="rust", path="src/lib.rs", qname=None, doc="d", sig=""):
    return {"kind": kind, "name": name, "qualifiedName": qname or name, "filePath": path, "signature": sig,
            "docComment": doc, "language": language}


def toy_rows(language="rust"):
    L = language
    return [
        row("parse_header", language=L), row("parse_header", language=L, path="src/b.rs"),  # one name, two nodes
        row("Config", kind="Type", language=L), row("MAX_SIZE", kind="Variable", language=L),
        row("by_sig", language=L, doc="", sig="fn by_sig()"),
        row("shared", language=L), row("shared", language=L, path="a.rs"), row("shared", language=L, path="b.rs"),
        row("shared", language=L, path="c.rs"),                       # four carriers: out
        row("abc", language=L),                                       # too short
        row("nodoc", language=L, doc="", sig=""),                     # not embeddable
        row("a_method", kind="Method", language=L),                   # kind
        row("in_tests", language=L, path="tests/x.rs"),               # TEST_PATH
        row("in_mod", language=L, qname="tests::in_mod"),             # TEST_QNAME
        row("operator+", language=L),                                 # not an identifier
        row("other_lang", language="go"),                             # language
        row("$dollar_ok", language=L),
        row("later", language=L, doc="", sig=""),                     # embeddable only by a twin below
        row("later", kind="Module", language=L),                      # a non-candidate kind carrying the name
    ]


@pytest.mark.parametrize("language", ["rust", "go", "python", "typescript"])
def test_mechanical_candidates_equal_the_legacy_inline_predicate(language):
    rows = toy_rows(language) + [row("go_only", language="go"), row("py_only", language="python"),
                                 row("ts_only", language="typescript"), row("rs_only", language="rust")]
    got_c, got_n = EM.mechanical_candidates(rows, language)
    want_c, want_n = legacy_candidates(rows, language)
    assert [id(r) for r in got_c] == [id(r) for r in want_c]
    assert {k: [id(r) for r in v] for k, v in got_n.items()} == {k: [id(r) for r in v] for k, v in want_n.items()}


def test_candidates_are_one_row_per_name_first_in_row_order_with_every_carrier_in_names():
    rows = toy_rows()
    cands, names = EM.mechanical_candidates(rows, "rust")
    by = [r["name"] for r in cands]
    assert by == ["parse_header", "Config", "MAX_SIZE", "by_sig", "$dollar_ok"]
    assert cands[0] is rows[0]
    assert [r["filePath"] for r in names["parse_header"]] == ["src/lib.rs", "src/b.rs"]
    assert len(names["shared"]) == 4 and "nodoc" not in names


def test_main_output_is_byte_identical_to_the_pre_refactor_predicate(tmp_path, monkeypatch):
    def rows_of(corpus):
        return toy_rows(LANGUAGE[corpus]) + [row(f"only_{corpus.replace('-', '_')}", language=LANGUAGE[corpus])]

    def run(out_dir, candidates):
        monkeypatch.setattr(EM, "snapshot_rows", rows_of)
        monkeypatch.setattr(EM, "checkout_words", lambda c: {"checkoutword"})
        monkeypatch.setattr(EM, "HERE", str(out_dir))
        monkeypatch.setattr(EM, "mechanical_candidates", candidates)
        monkeypatch.setattr(sys, "argv", ["export_mechanical.py", "--count", "50"])
        EM.main()
        return {p.name: p.read_bytes() for p in (out_dir / "queries" / "mechanical").glob("*.jsonl")}

    real = EM.mechanical_candidates
    new = run(tmp_path / "new", real)
    old = run(tmp_path / "old", legacy_candidates)
    assert set(new) == {f"{c}.jsonl" for c in LANGUAGE} and new == old
    gin = [json.loads(x) for x in new["gin.jsonl"].decode().splitlines()]
    assert [q["text"] for q in gin if q["kind"] == "positive"] and all(q["shape"] == "name" for q in gin)
