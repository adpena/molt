from __future__ import annotations

from molt.native_target import LinkDialect, NativeArtifactKind, NativeTargetSpec

from contextlib import contextmanager
from dataclasses import dataclass
from enum import Enum
import hashlib
from pathlib import Path
from typing import TYPE_CHECKING, Generator, Sequence

if TYPE_CHECKING:
    from molt.cli.native_link_manifest import NativeLinkInputs
    from molt.cli.source_extension_link_requirements import (
        SourceExtensionLinkRequirements,
    )

from molt import file_publication
from molt.llvm_linker_roles import executable_entrypoint_name
from molt.native_artifact_header import (
    NativeArtifactError,
    OBJECT_KINDS,
    read_native_artifact,
)
from molt.native_target_shape import (
    NativeObjectFormat,
    native_artifact_shape,
)


@dataclass(frozen=True, slots=True)
class SharedStdlibImage:
    path: Path
    program_data: tuple[str, ...]


def image_generation_witness(path: Path) -> str:
    return "molt_native_image_generation_" + path.parent.name


class NativeLinkerKind(str, Enum):
    SYSTEM = "system"
    LLD = "lld"
    MOLD = "mold"
    # `zig cc` links with zig's own linker, which runs no identical-code
    # folding and rejects the system linkers' flags that disable it.
    ZIG = "zig"


class NativeLinkOutput(str, Enum):
    """What a native link produces. Only a program's main executable sizes
    the main thread's stack; a shared image runs on its loader's threads."""

    EXECUTABLE = "executable"
    SHARED_IMAGE = "shared_image"


class NativeSymbolStrip(str, Enum):
    """What a plan leaves out of the image, and where.

    ``DEBUG_AT_LINK`` has the linker read no debug section (ld64 ``-S``, ELF
    ``--strip-debug``). A dev plan does so: the debug sections of the runtime's
    own crates are a third of a small program and most of its link, and no tool
    reads them from a program. The symbols stay, for a crash report and for
    profilers. A release plan removes the non-global symbols too.

    ``AT_LINK`` passes the strip to the linker (ld64 ``-x -S``, ELF
    ``--strip-all``), as Go's ``-ldflags=-s -w`` and rustc's ELF
    ``--strip-all`` do. The linked image is final: no tool rewrites it, and
    Apple ld's ad hoc signature stands. ``AFTER_LINK`` runs the strip tool on
    the linked image, for a linker that cannot omit every local symbol.
    """

    NONE = "none"
    DEBUG_AT_LINK = "debug-at-link"
    AT_LINK = "at-link"
    AFTER_LINK = "after-link"


@dataclass(frozen=True, slots=True)
class NativeLinkCapabilities:
    linker: NativeLinkerKind
    object_format: NativeObjectFormat
    explicit_no_icf_flag: str | None
    # Request Apple's ad hoc signature and published-output hint. This is
    # command intent, not proof of its signing identifier: Apple linker
    # versions differ in whether -final_output names executable signatures.
    requests_adhoc_signature: bool
    # The linker omits every non-global symbol on request. zig's Mach-O
    # linker keeps the local thunks it synthesizes under -x.
    strips_local_symbols: bool


@dataclass(frozen=True, slots=True)
class NativeLinkPolicy:
    preserve_function_identity: bool
    dead_strip: bool
    emit_relocations: bool
    symbol_strip: NativeSymbolStrip
    bolt_requested: bool


@dataclass(frozen=True, slots=True)
class NativeLinkSidecar:
    """Semantic linker input kept in a plan, not a shared filesystem leaf."""

    role: str
    planned_path: Path
    content: bytes
    command_index: int
    operand_prefix: str

    def fact(self) -> dict[str, object]:
        return {
            "role": self.role,
            "sha256": hashlib.sha256(self.content).hexdigest(),
            "size_bytes": len(self.content),
        }


@dataclass(frozen=True, slots=True)
class NativeLinkPlan:
    target: NativeTargetSpec
    capabilities: NativeLinkCapabilities
    policy: NativeLinkPolicy
    command: tuple[str, ...]
    linker_hint: str | None
    normalized_target: str | None
    sidecars: tuple[NativeLinkSidecar, ...] = ()
    selection_requirements: SourceExtensionLinkRequirements | None = None
    runtime_inputs: NativeLinkInputs | None = None

    def sidecar_facts(self) -> tuple[dict[str, object], ...]:
        return tuple(sidecar.fact() for sidecar in self.sidecars)


