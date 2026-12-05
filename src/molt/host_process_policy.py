"""Shared host process policy and Darwin SDK-verified ABI projections."""

import json
from pathlib import Path
from typing import Any

from molt.typed_cache import typed_cache


@typed_cache(maxsize=1)
def host_process_policy() -> dict[str, Any]:
    return json.loads(Path(__file__).with_suffix(".json").read_text(encoding="utf-8"))
