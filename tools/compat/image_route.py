"""The reference run's guest: a program that the Rust compiler built.

One program makes two calls of one command. The first writes the rows that the
TIR judge reads. The second links the executable that runs. The reply is the
compiler's own typed result, and the row of the program keeps it unchanged.
"""

from __future__ import annotations

import json
import os
import tempfile
from collections import Counter
from collections.abc import Callable, Generator, Iterable, Mapping
from contextlib import contextmanager
from dataclasses import dataclass, replace
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal, TypedDict

import msgspec

from molt.capability_policy import split_capability_tokens
from tools.compat import backends

_REPO_ROOT = Path(__file__).resolve().parents[2]

# The build command takes a fixed profile. The full one serves every program.
DEFAULT_STDLIB_PROFILE = "full"

# One program solves twice. These counts must not differ between the two.
_SHAPE = ("functions", "operations", "code_slots", "registry_rows")

Report = dict[str, Any]


class ImageStage(StrEnum):
    """The last stage that one program entered, in route order."""

    NONE = "none"
    ADMIT = "admit"
    IMAGE_BIND = "image_bind"
    SEAL = "seal"
    PUBLISHED = "published"
    JUDGED = "judged"
    EQUAL = "equal"


class Built(msgspec.Struct, tag="built", tag_field="status", frozen=True):
    image: Report


class Refused(msgspec.Struct, tag="refused", tag_field="status", frozen=True):
    refusals: list[dict[str, Any]]
    image: Report | None


class Failed(msgspec.Struct, tag="failed", tag_field="status", frozen=True):
    stage: Literal["toolchain", "sources", "image", "link"]
    error: str
    image: Report | None


BuildReply = Built | Refused | Failed
_EXIT = {Built: 0, Refused: 1, Failed: 2}


class ImageRow(TypedDict):
    args: list[str]
    reached: str
    error: str | None
    rows: dict[str, Any] | None
    executable: dict[str, Any] | None


@dataclass(frozen=True, slots=True)
class ImageObservation:
    """What the image route did with one program."""

    reached: ImageStage
    args: tuple[str, ...] = ()
    error: str | None = None
    rows: BuildReply | None = None
    executable: BuildReply | None = None

    def row(self) -> ImageRow:
        return {
            "args": list(self.args),
            "reached": self.reached.value,
            "error": self.error,
            "rows": msgspec.to_builtins(self.rows),
            "executable": msgspec.to_builtins(self.executable),
        }


def stage_counts(rows: Iterable[ImageRow]) -> dict[str, dict[str, int]]:
    """Programs, and the modules of their images, that entered each stage."""
    order = list(ImageStage)
    counts = {stage.value: {"programs": 0, "modules": 0} for stage in order[1:]}
    for row in rows:
        image = (row["rows"] or {}).get("image") or {}
        for stage in order[1 : order.index(ImageStage(row["reached"])) + 1]:
            counts[stage.value]["programs"] += 1
            counts[stage.value]["modules"] += image.get("modules", 0)
    return counts


@dataclass(frozen=True, slots=True, order=True)
class ToolchainKey:
    """The facts of one program that select a runtime and a C main."""

    stdlib_profile: str
    capabilities: str
    tier: str

    @classmethod
    def select(cls, environment: Mapping[str, str], capabilities: str) -> ToolchainKey:
        profile = backends.stdlib_profile_from_environment(environment)
        return cls(
            profile or DEFAULT_STDLIB_PROFILE,
            # The order of the names selects nothing.
            ",".join(sorted(set(split_capability_tokens(capabilities)))),
            environment.get("MOLT_CAPABILITY_TIER", ""),
        )


@dataclass(frozen=True, slots=True)
class Toolchain:
    receipt: Path
    compiler: str


@contextmanager
def toolchains(
    keys: Iterable[ToolchainKey], python: str, env: Mapping[str, str]
) -> Generator[dict[ToolchainKey, Toolchain], None, None]:
    """One receipt for each key. The receipts live as long as the campaign."""
    from tools import harness_memory_guard

    with tempfile.TemporaryDirectory(prefix="molt-image-toolchain-") as directory:
        found = {}
        for index, key in enumerate(sorted(set(keys))):
            receipt = Path(directory).resolve() / f"{index}.json"
            done = harness_memory_guard.guarded_completed_process(
                [
                    python,
                    "-m",
                    "molt.cli",
                    "internal-build-toolchain",
                    "--output",
                    str(receipt),
                    "--stdlib-profile",
                    key.stdlib_profile,
                    "--capabilities",
                    key.capabilities,
                ],
                prefix="MOLT_DIFF",
                cwd=_REPO_ROOT,
                env={**env, "MOLT_CAPABILITY_TIER": key.tier},
            )
            if done.returncode or not receipt.is_file():
                raise RuntimeError(
                    f"no image toolchain for {key} ({done.returncode})\n{done.stderr}"
                )
            compiler = json.loads(receipt.read_bytes())["compiler"]
            found[key] = Toolchain(receipt, compiler)
        yield found


def _request(
    file_path: str, context: backends.BackendExecutionContext, toolchain: Toolchain
) -> dict[str, Any]:
    env = context.environment
    script = Path(file_path).resolve()
    # The SDK gives the compiler's own `src`. The script's directory is first.
    given = {_REPO_ROOT / "src", script.parent}
    paths = [_REPO_ROOT / path for path in env["PYTHONPATH"].split(os.pathsep) if path]
    return {
        "toolchain": str(toolchain.receipt),
        "cwd": str(_REPO_ROOT),
        "entry": {"script": str(script)},
        "project_root": None,
        "module_roots": [
            root for root in env.get("MOLT_MODULE_ROOTS", "").split(os.pathsep) if root
        ],
        "lib_paths": [str(path) for path in paths if path not in given],
        "external_packages": env.get("MOLT_EXTERNAL_STATIC_PACKAGES", "")
        .replace(",", " ")
        .split(),
        "stdlib_profile": context.stdlib_profile or DEFAULT_STDLIB_PROFILE,
    }


