"""Purpose: CPython 3.12+ stdlib API-gap semantic probe for `encodings.mbcs`."""

import contextlib
import hashlib
import importlib
import importlib.util
import io
import json
import sys

MODULE_NAME = "encodings.mbcs"
SPEC_ONLY_MODULES = ["antigravity"]
SPEC_ONLY_PREFIXES = ("tkinter", "turtle", "turtledemo")


def _digest_text(text: str) -> str:
    if not text:
        return ""
    return hashlib.sha256(text.encode("utf-8")).hexdigest()[:20]


def _spec_probe(module_name: str) -> dict[str, object]:
    spec = importlib.util.find_spec(module_name)
    if spec is None:
        return {
            "module": module_name,
            "status": "spec_missing",
        }
    locations = spec.submodule_search_locations
    return {
        "module": module_name,
        "status": "spec_only",
        "loader": type(spec.loader).__name__ if spec.loader is not None else None,
        "origin": spec.origin and spec.origin.removeprefix(importlib.__file__.removesuffix("importlib/__init__.py")),
        "is_package": bool(locations),
    }


def _module_api_digest(module: object) -> tuple[int, str, list[str]]:
    values = getattr(module, "__dict__", {})
    rows: list[tuple[str, str, bool]] = []
    for name, value in sorted(values.items()):
        if name.startswith("_"):
            continue
        rows.append((name, type(value).__name__, bool(callable(value))))
    payload = json.dumps(rows, separators=(",", ":"), ensure_ascii=True)
    digest = hashlib.sha256(payload.encode("utf-8")).hexdigest()[:20]
    head = [name for name, _, _ in rows[:10]]
    return len(rows), digest, head


def _is_spec_only(module_name: str) -> bool:
    if module_name in SPEC_ONLY_MODULES:
        return True
    for prefix in SPEC_ONLY_PREFIXES:
        if module_name == prefix or module_name.startswith(prefix + "."):
            return True
    return False


def _probe(module_name: str) -> dict[str, object]:
    if _is_spec_only(module_name):
        return _spec_probe(module_name)

    cap_stdout = io.StringIO()
    cap_stderr = io.StringIO()
    try:
        with (
            contextlib.redirect_stdout(cap_stdout),
            contextlib.redirect_stderr(cap_stderr),
        ):
            module = importlib.import_module(module_name)
    except BaseException as exc:  # noqa: BLE001
        # An engine's authored module location legitimately differs. Preserve
        # the complete message except that exact observed origin, and verify
        # that the import error names it rather than forging a reference path.
        import codecs

        origin_suffix = f" ({codecs.__file__})"
        error_text = str(exc)
        origin_matches = isinstance(exc, ImportError) and error_text.endswith(
            origin_suffix
        )
        if origin_matches:
            error_text = error_text[: -len(origin_suffix)]
        return {
            "module": module_name,
            "status": "import_error",
            "error_type": type(exc).__name__,
            "error_text": error_text,
            "origin_matches_codecs": origin_matches,
            "error_name": getattr(exc, "name", None),
            "error_path_matches_codecs": getattr(exc, "path", None) == codecs.__file__,
            "error_name_from": getattr(exc, "name_from", None),
            "stdout_digest": _digest_text(cap_stdout.getvalue()),
            "stderr_digest": _digest_text(cap_stderr.getvalue()),
        }

    public_count, api_digest, public_head = _module_api_digest(module)
    return {
        "module": module_name,
        "status": "ok",
        "public_count": public_count,
        "api_digest": api_digest,
        "public_head": public_head,
        "stdout_digest": _digest_text(cap_stdout.getvalue()),
        "stderr_digest": _digest_text(cap_stderr.getvalue()),
    }


def _cache_probe(module_name: str) -> dict[str, object]:
    missing = object()
    original = sys.modules.get(module_name, missing)
    marker = object()
    try:
        # A published object wins before provider or codec-capability checks.
        sys.modules[module_name] = marker
        assert importlib.import_module(module_name) is marker
        sys.modules[module_name] = None
        try:
            importlib.import_module(module_name)
        except BaseException as exc:  # noqa: BLE001
            none_error = (type(exc).__name__, str(exc))
        else:
            raise AssertionError("None in sys.modules must stop import")
    finally:
        if original is missing:
            del sys.modules[module_name]
        else:
            sys.modules[module_name] = original
    return {"identity": True, "none_error": none_error}


result = _probe(MODULE_NAME)
result["public_cache"] = _cache_probe(MODULE_NAME)
print(json.dumps(result, sort_keys=True, ensure_ascii=True))