@contextmanager
def native_link_execution_command(
    plan: NativeLinkPlan,
    *,
    planned_output: Path,
    execution_output: Path,
    selection_arguments: Sequence[str] = (),
) -> Generator[list[str]]:
    """Own private sidecars while retargeting one typed plan for execution."""

    result = [*plan.command, *selection_arguments]
    matches = [
        index
        for index in range(1, len(result))
        if result[index - 1] == "-o" and result[index] == str(planned_output)
    ]
    if len(matches) != 1:
        raise RuntimeError(
            "Native link plan must contain exactly one canonical output operand; "
            f"found {len(matches)} for {planned_output}."
        )
    result[matches[0]] = str(execution_output)
    staged_sidecars: list[Path] = []
    try:
        for sidecar in plan.sidecars:
            expected = f"{sidecar.operand_prefix}{sidecar.planned_path}"
            if (
                sidecar.command_index < 0
                or sidecar.command_index >= len(result)
                or result[sidecar.command_index] != expected
            ):
                raise RuntimeError(
                    "Native link plan sidecar operand mismatch: "
                    f"{sidecar.role}, index {sidecar.command_index}, {expected}."
                )
            staged = file_publication.staged_file_path(
                sidecar.planned_path,
                purpose="native-link",
                suffix=sidecar.planned_path.suffix,
            )
            with staged.open("xb") as stream:
                staged_sidecars.append(staged)
                stream.write(sidecar.content)
            result[sidecar.command_index] = f"{sidecar.operand_prefix}{staged}"
        yield result
    finally:
        for staged in staged_sidecars:
            staged.unlink(missing_ok=True)


def native_artifact_link_arguments(
    path: Path, *, kind: NativeArtifactKind, target: NativeTargetSpec
) -> tuple[str, ...]:
    """Keep every compiler partition, without affecting other archive inputs."""
    if kind is NativeArtifactKind.OBJECT:
        return (str(path),)
    if kind is not NativeArtifactKind.ARCHIVE:
        raise ValueError(f"Unknown native artifact kind: {kind!r}.")
    return whole_archive_link_arguments(str(path), dialect=target.link_dialect)


def whole_archive_link_arguments(
    argument: str, *, dialect: LinkDialect
) -> tuple[str, ...]:
    """Force one archive through the selected driver without splitting its path."""
    if dialect is LinkDialect.MACHO:
        return ("-Xlinker", "-force_load", "-Xlinker", argument)
    if dialect is LinkDialect.COFF_MSVC:
        return ("-Xlinker", f"/WHOLEARCHIVE:{argument}")
    if dialect is LinkDialect.WASM:
        return ("--whole-archive", argument, "--no-whole-archive")
    if dialect in {LinkDialect.ELF_GNU, LinkDialect.COFF_GNU}:
        return (
            "-Xlinker",
            "--whole-archive",
            argument,
            "-Xlinker",
            "--no-whole-archive",
        )
    raise ValueError(f"Unknown archive link dialect: {dialect!r}.")


def validate_native_object_artifact(path: Path, target: NativeTargetSpec) -> None:
    """Admit one relocatable header with the exact requested target shape."""
    try:
        shape = native_artifact_shape(
            target.arch, target_triple=target.triple, object_format=target.object_format
        )
        read_native_artifact(path).admit(
            object_format=target.object_format,
            kinds=OBJECT_KINDS,
            shape=shape,
            exact_target=True,
        )
    except (NativeArtifactError, RuntimeError) as exc:
        raise RuntimeError(
            f"Native object output {path} is not a relocatable {target.object_format.value} "
            f"object for {target.arch}: {exc}; --emit obj must produce one actual object, "
            "never an archive or image."
        ) from exc


def is_zig_compiler_command(command: Sequence[str]) -> bool:
    return (
        len(command) >= 2
        and executable_entrypoint_name(Path(command[0])) == "zig"
        and command[1] in {"cc", "c++"}
    )


def native_linker_name_from_driver_command(
    command: Sequence[str],
    *,
    hinted: str | None = None,
) -> str | None:
    selected = hinted
    for arg in command:
        if arg.startswith("-fuse-ld="):
            selected = arg.split("=", 1)[1].strip().lower()
            break
    else:
        if is_zig_compiler_command(command):
            return NativeLinkerKind.ZIG.value
    name = Path(selected).name if selected else None
    if name in {
        "ld.lld",
        "ld.lld.exe",
        "ld64.lld",
        "ld64.lld.exe",
        "lld-link",
        "lld-link.exe",
    }:
        return "lld"
    if name in {"mold", "mold.exe"}:
        return "mold"
    return name


