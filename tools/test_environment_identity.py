"""Host launch identity shared by test selection and passing-result reuse.

This identity is independent of the native launcher's build-record protocol.
Environment exclusions come from the same registry used by that launcher.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys


def environment_identity(*, cwd: str) -> str:
    from molt.dx import generated_session_id
    from molt.environment_registry import SESSION_ENVIRONMENT_KEYS, load_registry

    environment = os.environ
    registry = load_registry()
    excluded = SESSION_ENVIRONMENT_KEYS
    if generated_session_id(environment):
        excluded = excluded | {"MOLT_SESSION_ID"}
    material = {
        "schema": "molt.test-environment.v1",
        "cwd": cwd,
        "interpreter": sys.executable,
        "interpreter_version": sys.version,
        "platform": sys.platform,
        "environment": {
            name: value
            for name, value in environment.items()
            if name not in excluded
            and not (name.startswith("MOLT_") and registry.is_output_neutral(name))
        },
    }
    # ASCII JSON preserves undecodable OS bytes through surrogate escapes.
    return hashlib.sha256(
        json.dumps(material, sort_keys=True, separators=(",", ":")).encode("ascii")
    ).hexdigest()
