"""The root of g-mesh's out-of-git eval and training data.

`$GMESH_DATA` when set, else DEFAULT. A per-dataset variable (GM456_DATA,
GM730_DATA, ...) still overrides its own subdirectory (`subdir`).

Job TOMLs (eval/gpu/jobs) and eval/gpu/config.toml write a path under the root
as `$GMESH_DATA/<sub>`; `expand` resolves it, so a TOML names no machine's
layout. The shell scripts under eval/ repeat DEFAULT in their
`${GMESH_DATA:-...}` fallbacks and must change with it.

The eval data root (eval v2 corpora, runs, models) is separate: `$GMESH_EVAL_DATA`
when set, else EVAL_DEFAULT (`eval_root`). The shell scripts repeat EVAL_DEFAULT
in their `${GMESH_EVAL_DATA:-...}` fallbacks; their `$EVAL_DATA` (the v2
directory under it) overrides the whole path. variants.toml is read
by the Rust eval, which expands only `~/`, so its paths spell DEFAULT out.
"""

import os
from pathlib import Path

ENV = "GMESH_DATA"
DEFAULT = "~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-data"
EVAL_ENV = "GMESH_EVAL_DATA"
EVAL_DEFAULT = "~/Projects/ClaudeProjects/.data/g-mesh/g-mesh-eval-data"
PLACEHOLDERS = ("${GMESH_DATA}", "$GMESH_DATA")


def root():
    """`$GMESH_DATA` or DEFAULT, `~` expanded, as an absolute path with symlinks resolved."""
    return Path(os.path.expanduser(os.environ.get(ENV) or DEFAULT)).resolve()


def eval_root():
    """`$GMESH_EVAL_DATA` or EVAL_DEFAULT, `~` expanded, as an absolute path with symlinks resolved."""
    return Path(os.path.expanduser(os.environ.get(EVAL_ENV) or EVAL_DEFAULT)).resolve()


def subdir(name, env=None):
    """root()/name, or `$env` (resolved like root()) when that variable is set and non-empty."""
    v = os.environ.get(env) if env else None
    return Path(os.path.expanduser(v)).resolve() if v else root() / name


def expand(path):
    """`path` with a leading `$GMESH_DATA`/`${GMESH_DATA}` replaced by root() and `~` expanded."""
    s = str(path)
    for ph in PLACEHOLDERS:
        if s == ph or s.startswith(ph + "/"):
            return root() / s[len(ph):].lstrip("/")
    return Path(os.path.expanduser(s))


def collapse(path):
    """The inverse of expand for a local path: `$GMESH_DATA/<rel>` under root(), else
    `~/<rel>` under the home directory, else the absolute path."""
    p = Path(path).expanduser().resolve()
    r, home = root(), Path.home().resolve()
    if p.is_relative_to(r):
        rel = p.relative_to(r).as_posix()
        return PLACEHOLDERS[1] if rel == "." else f"{PLACEHOLDERS[1]}/{rel}"
    if p.is_relative_to(home):
        return f"~/{p.relative_to(home).as_posix()}"
    return str(p)