def _build(
    request: dict[str, Any],
    toolchain: Toolchain,
    context: backends.BackendExecutionContext,
    env: dict[str, str],
) -> BuildReply | backends.BackendResult:
    """One build command. A result without a reply is never a refusal."""
    done = backends._guarded_run(
        [toolchain.compiler, "--build"],
        prefix="MOLT_DIFF",
        env=backends.compiler_environment(context, env),
        budget=context.budget,
        backend="native",
        phase="build",
        cwd=str(_REPO_ROOT),
        stdin=json.dumps(request).encode(),
    )
    if (
        done.timed_out
        or done.infrastructure_failure
        or done.resource_failure
        or done.guard_signal
    ):
        return done.as_build_failure(
            detail="the image build did not finish", fallback="no build reply"
        )
    try:
        reply = msgspec.json.decode(done.stdout or "", type=BuildReply)
        if done.returncode != _EXIT[type(reply)]:
            raise ValueError(f"exit status {done.returncode} contradicts the reply")
        ((_, path),) = request["output"].items()
        if isinstance(reply, Built) != os.path.isfile(path):
            raise ValueError("the output contradicts the reply")
        return reply
    except (msgspec.DecodeError, ValueError) as error:
        return done.as_build_failure(
            detail=f"invalid build reply: {error}", fallback="no build reply"
        )


def _reached(reply: BuildReply) -> ImageStage:
    return ImageStage(reply.image["reached"]) if reply.image else ImageStage.NONE


def _explain(reply: Refused | Failed) -> str:
    if isinstance(reply, Failed):
        return f"image {reply.stage} failed: {reply.error}"
    causes = [
        f"{cause['kind']} {cause['detail']}"
        for cause in reply.refusals
        if cause["kind"] != "image"
    ]
    causes += [cause["kind"] for cause in (reply.image or {}).get("refusals", ())]
    return "image refused: " + ", ".join(
        f"{cause} x{count}" for cause, count in sorted(Counter(causes).items())
    )


def run(
    file_path: str,
    *,
    context: backends.BackendExecutionContext,
    toolchains: Mapping[ToolchainKey, Toolchain],
    replay: Callable[[Path, backends.BackendResult, str], backends.TirObservation],
) -> backends.BackendResult:
    """Build one program twice, run it, and judge the rows of the same image."""
    return backends._with_adapter_scratch(
        "image",
        file_path,
        lambda out_dir: _run_owned(file_path, context, toolchains, replay, out_dir),
        environment=context.environment,
    )


def _run_owned(
    file_path: str,
    context: backends.BackendExecutionContext,
    toolchains: Mapping[ToolchainKey, Toolchain],
    replay: Callable[[Path, backends.BackendResult, str], backends.TirObservation],
    out_dir: Path,
) -> backends.BackendResult:
    env = backends._cross_build_env(context)
    temporary = out_dir / "tmp"
    temporary.mkdir()
    for name in ("TMPDIR", "TEMP", "TMP"):
        env[name] = str(temporary)
    paths = {
        "rows": out_dir / "image.rows",
        "executable": out_dir / f"{Path(file_path).stem}_molt",
    }
    replies: dict[str, BuildReply] = {}
    shapes: list[tuple[int, ...]] = []

    def observed(stage: ImageStage, error: str | None = None) -> ImageObservation:
        return ImageObservation(
            stage,
            context.args,
            error,
            replies.get("rows"),
            replies.get("executable"),
        )

    def stop(
        reason: str, stage: ImageStage, failed: backends.BackendResult | None = None
    ) -> backends.BackendResult:
        failed = failed or backends.BackendResult(None, reason, 1, build_failed=True)
        return replace(
            failed,
            detail=reason,
            tir=backends.TirObservation.refused(reason),
            image=observed(stage, reason),
        )

    if context.include_modules:
        # The build request names no module. Never drop the declaration.
        return stop("the build request cannot include modules", ImageStage.NONE)
    stage = ImageStage.NONE
    toolchain = toolchains[
        ToolchainKey.select(context.environment, context.capabilities)
    ]
    request = _request(file_path, context, toolchain)
    request["store"] = str(out_dir / "store")
    for kind, path in paths.items():
        request["output"] = {kind: str(path)}
        reply = _build(request, toolchain, context, env)
        if isinstance(reply, backends.BackendResult):
            return stop(reply.detail, stage, reply)
        replies[kind] = reply
        stage = _reached(reply)
        if not isinstance(reply, Built):
            return stop(_explain(reply), stage)
        shapes.append(tuple(reply.image[name] for name in _SHAPE))
    if shapes[0] != shapes[1]:
        return stop(f"two builds of one program differ: {shapes}", stage)
    executable = paths["executable"]
    result = backends._guarded_run(
        [str(executable), *context.args],
        prefix="MOLT_DIFF",
        env=env,
        budget=context.budget,
        backend="native",
        phase="first_run",
        cwd=str(_REPO_ROOT),
    )
    tir = None
    if not (
        result.timed_out
        or result.infrastructure_failure
        or result.resource_failure
        or result.guard_signal
    ):
        tir = replay(paths["rows"], result, str(executable))
        if tir.outcome in (
            backends.TirOutcome.AGREED,
            backends.TirOutcome.DIFFERENCE,
        ):
            stage = ImageStage.JUDGED
    return replace(result, tir=tir, image=observed(stage))
