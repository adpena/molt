from __future__ import annotations

from pathlib import Path
import sys

initial_path = tuple(sys.path)
_SOURCE_ROOT = str(Path(__file__).resolve().parent / "src")
if _SOURCE_ROOT not in sys.path:
    sys.path.insert(0, _SOURCE_ROOT)

from molt.pytest_memory_guard_bootstrap import observe_site_guard  # noqa: E402


startup = observe_site_guard(__file__, initial_path)
