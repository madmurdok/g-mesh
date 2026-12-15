"""Tests of names.py, the round-2 name rows and their leak guard
(docs/design/GM-761-round2.md sections 3 and 12, behaviours 1-3). A toy GM-456 snapshot
(node rows and structured texts); the leak guard's encoder, code spans and repo identity are
stubbed, its Jaccard and the eval query files are real. No network, no model.

Run: python -m pytest eval/training/gm761/test_gm761_names.py
"""

import hashlib
import inspect
import json
import sys
from collections import Counter
from pathlib import Path

import pytest

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import names as NM  # noqa: E402  (puts eval/training and eval/embedding on sys.path)
import leak_guard as G  # noqa: E402

EM = NM.EM


def node(repo, i, name, kind="Function", language="go", doc="d", sig="", path="src/a.go", qname=None):
    return {"key": f"{repo}:{path}#{qname or name}@{i}", "repo": repo, "name": name, "kind": kind,
            "qualifiedName": qname or name, "filePath": path, "signature": sig, "docComment": doc,
            "language": language}


def users_of(repo, name, n, start=100):
    """n nodes whose text holds `name` as a whole identifier, with identical text (a tie)."""
    return [node(repo, start + i, f"helper{i}x") for i in range(n)], \
        {f"{repo}:src/a.go#helper{i}x@{start + i}": f"call {name} here" for i in range(n)}


def toy_alpha(repo="alpha"):
    """(nodes, texts) of one repo. parseHTTPRequest is the interesting candidate."""
    rows = [
        node(repo, 1, "parseHTTPRequest"),
        node(repo, 2, "readBody"),
        node(repo, 3, "httpClient", kind="Type"),
        node(repo, 4, "requestID", kind="Variable"),
        node(repo, 5, "dupName"),
        node(repo, 6, "dupName", path="src/b.go"),
        node(repo, 7, "parseHeader"),
        # excluded by the predicate
        node(repo, 8, "abc"),
        node(repo, 9, "testHelperFn", path="tests/x.go"),
        node(repo, 10, "methodThing", kind="Method"),
        node(repo, 11, "noDocFn", doc="", sig=""),
        node(repo, 12, "operator+"),
        node(repo, 13, "otherLangFn", language="python"),
        node(repo, 14, "fourCarried"), node(repo, 15, "fourCarried", path="b.go"),
        node(repo, 16, "fourCarried", path="c.go"), node(repo, 17, "fourCarried", path="d.go"),
    ]
    texts = {r["key"]: f"func {r['name']}" for r in rows}
    k = lambda i: next(r["key"] for r in rows if r["key"].endswith(f"@{i}"))  # noqa: E731
    texts[k(2)] = "func readBody calls parseHTTPRequest once"
    texts[k(7)] = "func parseHeader uses parseHTTPRequest parseHTTPRequest"
    texts[k(5)] = "func dupName"
    return rows, texts, k


# ---- name_parts ----------------------------------------------------------------------------------
def test_name_parts_split_camel_acronyms_snake_and_digits_and_fold_case():
    assert NM.name_parts("parseHTTPRequest") == ["parse", "http", "request"]
    assert NM.name_parts("snake_case_2x") == ["snake", "case", "2", "x"]
    assert NM.name_parts("PARSE_Http") == ["parse", "http"]
    assert NM.name_parts("$ref") == ["ref"]


