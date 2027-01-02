"""The guest of an image run: a program that the Rust compiler built.

One program makes one build, which links the executable that runs. For a judge
it also writes the rows, from the same document. The reply is the compiler's
own typed result, and the row of the program keeps it unchanged.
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
from typing import Any, TypedDict

import msgspec

from molt.capability_policy import split_capability_tokens
from tools.compat import backends

_REPO_ROOT = Path(__file__).resolve().parents[2]

# The entries that a program reaches choose its runtime.
DEFAULT_STDLIB_PROFILE = "auto"

Report = dict[str, Any]


class ImageStage(StrEnum):
    """The last stage that one program entered, in route order.

    The compiler reports the stages up to ``published``. How the program ended
    is its ``ImageEnd``."""

    NONE = "none"
    ADMIT = "admit"
    IMAGE_BIND = "image_bind"
    SEAL = "seal"
    PUBLISHED = "published"
    JUDGED = "judged"


class ImageEnd(StrEnum):
    """How one program ended. Each selected program has exactly one."""

    EQUAL = "equal"
    # CPython rejects the source, and Molt gives the same error.
    SOURCE_REJECTED = "source_rejected"
    # The guest ended as its expected-failure mark says.
    EXPECTED_FAILURE = "expected_failure"
    # The guest agrees with CPython, so its mark is wrong.
    UNEXPECTED_PASS = "unexpected_pass"
    DIFFERENT = "different"
    GUEST_CRASH = "guest_crash"
    GUEST_TIMEOUT = "guest_timeout"
    # The guest ran, and nothing judged it.
    NOT_COMPARED = "not_compared"
    # The reply of the compiler.
    REFUSED = "refused"
    FAILED = "failed"
    # The compiler gave no reply that holds.
    BUILD_CRASH = "build_crash"
    BUILD_TIMEOUT = "build_timeout"
    INVALID_REPLY = "invalid_reply"
    # The build request cannot state what the program declares.
    UNSUPPORTED = "unsupported"
    # No answer about the program.
    MEMORY = "memory"
    INTERRUPTED = "interrupted"
    INFRASTRUCTURE = "infrastructure"
    ITEM_TIMEOUT = "item_timeout"
    NO_ORACLE = "no_oracle"
    SKIPPED = "skipped"
    NOT_RUN = "not_run"

    @property
    def status(self) -> str:
        """The status of the program. Nothing else decides it on this route."""
        match self:
            case ImageEnd.EQUAL | ImageEnd.SOURCE_REJECTED | ImageEnd.EXPECTED_FAILURE:
                return "pass"
            case (
                ImageEnd.UNEXPECTED_PASS
                | ImageEnd.DIFFERENT
                | ImageEnd.GUEST_CRASH
                | ImageEnd.GUEST_TIMEOUT
                | ImageEnd.BUILD_TIMEOUT
                | ImageEnd.ITEM_TIMEOUT
            ):
                return "fail"
            case ImageEnd.MEMORY:
                return "oom"
            case ImageEnd.SKIPPED:
                return "skip"
            case ImageEnd.NOT_RUN:
                return "not_run"
            case _:
                # No verdict on the program, so the run is red.
                return "uncalibrated"


class Built(msgspec.Struct, tag="built", tag_field="status", frozen=True):
    image: Report


class Refused(msgspec.Struct, tag="refused", tag_field="status", frozen=True):
    refusals: list[dict[str, Any]]
    image: Report | None


class Failed(msgspec.Struct, tag="failed", tag_field="status", frozen=True):
    # The compiler owns the list of stages.
    stage: str
    error: str
    faults: list[dict[str, Any]]
    refusals: list[dict[str, Any]]
    image: Report | None


BuildReply = Built | Refused | Failed
_EXIT = {Built: 0, Refused: 1, Failed: 2}


class ImageRow(TypedDict):
    args: list[str]
    end: str
    reached: str
    error: str | None
    build: dict[str, Any] | None


@dataclass(frozen=True, slots=True)
class ImageObservation:
    """What the image route did with one program."""

    end: ImageEnd
    reached: ImageStage = ImageStage.NONE
    args: tuple[str, ...] = ()
    error: str | None = None
    build: BuildReply | None = None

    @classmethod
    def of(cls, result: backends.BackendResult) -> ImageObservation:
        """The observation of a finished result. A stop of the harness outranks
        what the route saw, because the route did not see all of it."""
        seen = result.image
        built = seen or cls(
            ImageEnd.INFRASTRUCTURE, error=result.detail or result.stderr
        )
        if result.infrastructure_failure is not None:
            return replace(built, end=ImageEnd.INFRASTRUCTURE)
        if result.guard_signal is not None:
            return replace(built, end=ImageEnd.INTERRUPTED)
        if result.timed_out:
            if seen is None:
                return replace(built, end=ImageEnd.ITEM_TIMEOUT)
            return replace(
                built,
                end=ImageEnd.BUILD_TIMEOUT
                if result.build_failed
                else ImageEnd.GUEST_TIMEOUT,
            )
        if result.resource_failure is not None:
            return replace(built, end=ImageEnd.MEMORY)
        return built

    def compared(
        self, *, equal: bool, source_rejected: bool, crashed: bool
    ) -> ImageObservation:
        """The observation after the comparison with CPython, which rejected the
        source (``source_rejected``) or ran it."""
        if source_rejected and self.end is ImageEnd.REFUSED:
            if not isinstance(self.build, Refused) or _rejection(self.build) is None:
                return self
            # Both reject the source. Their errors agree or differ.
            end = ImageEnd.SOURCE_REJECTED if equal else ImageEnd.DIFFERENT
        elif self.end is ImageEnd.NOT_COMPARED:
            end = (
                ImageEnd.EQUAL
                if equal
                else ImageEnd.GUEST_CRASH
                if crashed
                else ImageEnd.DIFFERENT
            )
        else:
            # A program with no guest keeps the reason why it has none.
            return self
        return replace(self, end=end)

    def row(self) -> ImageRow:
        return {
            "args": list(self.args),
            "end": self.end.value,
            "reached": self.reached.value,
            "error": self.error,
            "build": msgspec.to_builtins(self.build),
        }


def stage_counts(
    rows: Iterable[ImageRow], *, judged: bool
) -> dict[str, dict[str, int]]:
    """Programs, and the modules of their images, that entered each stage."""
    order = [stage for stage in ImageStage if judged or stage != ImageStage.JUDGED]
    counts = {stage.value: {"programs": 0, "modules": 0} for stage in order[1:]}
    for row in rows:
        image = (row["build"] or {}).get("image") or {}
        for stage in order[1 : order.index(ImageStage(row["reached"])) + 1]:
            counts[stage.value]["programs"] += 1
            counts[stage.value]["modules"] += image.get("modules", 0)
    return counts


def end_counts(rows: Iterable[ImageRow]) -> dict[str, int]:
    """Programs for each end. Each row has one end, so the counts add up to the
    number of rows."""
    counts = Counter(row["end"] for row in rows)
    return {end.value: counts[end.value] for end in ImageEnd if counts[end.value]}


def failure_counts(rows: Iterable[ImageRow]) -> dict[str, int]:
    """The ``failed`` programs for each stage that the compiler names."""
    stages = (
        (row["build"] or {})["stage"] for row in rows if row["end"] == ImageEnd.FAILED
    )
    return dict(Counter(stages).most_common())


class RefusalCount(TypedDict):
    programs: int
    only: int


def refusal_census(rows: Iterable[ImageRow]) -> dict[str, RefusalCount]:
    """The ``refused`` programs that each refusal kind stops, and those that it
    alone stops. A program can have several kinds."""
    census: dict[str, RefusalCount] = {}
    for row in rows:
        if row["end"] != ImageEnd.REFUSED:
            continue
        build = row["build"] or {}
        causes = [*build.get("refusals", ()), *_image_refusals(build.get("image"))]
        kinds = {cause["kind"] for cause in causes} - {"image"}
        for kind in kinds:
            count = census.setdefault(kind, {"programs": 0, "only": 0})
            count["programs"] += 1
            count["only"] += len(kinds) == 1
    return dict(
        sorted(census.items(), key=lambda entry: (-entry[1]["programs"], entry[0]))
    )


def _image_refusals(image: Report | None) -> list[dict[str, Any]]:
    return (image or {}).get("refusals", [])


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


class CArchive(msgspec.Struct, frozen=True):
    """The pinned C modules of one Python, and the archive of their objects."""

    path: str
    sha256: str
    modules: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class Toolchain:
    receipt: Path
    compiler: str
    c_archives: frozenset[CArchive]
    environment: Mapping[str, str]


@contextmanager
def toolchains(
    keys: Iterable[ToolchainKey],
    python: str,
    env: Mapping[str, str],
    build_profile: str,
) -> Generator[dict[ToolchainKey, Toolchain], None, None]:
    """One receipt for each key. The receipts live as long as the campaign.

    The capabilities change no compiler or runtime, so one command writes the
    receipts of all keys that differ only in them."""
    from tools import harness_memory_guard

    steps: dict[tuple[str, str], list[ToolchainKey]] = {}
    for key in sorted(set(keys)):
        steps.setdefault((key.stdlib_profile, key.tier), []).append(key)
    with tempfile.TemporaryDirectory(prefix="molt-image-toolchain-") as directory:
        root = Path(directory).resolve()
        found: dict[ToolchainKey, Toolchain] = {}
        for (profile, tier), group in steps.items():
            receipts = [root / f"{len(found) + at}.json" for at in range(len(group))]
            command = [python, "-m", "molt.cli", "internal-build-toolchain"]
            command += ["--stdlib-profile", profile, "--build-profile", build_profile]
            for key, receipt in zip(group, receipts, strict=True):
                command += ["--output", str(receipt)]
                command.append(f"--capabilities={key.capabilities}")
            step = {**env, "MOLT_CAPABILITY_TIER": tier}
            done = harness_memory_guard.guarded_completed_process(
                command,
                prefix="MOLT_DIFF",
                cwd=_REPO_ROOT,
                env=step,
            )
            if done.returncode or not all(map(Path.is_file, receipts)):
                raise RuntimeError(
                    f"no image toolchain for {group} ({done.returncode})\n{done.stderr}"
                )
            for key, receipt in zip(group, receipts, strict=True):
                content = json.loads(receipt.read_bytes())
                archives = frozenset(
                    CArchive(**row["archive"], modules=tuple(sorted(row["modules"])))
                    for python in content["pythons"]
                    if (row := python["c_modules"])
                )
                found[key] = Toolchain(
                    receipt, content["identity"]["compiler"]["path"], archives, step
                )
        yield found


def _importable(roots: Iterable[Path]) -> set[str]:
    """The first names that CPython can import from these directories."""
    names = set()
    for root in roots:
        for entry in root.iterdir() if root.is_dir() else ():
            name = entry.name if entry.is_dir() else entry.name.partition(".")[0]
            if (entry.is_dir() or entry.suffix in {".py", ".so", ".pyd"}) and (
                name.isidentifier() and name != "__pycache__"
            ):
                names.add(name)
    return names


def _request(
    file_path: str, context: backends.BackendExecutionContext, toolchain: Toolchain
) -> dict[str, Any]:
    env = context.environment
    script = Path(file_path).resolve()
    # The SDK gives the compiler's own `src`. The script's directory is first.
    given = {_REPO_ROOT / "src", script.parent}
    paths = [_REPO_ROOT / path for path in env["PYTHONPATH"].split(os.pathsep) if path]
    external = [path for path in paths if path not in given]
    # CPython imports any package on its path, so the image admits each one.
    packages = _importable(external)
    packages.update(
        env.get("MOLT_EXTERNAL_STATIC_PACKAGES", "").replace(",", " ").split()
    )
    return {
        "toolchain": str(toolchain.receipt),
        "cwd": str(_REPO_ROOT),
        "entry": {"script": str(script)},
        "project_root": None,
        "module_roots": [
            str(_REPO_ROOT / root)
            for root in env.get("MOLT_MODULE_ROOTS", "").split(os.pathsep)
            if root
        ],
        "lib_paths": [str(path) for path in external],
        "external_packages": sorted(packages),
        # The compiler refuses a receipt of another profile.
        "build_profile": context.build_profile,
        "stdlib_profile": context.stdlib_profile or DEFAULT_STDLIB_PROFILE,
    }


def _temporary(path: Path) -> dict[str, str]:
    return dict.fromkeys(("TMPDIR", "TEMP", "TMP"), str(path))


def _build(
    request: dict[str, Any],
    toolchain: Toolchain,
    context: backends.BackendExecutionContext,
    temporary: Path,
) -> BuildReply | backends.BackendResult:
    """One build command. A result without a reply is never a refusal.

    The request holds every fact of the program. The compiler can call the
    toolchain step again, so it runs in the environment of that step and never
    in the environment that the program declares for its guest."""
    env = {**toolchain.environment, **_temporary(temporary)}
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
        output = request["output"]
        files = (output["executable"], *(output["rows"] or {}).values())
        # A build publishes its files complete, and then only the reply can fail.
        made = isinstance(reply, Built) or (
            isinstance(reply, Failed) and reply.stage == "reply"
        )
        if set(map(os.path.isfile, files)) != {made}:
            raise ValueError("the output contradicts the reply")
        return reply
    except (msgspec.DecodeError, ValueError) as error:
        return done.as_build_failure(
            detail=f"invalid build reply: {error}", fallback="no build reply"
        )


def _reached(reply: BuildReply | None) -> ImageStage:
    if reply is None or reply.image is None:
        return ImageStage.NONE
    return ImageStage(reply.image["reached"])


def _rejection(reply: Refused) -> str | None:
    """The error that CPython prints, if the source is all that was refused."""
    causes = _image_refusals(reply.image)
    if [cause["kind"] for cause in causes] != ["entry_source"]:
        return None
    source = causes[0]["detail"]
    if (error := source["codegen_refusal"]) is None:
        error = source["diagnostic"]
        name = {"indentation": "IndentationError", "tab": "TabError"}.get(error["kind"])
        return f"{name or 'SyntaxError'}: {error['message']}"
    if (encoding := error["encoding_error"]) is None:
        return f"SyntaxError: {error['message']}"
    text = "".join(map(chr, encoding["object"]))
    return "UnicodeEncodeError: " + str(
        UnicodeEncodeError(
            encoding["encoding"],
            text,
            encoding["start"],
            encoding["end"],
            encoding["reason"],
        )
    )


def _explain(reply: Refused | Failed) -> str:
    """Every cause of the reply."""
    causes = [row for row in reply.refusals if row["kind"] != "image"]
    causes += _image_refusals(reply.image)
    head = "image refused:"
    if isinstance(reply, Failed):
        head = f"image {reply.stage} failed:"
        causes = reply.faults + causes
        if not causes:
            return f"{head} {reply.error}"
    return "\n  ".join([head, *(f"{row['kind']}: {row['text']}" for row in causes)])


Replay = Callable[
    [Mapping[str, Any], backends.BackendResult, str], backends.TirObservation
]


def run(
    file_path: str,
    *,
    context: backends.BackendExecutionContext,
    toolchains: Mapping[ToolchainKey, Toolchain],
    replay: Replay | None,
) -> backends.BackendResult:
    """Build one program and run it. ``replay`` judges the TIR of the same image."""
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
    replay: Replay | None,
    out_dir: Path,
) -> backends.BackendResult:
    env = backends._cross_build_env(context)
    temporary = out_dir / "tmp"
    temporary.mkdir()
    env.update(_temporary(temporary))
    rows = out_dir / "image.rows"
    executable = out_dir / f"{Path(file_path).stem}_molt"

    def stop(
        reason: str,
        end: ImageEnd,
        reply: BuildReply | None = None,
        failed: backends.BackendResult | None = None,
        rejection: str | None = None,
    ) -> backends.BackendResult:
        failed = failed or backends.BackendResult(
            None, reason, 1, build_failed=True, child_stderr=rejection
        )
        return replace(
            failed,
            detail=reason,
            tir=None
            if replay is None
            else backends.TirObservation.refused(reason)
            if rejection is None
            else backends.TirObservation.rejected_source(),
            image=ImageObservation(end, _reached(reply), context.args, reason, reply),
        )

    if context.include_modules:
        # The build request names no module. Never drop the declaration.
        return stop("the build request cannot include modules", ImageEnd.UNSUPPORTED)
    toolchain = toolchains[
        ToolchainKey.select(context.environment, context.capabilities)
    ]
    request = _request(file_path, context, toolchain)
    request["store"] = str(out_dir / "store")
    # The passes run again only for the scope that looks after each one. The
    # gates judge the TIR that the executable is made from.
    final = not (
        context.reference is not None
        and isinstance(corpus := context.reference[0], backends.TirCorpus)
        and corpus.policy.scope == backends.ReplayScope.PASSES
    )
    # Only the judge reads rows. A build without them links the objects of the
    # compiled library, as the build of a user does.
    request["output"] = {
        "rows": None if replay is None else {"final" if final else "source": str(rows)},
        "executable": str(executable),
    }
    reply = _build(request, toolchain, context, temporary)
    if isinstance(reply, backends.BackendResult):
        # The compiler exits with the status of its reply, and with no other.
        answered = reply.returncode in _EXIT.values()
        end = ImageEnd.INVALID_REPLY if answered else ImageEnd.BUILD_CRASH
        return stop(reply.detail, end, failed=reply)
    if isinstance(reply, Refused):
        return stop(
            _explain(reply), ImageEnd.REFUSED, reply, rejection=_rejection(reply)
        )
    if isinstance(reply, Failed):
        return stop(_explain(reply), ImageEnd.FAILED, reply)
    stage = _reached(reply)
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
    if replay is not None and not (
        result.timed_out
        or result.infrastructure_failure
        or result.resource_failure
        or result.guard_signal
    ):
        subject: Mapping[str, Any] = {"source": str(rows)}
        if final:
            digest = reply.image["late_tir"]["digest"]
            subject = {"final": {"path": str(rows), "digest": digest}}
        tir = replay(subject, result, str(executable))
        if tir.outcome in (
            backends.TirOutcome.AGREED,
            backends.TirOutcome.DIFFERENCE,
        ):
            stage = ImageStage.JUDGED
    return replace(
        result,
        tir=tir,
        image=ImageObservation(ImageEnd.NOT_COMPARED, stage, context.args, None, reply),
    )
