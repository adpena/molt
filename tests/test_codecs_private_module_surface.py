from __future__ import annotations

import _codecs
import importlib.util
from pathlib import Path

from tests.stdlib_intrinsic_registry import intrinsic_registry, public_intrinsics

SOURCE = Path(__file__).resolve().parents[1] / "src/molt/stdlib/_codecs.py"


def test__codecs_public_surface_matches_expected_shape() -> None:
    """The provider has exactly the names of the host's C module.

    Its client `codecs` reads them while it starts, so a missing name stops
    every program that imports `codecs` (HF-1336).
    """
    spec = importlib.util.spec_from_file_location("_molt_private_codecs", SOURCE)
    assert spec is not None and spec.loader is not None
    provider = importlib.util.module_from_spec(spec)
    with intrinsic_registry(public_intrinsics(_codecs)):
        spec.loader.exec_module(provider)

    def functions(module: object) -> dict[str, object]:
        return {
            name: value
            for name, value in vars(module).items()
            if not name.startswith("__")
            # Windows code pages: listed as open in provider.md.
            and not name.startswith(("mbcs_", "oem_", "code_page_"))
        }

    assert functions(provider) == functions(_codecs)
