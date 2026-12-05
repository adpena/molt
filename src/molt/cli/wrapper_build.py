from __future__ import annotations


import json
import os
import shlex
import sys
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence

from molt.build_products import BuildProducts
from molt.cli import progress as _progress
from molt.cli.backend_diagnostics import (
    _env_requests_backend_diagnostics,
    _forward_compilation_warnings,
)
from molt.cli.build_diagnostics import _emit_build_diagnostics
from molt.cli.command_runtime import _CLI_MEMORY_GUARD_PREFIX, _run_completed_command
from molt.cli.json_contract import (
    _coerce_json_path,
    _extract_json_errors,
    _extract_json_warnings,
    _extract_payload_text_list,
    _wrapper_build_payload_data,
)
from molt.cli.output import (
    coerce_process_text as _coerce_process_text,
    emit_json as _emit_json,
    fail as _fail,
    json_payload as _json_payload,
)
from molt.compiler_distribution import installed_compiler
from molt.file_publication import resolve_owned_path
from molt.guard_stems_generated import GuardStem
from molt.process_environment import ProcessEnvironment
from molt.source_root import compiler_source_root, installed_distribution_root


@dataclass(frozen=True)
class _WrapperBuildContract:
    output: Path
    consumer_output: Path
    bundle_root: Path | None
    artifacts: dict[str, Path]
    products: BuildProducts | None

    def verify_launch(self, *paths: Path) -> BuildProducts:
        products = self.products
        if products is None:
            raise ValueError("Build produced no verified launch artifact family")
        if any(path not in products.paths() for path in paths):
            raise ValueError(
                "Selected launch artifacts are outside the build publication"
            )
        products.verify()
        return products

    def renew_images(self, roles: Sequence[str], env: ProcessEnvironment) -> None:
        from molt.cli.product_store import record_stored_file_use
        from molt.dx import product_store_dir

        if roles:
            store = product_store_dir(compiler_source_root(), env)
            for role in roles:
                path = self.artifacts[role]
                if not record_stored_file_use(path, store):
                    raise ValueError(f"Launch product is no longer retained: {path}")


def _build_args_has_json_flag(args: Sequence[str]) -> bool:
    return any(arg == "--json" for arg in args)


def _build_args_has_python_version_flag(args: Sequence[str]) -> bool:
    return any(
        arg == "--python-version" or arg.startswith("--python-version=") for arg in args
    )


def _build_driver() -> tuple[str, ...]:
    """Select this installation's native build entry when it exists."""
    root = compiler_source_root()
    if installed_distribution_root(root) is not None:
        compiler = installed_compiler(root)
        if compiler is None:
            raise ValueError("Installed compiler manifest is missing; reinstall Molt")
        compiler.verify_launcher()
        launcher = resolve_owned_path(
            compiler.source_root.parent / compiler.launcher["path"]
        )
        return (os.fspath(launcher),)
    name = "molt.exe" if os.name == "nt" else "molt"
    sibling = Path(sys.executable).with_name(name)
    if sibling.is_file() and os.access(sibling, os.X_OK):
        with sibling.open("rb") as stream:
            if stream.read(2) != b"#!":
                return (os.fspath(sibling),)
    # Managed source-only Python environments do not install the command.
    return (sys.executable, "-P", "-m", "molt.cli")


def _emit_wrapper_build_success_signals(payload: Mapping[str, Any]) -> None:
    data = _wrapper_build_payload_data(payload)
    stdout = data.get("stdout")
    if isinstance(stdout, str) and stdout:
        print(stdout, end="")
    stderr = data.get("stderr")
    if isinstance(stderr, str) and stderr:
        print(stderr, end="", file=sys.stderr)
    for warning in _extract_json_warnings(payload):
        label = warning if warning.startswith("Warning:") else f"Warning: {warning}"
        print(label, file=sys.stderr)
    for message in _extract_payload_text_list(data.get("messages")):
        print(message, file=sys.stderr)
    diagnostics = data.get("compile_diagnostics")
    if isinstance(diagnostics, dict):
        _emit_build_diagnostics(
            diagnostics=diagnostics,
            diagnostics_path=None,
            json_output=False,
        )


def _parse_wrapper_build_contract_payload(
    payload: Any,
    *,
    json_output: bool,
    command: str,
) -> tuple[_WrapperBuildContract | None, int | None]:
    if not isinstance(payload, dict):
        return None, _fail(
            "Build JSON payload must be an object.",
            json_output,
            command=command,
        )
    if payload.get("status") != "ok":
        errors = _extract_json_errors(payload)
        message = "\n".join(errors) if errors else "Build did not succeed."
        return None, _fail(message, json_output, command=command)
    data = payload.get("data")
    if not isinstance(data, dict):
        return None, _fail(
            "Build JSON payload missing data.",
            json_output,
            command=command,
        )
    output = _coerce_json_path(data.get("output"))
    if output is None:
        return None, _fail(
            "Build output missing in JSON payload.",
            json_output,
            command=command,
        )
    consumer_output = _coerce_json_path(data.get("consumer_output")) or output
    bundle_root = _coerce_json_path(data.get("bundle_root"))
    raw_artifacts = data.get("artifacts")
    artifacts: dict[str, Path] = {}
    if raw_artifacts is not None:
        if not isinstance(raw_artifacts, dict):
            return None, _fail(
                "Build artifacts must be a JSON object.",
                json_output,
                command=command,
            )
        for key, value in raw_artifacts.items():
            if not isinstance(key, str) or not isinstance(value, str):
                return None, _fail(
                    "Build artifacts must map string keys to string paths.",
                    json_output,
                    command=command,
                )
            artifacts[key] = Path(value)
    products = None
    if reported_products := data.get("build_products"):
        try:
            products = BuildProducts.from_payload(reported_products)
            if products.consumer != consumer_output:
                raise ValueError("Build launch consumer differs from its publication")
        except ValueError as exc:
            return None, _fail(str(exc), json_output, command=command)
    return (
        _WrapperBuildContract(
            output=output,
            consumer_output=consumer_output,
            bundle_root=bundle_root,
            artifacts=artifacts,
            products=products,
        ),
        None,
    )