def _windows_main_stack_reserve(target: NativeTargetSpec) -> int:
    """The main thread's stack reservation a Windows image declares.

    Compiled Python runs on the program stack (molt-runtime
    state/program_stack.rs). Unix switches the main thread to it at the
    entry; on Windows a switched stack is a fiber, whose size is committed
    rather than reserved, so the PE header reserves it for the main thread
    and Windows commits pages as the stack reaches them.
    """
    from molt.cli.native_launch_abi_generated import (
        PROGRAM_STACK_RESERVE_BYTES_32,
        PROGRAM_STACK_RESERVE_BYTES_64,
    )

    if target.arch in {"x86_64", "aarch64"}:
        return PROGRAM_STACK_RESERVE_BYTES_64
    return PROGRAM_STACK_RESERVE_BYTES_32


def native_link_policy_flags(
    *,
    target: NativeTargetSpec,
    capabilities: NativeLinkCapabilities,
    output: NativeLinkOutput,
    msvc_driver: bool = False,
    dead_strip: bool = True,
) -> tuple[str, ...]:
    """Return one driver-ready deterministic and identity-preserving policy."""
    executable = output is NativeLinkOutput.EXECUTABLE
    if target.link_dialect is LinkDialect.COFF_GNU:
        if msvc_driver:
            raise RuntimeError("A COFF-GNU target cannot use the MSVC driver dialect.")
        flags = ["-Wl,--no-insert-timestamp"]
        if executable:
            flags.append(f"-Wl,--stack,{_windows_main_stack_reserve(target)}")
        if dead_strip:
            flags.append("-Wl,--gc-sections")
        if capabilities.explicit_no_icf_flag:
            flags.append(capabilities.explicit_no_icf_flag)
        return tuple(flags)
    if target.object_format is NativeObjectFormat.COFF:
        flags = ["/Brepro"]
        if executable:
            flags.append(f"/STACK:{_windows_main_stack_reserve(target)}")
        if dead_strip:
            flags.append("/OPT:REF")
        flags.append("/OPT:NOICF")
        if msvc_driver:
            return ("/link", *flags)
        return tuple(f"-Wl,{flag}" for flag in flags)
    if target.object_format is NativeObjectFormat.MACHO:
        from molt.cli.native_launch_abi_generated import (
            PROGRAM_STACK_MACHO_MAIN_BYTES,
        )

        # Symbol retention and dependency retention are separate obligations:
        # a whole-runtime image retains its code but needs no unused dylibs.
        # The program runs on the main thread's own stack, sized here, so
        # profilers can walk it (molt-runtime state/program_stack.rs).
        flags = ["-Wl,-dead_strip_dylibs"]
        if executable:
            flags.append(f"-Wl,-stack_size,{PROGRAM_STACK_MACHO_MAIN_BYTES:#x}")
        if dead_strip:
            flags.append("-Wl,-dead_strip")
        if capabilities.explicit_no_icf_flag:
            flags.append(capabilities.explicit_no_icf_flag)
        return tuple(flags)
    flags = ["-Wl,--gc-sections"] if dead_strip else []
    if capabilities.explicit_no_icf_flag:
        flags.append(capabilities.explicit_no_icf_flag)
    return tuple(flags)


def native_link_output_flags(
    *, capabilities: NativeLinkCapabilities, output: Path
) -> tuple[str, ...]:
    """Name the published binary to a link that writes a private stage.

    ``-adhoc_codesign`` signs x86_64 images too, which ld leaves unsigned
    by default. Classic Apple ld uses ``-final_output`` for the signing
    identifier; other versions may retain the private -o name. Publication
    inspects the actual signature and re-signs only when needed. This hint
    alone promises neither stage-independent bytes nor a skipped codesign
    pass. ``-Xlinker`` keeps a path with a comma intact.
    """
    if not capabilities.requests_adhoc_signature:
        return ()
    return ("-Wl,-adhoc_codesign", "-Xlinker", "-final_output", "-Xlinker", str(output))


