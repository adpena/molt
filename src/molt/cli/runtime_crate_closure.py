"""The runtime's Cargo crate closure, read only through a file reader.

The proof plan runs this file by path under any controller (`paths_from`),
so it imports nothing outside the standard library.
"""

from __future__ import annotations

import posixpath
import tomllib
from collections.abc import Callable


def runtime_wasm_signature_paths(read: Callable[[str], bytes]) -> tuple[str, ...]:
    """The runtime's crate closure over every feature, by repository path.

    The proof plan's `runtime-wasm-signatures` rule selects on it
    (`paths_from`), so a new runtime dependency selects the rule with no edit.
    It follows every non-dev path dependency, optional ones included, plus the
    workspace's path patches and each crate's declared build inputs: a
    superset of any one feature plan, read only through `read`.
    """
    workspace = tomllib.loads(read("Cargo.toml").decode())
    inherited = workspace.get("workspace", {}).get("dependencies", {})
    paths = {"Cargo.toml", "Cargo.lock"}
    for patches in workspace.get("patch", {}).values():
        paths.update(
            posixpath.normpath(spec["path"])
            for spec in patches.values()
            if isinstance(spec, dict) and "path" in spec
        )
    pending = ["runtime/molt-runtime"]
    while pending:
        crate = pending.pop()
        if crate in paths:
            continue
        paths.add(crate)
        manifest = tomllib.loads(read(f"{crate}/Cargo.toml").decode())
        metadata = manifest.get("package", {}).get("metadata", {}).get("molt", {})
        paths.update(
            posixpath.normpath(posixpath.join(crate, item))
            for item in metadata.get("build-inputs", [])
        )
        tables = [manifest] + list(manifest.get("target", {}).values())
        for table in tables:
            for kind in ("dependencies", "build-dependencies"):
                for name, spec in table.get(kind, {}).items():
                    base = crate
                    if isinstance(spec, dict) and spec.get("workspace") is True:
                        spec, base = inherited.get(name), "."
                    if isinstance(spec, dict) and "path" in spec:
                        pending.append(
                            posixpath.normpath(posixpath.join(base, spec["path"]))
                        )
    return tuple(sorted(paths))