def _emit_wrapper_build_failure(
    *,
    command: str,
    json_output: bool,
    returncode: int,
    stdout: str,
    stderr: str,
) -> int:
    nested_payload: dict[str, Any] | None = None
    if stdout.strip():
        try:
            decoded = json.loads(stdout)
        except json.JSONDecodeError:
            decoded = None
        if isinstance(decoded, dict):
            nested_payload = decoded
    errors = _extract_json_errors(nested_payload) or ["build failed"]
    nested_data = _wrapper_build_payload_data(nested_payload)
    if json_output:
        data: dict[str, Any] = {"returncode": returncode}
        if stdout:
            data["build_stdout"] = stdout
        if stderr:
            data["build_stderr"] = stderr
        _emit_json(
            _json_payload(command, "error", data=data, errors=errors),
            json_output=True,
        )
        return returncode
    detail_parts: list[str] = []
    detail = "\n".join(errors).strip("\n")
    if detail:
        detail_parts.append(detail)
    nested_stderr = nested_data.get("stderr")
    if isinstance(nested_stderr, str) and nested_stderr.strip():
        detail_parts.append(nested_stderr.strip())
    nested_stdout = nested_data.get("stdout")
    if isinstance(nested_stdout, str) and nested_stdout.strip():
        detail_parts.append(nested_stdout.strip())
    if stderr.strip():
        detail_parts.append(stderr.strip())
    if nested_payload is None and stdout.strip():
        detail_parts.append(stdout.strip())
    detail = "\n".join(part for part in detail_parts if part).strip("\n")
    if not detail:
        detail = "Build failed"
    return _fail(detail, json_output=False, code=returncode, command=command)


@_progress.finish_after
def _run_wrapper_build(
    *,
    file_path: str | None,
    module: str | None,
    build_args: Sequence[str],
    env: ProcessEnvironment,
    project_root: Path,
    json_output: bool,
    command: str,
    verbose: bool,
    memory_guard_prefix: GuardStem | None = _CLI_MEMORY_GUARD_PREFIX,
) -> tuple[_WrapperBuildContract | None, float, int | None]:
    # Anchor the caller's lexical file selector before the child changes cwd.
    # Keep symlinks unresolved so each fence observes live selector resolution.
    if file_path is not None:
        file_path = os.fspath(Path(file_path).absolute())
    # Show progress when building (no silent hangs).
    if not json_output and not verbose:
        _source = Path(file_path).name if file_path else module or "module"
        _progress.notice(f"Compiling {_source}...")

    try:
        driver = _build_driver()
    except (OSError, ValueError) as exc:
        return None, 0.0, _fail(str(exc), json_output, command=command)
    build_cmd = [*driver, "build"]
    if not _build_args_has_json_flag(build_args):
        build_cmd.append("--json")
    build_cmd.extend(build_args)
    if module:
        build_cmd.extend(["--module", module])
    else:
        assert file_path is not None
        build_cmd.append(file_path)
    if verbose and not json_output:
        print(f"Build command: {shlex.join(build_cmd)}", file=sys.stderr)
    if command == "run":
        from molt.cli.native_run import export_nested_certificate

        env = export_nested_certificate(env)
    start = time.monotonic()
    build_res = _run_completed_command(
        build_cmd,
        env=env,
        cwd=project_root,
        capture_output=True,
        memory_guard_prefix=memory_guard_prefix,
    )
    duration = getattr(build_res, "elapsed_s", None)
    if duration is None:
        duration = time.monotonic() - start
    stdout = _coerce_process_text(build_res.stdout)
    stderr = _coerce_process_text(build_res.stderr)
    if build_res.returncode != 0:
        return (
            None,
            duration,
            _emit_wrapper_build_failure(
                command=command,
                json_output=json_output,
                returncode=build_res.returncode,
                stdout=stdout,
                stderr=stderr,
            ),
        )
    try:
        payload = json.loads(stdout.strip() or "{}")
    except json.JSONDecodeError:
        return (
            None,
            duration,
            _fail(
                "Failed to parse build JSON output.",
                json_output,
                command=command,
            ),
        )
    contract, contract_error = _parse_wrapper_build_contract_payload(
        payload,
        json_output=json_output,
        command=command,
    )
    if contract_error is not None:
        return None, duration, contract_error
    assert contract is not None
    if not json_output:
        _emit_wrapper_build_success_signals(payload)
        cache = _wrapper_build_payload_data(payload).get("cache")
        if (
            verbose
            and isinstance(cache, dict)
            and cache.get("hit_tier") == "build_record"
        ):
            print("Build record: hit", file=sys.stderr)
    if stderr and (
        verbose and not json_output or _env_requests_backend_diagnostics(env)
    ):
        sys.stderr.write(stderr)
        sys.stderr.flush()
    elif stderr and not json_output:
        _forward_compilation_warnings(stderr)
    return contract, duration, None