def native_link_capabilities(
    *,
    target: NativeTargetSpec,
    linker_hint: str | None,
) -> NativeLinkCapabilities:
    linker = (
        NativeLinkerKind(linker_hint)
        if linker_hint
        in {
            NativeLinkerKind.LLD.value,
            NativeLinkerKind.MOLD.value,
            NativeLinkerKind.ZIG.value,
        }
        else NativeLinkerKind.SYSTEM
    )
    no_icf: str | None = None
    if linker is NativeLinkerKind.ZIG:
        no_icf = None
    elif target.link_dialect is LinkDialect.COFF_GNU:
        # GNU PE ld has no ICF; LLD's MinGW driver can explicitly disable it.
        no_icf = "-Wl,--icf=none" if linker is NativeLinkerKind.LLD else None
    elif target.object_format is NativeObjectFormat.COFF:
        no_icf = "-Wl,/OPT:NOICF"
    elif target.object_format is NativeObjectFormat.MACHO:
        no_icf = "-Wl,-no_deduplicate"
    elif linker in {NativeLinkerKind.LLD, NativeLinkerKind.MOLD}:
        no_icf = "-Wl,--icf=none"
    return NativeLinkCapabilities(
        linker=linker,
        object_format=target.object_format,
        explicit_no_icf_flag=no_icf,
        requests_adhoc_signature=(
            target.object_format is NativeObjectFormat.MACHO
            and linker is NativeLinkerKind.SYSTEM
        ),
        strips_local_symbols=not (
            target.object_format is NativeObjectFormat.MACHO
            and linker is NativeLinkerKind.ZIG
        ),
    )


def native_link_policy(
    *,
    target: NativeTargetSpec,
    capabilities: NativeLinkCapabilities,
    profile: str,
    keep_symbols: bool,
    bolt_requested: bool,
) -> NativeLinkPolicy:
    if bolt_requested:
        if profile != "release":
            raise RuntimeError("BOLT requires the release build profile.")
        if error := target.bolt_support_error:
            raise RuntimeError(error)
    # A BOLT plan keeps symbols and relocations; its executor strips the
    # optimized image.
    if (
        target.object_format not in {NativeObjectFormat.ELF, NativeObjectFormat.MACHO}
        or keep_symbols
        or bolt_requested
    ):
        symbol_strip = NativeSymbolStrip.NONE
    elif profile != "release":
        symbol_strip = NativeSymbolStrip.DEBUG_AT_LINK
    elif capabilities.strips_local_symbols:
        symbol_strip = NativeSymbolStrip.AT_LINK
    else:
        symbol_strip = NativeSymbolStrip.AFTER_LINK
    return NativeLinkPolicy(
        preserve_function_identity=True,
        dead_strip=True,
        emit_relocations=bolt_requested,
        symbol_strip=symbol_strip,
        bolt_requested=bolt_requested,
    )


def native_link_debug_strip_flags(target: NativeTargetSpec) -> tuple[str, ...]:
    """Return the driver flags of a ``DEBUG_AT_LINK`` strip."""
    if target.object_format is NativeObjectFormat.MACHO:
        return ("-Wl,-S",)
    if target.object_format is NativeObjectFormat.ELF:
        return ("-Wl,--strip-debug",)
    raise RuntimeError(
        "Link-time stripping has no policy for object format "
        f"{target.object_format.value!r}."
    )


def native_link_read_list(
    plan: NativeLinkPlan, path: Path
) -> tuple[str, tuple[str, ...]] | None:
    """The format of the list of files that the linker read, and the flags that
    write it to ``path``. None: this linker is not known to have such a list
    (GNU ld has one from 2.35)."""
    if plan.capabilities.linker is NativeLinkerKind.ZIG:
        return None
    if plan.target.object_format is NativeObjectFormat.MACHO:
        option, form = "-dependency_info", "darwin"
    elif (
        plan.target.object_format is NativeObjectFormat.ELF
        and plan.capabilities.linker in {NativeLinkerKind.LLD, NativeLinkerKind.MOLD}
    ):
        option, form = "--dependency-file", "make"
    else:
        return None
    return form, ("-Xlinker", option, "-Xlinker", str(path))


def native_link_strip_flags(target: NativeTargetSpec) -> tuple[str, ...]:
    """Return the driver flags of an ``AT_LINK`` strip.

    They remove what ``native_strip_flags`` removes after a link: ld64 ``-x``
    drops the non-global symbols and ``-S`` the debug-map stabs, both of
    which ``strip -x`` drops.
    """
    if target.object_format is NativeObjectFormat.MACHO:
        return ("-Wl,-x", "-Wl,-S")
    if target.object_format is NativeObjectFormat.ELF:
        return ("-Wl,--strip-all",)
    raise RuntimeError(
        "Link-time stripping has no policy for object format "
        f"{target.object_format.value!r}."
    )


def native_strip_flags(target: NativeTargetSpec) -> tuple[str, ...]:
    """Return object-format flags for the canonical LLVM/native strip family."""
    if target.object_format is NativeObjectFormat.MACHO:
        return ("-x",)
    if target.object_format is NativeObjectFormat.ELF:
        return ("--strip-all",)
    raise RuntimeError(
        "Post-link stripping has no policy for object format "
        f"{target.object_format.value!r}."
    )
