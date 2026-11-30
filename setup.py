"""Place the native `molt` launcher's Cargo build in Molt's own Cargo target.

`[[tool.setuptools-rust.bins]]` in `pyproject.toml` builds `runtime/molt-launcher`
into the environment's scripts directory. Cargo writes where
`molt.dx.project_cargo_target_dir` selects for this source tree, so an editable
install builds where every other Molt Cargo build of the checkout does, never in
a second target (HF-250). `molt.dx` imports only the standard library, so the
isolated build environment reads it from `src/` without installing Molt.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path

from setuptools import setup

_SOURCE = Path(__file__).resolve().parent
sys.path.insert(0, os.fspath(_SOURCE / "src"))
try:
    from molt.dx import project_cargo_target_dir
finally:
    sys.path.pop(0)

os.environ["CARGO_TARGET_DIR"] = os.fspath(
    project_cargo_target_dir(_SOURCE, os.environ)
)
setup()