# ---- candidates (behaviour 1, spec 12.1) ---------------------------------------------------------
def test_candidates_are_mechanical_candidates_of_the_repo_rows_with_the_corpora_language(tmp_path):
    rows, texts, _ = toy_alpha()
    vdir = tmp_path / "v"
    (vdir / "nodes").mkdir(parents=True)
    (vdir / "nodes" / "alpha.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
    corpora = {"alpha": {"language": "go", "split": "train"}}
    by_repo, nodes, pre = NM.build_candidates(vdir, corpora, texts, ["alpha"])
    want, want_names = EM.mechanical_candidates(rows, "go")
    assert [r["target"] for r in by_repo["alpha"]] == [r["key"] for r in want]
    assert [r["text"] for r in by_repo["alpha"]] == [r["name"] for r in want]
    for r in by_repo["alpha"]:
        assert len(r["positives"]) == len(want_names[r["text"]])
    assert set(nodes["alpha"]) == {r["key"] for r in rows}
    # the language comes from corpora.toml: python rows are the candidates of a python repo
    py, _, _ = NM.build_candidates(vdir, {"alpha": {"language": "python", "split": "train"}}, texts, ["alpha"])
    assert [r["text"] for r in py["alpha"]] == ["otherLangFn"]


def test_a_candidate_without_a_windows_text_is_dropped_and_counted_no_text(tmp_path):
    rows, texts, k = toy_alpha()
    vdir = tmp_path / "v"
    (vdir / "nodes").mkdir(parents=True)
    (vdir / "nodes" / "alpha.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
    del texts[k(4)]  # requestID
    by_repo, _, pre = NM.build_candidates(vdir, {"alpha": {"language": "go", "split": "dev"}}, texts, ["alpha"])
    assert "requestID" not in {r["text"] for r in by_repo["alpha"]}
    assert pre[("dev", "go")]["noText"] == 1
    assert all(r["split"] == "dev" and r["repo"] == "alpha" and r["shape"] == "name" for r in by_repo["alpha"])


def test_row_shape_positives_are_every_carrier_and_the_target_is_among_them(tmp_path):
    rows, texts, k = toy_alpha()
    vdir = tmp_path / "v"
    (vdir / "nodes").mkdir(parents=True)
    (vdir / "nodes" / "alpha.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
    by_repo, _, _ = NM.build_candidates(vdir, {"alpha": {"language": "go", "split": "train"}}, texts, ["alpha"])
    dup = next(r for r in by_repo["alpha"] if r["text"] == "dupName")
    assert sorted(dup["positives"]) == sorted([k(5), k(6)])
    assert dup["target"] in dup["positives"]
    assert dup["answersAlso"] == []


# ---- negatives (behaviour 2, spec 12.2) ----------------------------------------------------------
def index_of(rows, texts):
    return NM.RepoIndex(rows, texts)


def test_no_negative_carries_the_query_name_even_when_a_carrier_uses_the_name():
    rows, texts, k = toy_alpha()
    texts[k(6)] = "func dupName calls dupName"  # a carrier whose own text holds the name
    texts[k(2)] += " dupName"  # a non-carrier user
    idx = index_of(rows, texts)
    for name in ("dupName", "parseHTTPRequest"):
        carriers = {r["key"] for r in rows if r["name"] == name}
        negs = idx.negatives("alpha", name)
        assert negs and not carriers & set(negs)


def test_negatives_interleave_whole_identifier_users_and_part_sharing_names():
    repo = "alpha"
    rows = [node(repo, 1, "parseHTTPRequest")] + [node(repo, 10 + i, f"user{n}z") for i, n in enumerate("abc")] + \
        [node(repo, 20 + i, f"http{n}") for i, n in enumerate(("One", "Two", "Three"))]
    texts = {r["key"]: f"func {r['name']}" for r in rows}
    users = {r["key"] for r in rows if r["name"].startswith("user")}
    alike = {r["key"] for r in rows if r["name"].startswith("http")}
    for k in users:
        texts[k] += " parseHTTPRequest"
    negs = index_of(rows, texts).negatives(repo, "parseHTTPRequest")
    assert len(negs) == 6
    assert [x in users for x in negs] == [True, False] * 3
    assert {x for x in negs[0::2]} == users and {x for x in negs[1::2]} == alike


def test_a_node_both_using_the_name_and_sharing_a_part_is_listed_once():
    rows, texts, k = toy_alpha()
    negs = index_of(rows, texts).negatives("alpha", "parseHTTPRequest")
    assert len(negs) == len(set(negs))
    assert set(negs) == {k(2), k(7), k(3), k(4)}  # parseHeader (7) is in both lists


def test_negatives_are_capped_at_seven_and_the_cap_is_a_parameter():
    rows, texts, _ = toy_alpha()
    extra, extra_t = users_of("alpha", "parseHTTPRequest", 12)
    idx = index_of(rows + extra, {**texts, **extra_t})
    assert len(idx.negatives("alpha", "parseHTTPRequest")) == NM.NEGATIVES == 7
    assert len(idx.negatives("alpha", "parseHTTPRequest", k=3)) == 3


def test_tied_negatives_are_ordered_by_the_seed_of_repo_and_name_and_reproduce():
    rows, texts, _ = toy_alpha()
    extra, extra_t = users_of("alpha", "parseHTTPRequest", 12)
    allrows, alltexts = rows + extra, {**texts, **extra_t}
    a = index_of(allrows, alltexts).negatives("alpha", "parseHTTPRequest")
    again = index_of(allrows, alltexts).negatives("alpha", "parseHTTPRequest")
    other_repo = index_of(allrows, alltexts).negatives("zeta", "parseHTTPRequest")
    assert a == again
    assert a != other_repo
    assert NM.seeded_order(["b", "a", "c", "d"], 1, "x") == NM.seeded_order(["d", "c", "b", "a"], 1, "x")
    assert NM.seeded_order(list("abcdefgh"), 1, "x") != NM.seeded_order(list("abcdefgh"), 1, "y")


def test_users_are_ranked_by_bm25_of_the_name():
    rows, texts, k = toy_alpha()
    texts[k(2)] = "func readBody calls parseHTTPRequest"
    texts[k(7)] = "func parseHeader parseHTTPRequest parseHTTPRequest parseHTTPRequest"
    idx = index_of(rows, texts)
    negs = idx.negatives("alpha", "parseHTTPRequest")
    users = [x for x in negs if x in (k(2), k(7))]
    assert users == [k(7), k(2)]


# ---- the guard (behaviour 3, spec 12.3) ----------------------------------------------------------
def write_eval(root, nl=(), names=()):
    """An eval root with three studies' query files: `nl` texts (shape nl) and `names` (shape name)."""
    n = 0
    for study in ("", "confirm", "v2/new"):
        base = Path(root) / study if study else Path(root)
        (base / "queries" / "mechanical").mkdir(parents=True, exist_ok=True)
    for text in nl:
        n += 1
        with open(Path(root) / "queries" / "nl.jsonl", "a") as f:
            f.write(json.dumps({"id": f"nl{n}", "text": text, "shape": "nl"}) + "\n")
    for text in names:
        n += 1
        with open(Path(root) / "v2" / "new" / "queries" / "mechanical" / "m.jsonl", "a") as f:
            f.write(json.dumps({"id": f"nm{n}", "text": text, "shape": "name"}) + "\n")
    return root


def row(i, repo, text, positives=("p",), negatives=()):
    return {"id": i, "repo": repo, "split": "train", "language": "go", "text": text, "target": positives[0],
            "positives": list(positives), "negatives": [{"key": x} for x in negatives], "shape": "name"}


@pytest.fixture
def stubbed(monkeypatch):
    """leak_guard with no pins, no bad repos, a cosine of 0.1 for every row and no code hits."""
    state = {"bad": [], "cos": {}, "code": set()}
    monkeypatch.setattr(G, "verify_pins", lambda root, pins=None: [])
    monkeypatch.setattr(G, "repo_identity", lambda repos, work, toml: [(r, "x") for r in repos if r in state["bad"]])
    monkeypatch.setattr(G, "Encoder", lambda *a, **k: object())
    monkeypatch.setattr(G, "nearest_cosine", lambda enc, texts, ev: [(state["cos"].get(t, 0.1), "e") for t in texts])
    monkeypatch.setattr(G, "eval_keys", lambda root: set())
    monkeypatch.setattr(G, "eval_spans", lambda work, keys: [])
    monkeypatch.setattr(G, "code_hits", lambda used, nodes, spans: [(k, "exact-code", "e", 1.0) for k in sorted(used) if k in state["code"]])
    return state


def run_guard(tmp_path, rows, **eval_kw):
    root = write_eval(tmp_path / "ev", **eval_kw)
    nodes = {"alpha": {}, "beta": {}}
    corpora = {"alpha": {}, "beta": {}}
    return NM.guard(rows, nodes, corpora, str(root), tmp_path / "work", tmp_path / "cache", 1)


def test_a_row_equal_to_an_eval_name_by_case_underscore_or_camel_is_dropped_exact_name(stubbed, tmp_path):
    rows = [row("r1", "alpha", "parse_http_request"), row("r2", "alpha", "ParseHttpRequest"),
            row("r3", "alpha", "parseHTTPRequest"), row("r4", "alpha", "farAwayThing")]
    kept, fired, _, _ = run_guard(tmp_path, rows, nl=["where is parseHTTPRequest defined"], names=["parseHTTPRequest"])
    assert fired == {"r1": "exactName", "r2": "exactName", "r3": "exactName"}
    assert [r["id"] for r in kept] == ["r4"]


def test_exact_name_also_matches_a_natural_language_eval_query_text(stubbed, tmp_path):
    rows = [row("r1", "alpha", "fetch_user_profile"), row("r2", "alpha", "farAwayThing")]
    kept, fired, _, _ = run_guard(tmp_path, rows, nl=["fetchUserProfile"])
    assert fired == {"r1": "exactName"}


def test_part_jaccard_half_to_an_eval_name_query_is_dropped_near_name_and_a_far_name_is_kept(stubbed, tmp_path):
    rows = [row("half", "alpha", "alphaBeta"), row("far", "alpha", "zuluYankee"),
            row("low", "alpha", "alphaQuebecRomeoSierra")]
    kept, fired, _, _ = run_guard(tmp_path, rows, names=["alphaBetaGammaDelta"])
    assert fired == {"half": "nearName"}  # 2/4 = 0.5 >= 0.4; "low" has 1/6 < 0.4
    assert [r["id"] for r in kept] == ["far", "low"]


def test_near_name_reads_name_shaped_eval_queries_only(stubbed, tmp_path):
    rows = [row("half", "alpha", "alphaBeta")]
    kept, fired, _, _ = run_guard(tmp_path, rows, nl=["alphaBetaGammaDelta"])
    assert fired == {} and len(kept) == 1


def test_embedding_closeness_at_the_cosine_threshold_drops_the_row(stubbed, tmp_path):
    stubbed["cos"] = {"closeName": G.COSINE, "farName": G.COSINE - 0.01}
    rows = [row("c", "alpha", "closeName"), row("f", "alpha", "farName")]
    kept, fired, _, _ = run_guard(tmp_path, rows)
    assert fired == {"c": "embed"} and [r["id"] for r in kept] == ["f"]


def test_a_positive_in_code_hits_drops_the_row_but_a_negative_is_removed_from_the_row_only(stubbed, tmp_path):
    stubbed["code"] = {"pos-bad", "neg-bad"}
    rows = [row("pos", "alpha", "wxyzOne", positives=("pos-bad", "ok")),
            row("neg", "alpha", "wxyzTwo", positives=("fine",), negatives=("n1", "neg-bad", "n2"))]
    kept, fired, removed, _ = run_guard(tmp_path, rows)
    assert fired == {"pos": "code"}
    assert [r["id"] for r in kept] == ["neg"]
    assert [c["key"] for c in kept[0]["negatives"]] == ["n1", "n2"]
    assert removed == 3 - 2


def test_repo_identity_drops_every_row_of_the_repo(stubbed, tmp_path):
    stubbed["bad"] = ["alpha"]
    rows = [row("a1", "alpha", "wxyzOne"), row("a2", "alpha", "wxyzTwo"), row("b1", "beta", "wxyzThree")]
    kept, fired, _, report = run_guard(tmp_path, rows)
    assert fired == {"a1": "repo", "a2": "repo"}
    assert [r["id"] for r in kept] == ["b1"] and report["badRepos"] == ["alpha"]


def test_a_row_failing_several_checks_is_counted_once_under_the_first_in_checks_order(stubbed, tmp_path):
    stubbed["bad"] = ["alpha"]
    stubbed["code"] = {"pos-bad"}
    stubbed["cos"] = {"parseHTTPRequest": 0.99, "alphaBeta": 0.99, "codeAndEmbed": 0.99}
    rows = [row("all", "alpha", "parseHTTPRequest", positives=("pos-bad",)),
            row("exact", "beta", "parseHTTPRequest", positives=("pos-bad",)),
            row("near", "beta", "alphaBeta", positives=("pos-bad",)),
            row("embed", "beta", "codeAndEmbed", positives=("pos-bad",)),
            row("code", "beta", "wxyzCode", positives=("pos-bad",))]
    _, fired, _, _ = run_guard(tmp_path, rows, names=["parseHTTPRequest", "alphaBetaGamma"])
    assert fired == {"all": "repo", "exact": "exactName", "near": "nearName", "embed": "embed", "code": "code"}
    assert list(NM.CHECKS) == ["repo", "exactName", "nearName", "embed", "code"]


def test_a_pin_mismatch_stops_the_guard(stubbed, tmp_path, monkeypatch):
    monkeypatch.setattr(G, "verify_pins", lambda root, pins=None: ["a.jsonl differs"])
    with pytest.raises(SystemExit, match="differ from their pins"):
        run_guard(tmp_path, [row("r", "alpha", "wxyzOne")])


# ---- sampling and ids (behaviour 7) --------------------------------------------------------------
def pool(n, split="train", lang="go", repo="alpha"):
    return [dict(row(f"{repo}-c{i:05d}", repo, f"nm{i}xx"), split=split, language=lang) for i in range(n)]


def test_sample_takes_up_to_the_split_count_in_pool_order_and_reproduces(monkeypatch):
    monkeypatch.setattr(NM, "COUNTS", {"train": 5, "dev": 3})
    kept = pool(20) + pool(20, split="dev") + pool(20, lang="rust")
    a = NM.sample(kept, "train", "go")
    assert len(a) == 5 and all(r["split"] == "train" and r["language"] == "go" for r in a)
    assert [r["id"] for r in a] == sorted(r["id"] for r in a)
    assert a == NM.sample(kept, "train", "go")
    assert len(NM.sample(kept, "dev", "go")) == 3
    assert len(NM.sample(pool(2), "train", "go")) == 2
    assert [r["id"] for r in NM.sample(kept, "train", "go")] != [r["id"] for r in NM.sample(kept, "train", "rust")]


# ---- stop rule (behaviour 8) ---------------------------------------------------------------------
def test_stop_reasons_drop_share_and_go_floor():
    supply = {("train", "go"): 100, ("dev", "rust"): 100}
    drops = {("train", "go"): Counter(exactName=20), ("dev", "rust"): Counter(embed=21)}
    reasons = NM.stop_reasons(supply, drops, {("train", "go"): 800}, full=True)
    assert len(reasons) == 1 and "dev rust" in reasons[0] and "21.0%" in reasons[0]
    assert NM.stop_reasons({("train", "go"): 100}, {("train", "go"): Counter()}, {("train", "go"): 699}, full=True) \
        == [f"train go: 699 rows < {NM.MIN_GO_TRAIN}"]
    assert NM.stop_reasons({("train", "go"): 100}, {("train", "go"): Counter()}, {("train", "go"): 699}, full=False) == []
    assert NM.stop_reasons({("train", "go"): 100}, {("train", "go"): Counter()}, {("train", "go"): NM.MIN_GO_TRAIN},
                           full=True) == []


# ---- main: split separation, stop rule, dry run, manifest (behaviours 4, 7, 8, 9) ----------------
class World:
    def __init__(self, root):
        self.root = Path(root)
        self.vdir = self.root / "v"
        (self.vdir / "nodes").mkdir(parents=True)
        self.corpora = {"alpha": {"language": "go", "split": "train"}, "beta": {"language": "go", "split": "dev"},
                        "gamma": {"language": "python", "split": "train"}}
        self.texts = {}
        for repo in self.corpora:
            lang = self.corpora[repo]["language"]
            rows = [node(repo, i, f"{repo}Func{i:02d}", language=lang) for i in range(30)]
            (self.vdir / "nodes" / f"{repo}.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
            self.texts.update({r["key"]: f"func {r['name']}" for r in rows})
        self.drop = set()

    def patch(self, mp):
        mp.setenv("GMESH_DATA", str(self.root / "data"))
        mp.setattr(NM.C, "version_dir", lambda v: self.vdir)
        mp.setattr(NM.C, "corpora", lambda path=None: self.corpora)
        mp.setattr(NM, "windows_texts", lambda: self.texts)
        mp.setattr(G, "default_eval_work", lambda: self.root / "work")

        def guard(rows, nodes, corpora, eval_root, eval_work, cache_dir, threads):
            fired = {r["id"]: "exactName" for r in rows if r["text"] in self.drop}
            return [r for r in rows if r["id"] not in fired], fired, 0, {"evalQueries": 0}
        mp.setattr(NM, "guard", guard)
        mp.setattr(NM, "MIN_GO_TRAIN", 1)

    def run(self, *args):
        return NM.main(["--out", str(self.root / "out")] + list(args))


@pytest.fixture
def world(tmp_path, monkeypatch):
    w = World(tmp_path)
    w.patch(monkeypatch)
    return w


def read_out(w, split):
    p = w.root / "out" / f"{split}.jsonl"
    return [json.loads(x) for x in p.read_text().splitlines()]


def test_train_repos_land_only_in_train_and_dev_repos_only_in_dev_with_sequential_ids(world, capsys):
    assert world.run() == 0
    train, dev = read_out(world, "train"), read_out(world, "dev")
    assert {r["repo"] for r in train} == {"alpha", "gamma"} and {r["split"] for r in train} == {"train"}
    assert {r["repo"] for r in dev} == {"beta"} and {r["split"] for r in dev} == {"dev"}
    for rows in (train, dev):
        for repo in {r["repo"] for r in rows}:
            ids = [r["id"] for r in rows if r["repo"] == repo]
            assert ids == [f"{repo}-n{i:04d}" for i in range(1, len(ids) + 1)]


def test_counts_are_capped_per_split_and_language_and_the_build_reproduces(world, monkeypatch, capsys):
    monkeypatch.setattr(NM, "COUNTS", {"train": 7, "dev": 4})
    assert world.run() == 0
    train, dev = read_out(world, "train"), read_out(world, "dev")
    assert Counter(r["language"] for r in train) == {"go": 7, "python": 7} and len(dev) == 4
    first = (world.root / "out" / "train.jsonl").read_bytes()
    assert world.run() == 0
    assert (world.root / "out" / "train.jsonl").read_bytes() == first


def test_guard_drops_over_twenty_percent_stop_the_build_with_exit_1_and_nothing_written(world, capsys):
    world.drop = {f"betaFunc{i:02d}" for i in range(10)}  # 10 of 30 dev rows
    assert world.run() == 1
    assert not (world.root / "out").exists()
    assert "STOP (owner, M3)" in capsys.readouterr().out


def test_an_owner_accepted_drop_share_writes_the_build_and_records_the_reasons(world, capsys):
    world.drop = {f"betaFunc{i:02d}" for i in range(10)}  # 10 of 30 dev rows
    assert world.run("--accept-drop-share") == 0
    man = json.loads((world.root / "out" / "manifest.json").read_text())
    assert len(man["ownerAcceptedStops"]) == 1 and man["ownerAcceptedStops"][0].startswith("dev go: guard drops 10 of 30")


def test_an_accepted_drop_share_never_passes_the_go_floor(world, monkeypatch, capsys):
    monkeypatch.setattr(NM, "MIN_GO_TRAIN", 700)
    world.drop = {f"betaFunc{i:02d}" for i in range(10)}
    assert world.run("--accept-drop-share") == 1 and not (world.root / "out").exists()


def test_a_build_without_stops_records_no_accepted_reasons(world, capsys):
    assert world.run("--accept-drop-share") == 0
    assert json.loads((world.root / "out" / "manifest.json").read_text())["ownerAcceptedStops"] == []


def test_the_go_floor_stops_a_full_build_but_not_a_repos_subset(world, monkeypatch, capsys):
    monkeypatch.setattr(NM, "MIN_GO_TRAIN", 700)
    assert world.run() == 1 and not (world.root / "out").exists()
    assert world.run("--repos", "alpha", "beta") == 0
    assert (world.root / "out" / "train.jsonl").exists()


def test_dry_run_writes_nothing_and_exits_0_even_when_the_stop_rule_fires(world, monkeypatch, capsys):
    world.drop = {json.loads(l)["name"] for l in (world.vdir / "nodes" / "beta.jsonl").read_text().splitlines()}
    assert world.run("--dry") == 0
    assert not (world.root / "out").exists()
    assert "STOP (owner, M3)" in capsys.readouterr().out


def test_a_repos_subset_without_an_out_is_refused_before_anything_is_written(world, tmp_path):
    with pytest.raises(SystemExit) as e:
        NM.main(["--repos", "alpha"])
    assert e.value.code == 2
    assert not (tmp_path / "data").exists()


def test_manifest_has_the_sha256_of_each_written_file_the_seed_counts_and_the_predicate_sha(world, capsys):
    world.drop = {"alphaFunc03"}
    assert world.run() == 0
    out = world.root / "out"
    man = json.loads((out / "manifest.json").read_text())
    assert man["files"] == {f"{s}.jsonl": hashlib.sha256((out / f"{s}.jsonl").read_bytes()).hexdigest()
                            for s in ("train", "dev")}
    assert man["seed"] == 761 and man["version"] == "names-v1"
    assert man["predicateSha256"] == hashlib.sha256(inspect.getsource(EM.mechanical_candidates).encode()).hexdigest()
    assert man["counts"]["train"]["go"] == len(read_out(world, "train")) - man["counts"]["train"]["python"]
    assert set(man) >= {"supply", "drops", "counts", "noText", "negativesRemovedByCode", "guard"}
    assert man["drops"]["train"]["go"] == {c: int(c == "exactName") for c in NM.CHECKS}
    assert man["supply"]["train"]["go"] == man["counts"]["train"]["go"] + 1
