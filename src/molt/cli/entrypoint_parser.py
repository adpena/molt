from __future__ import annotations

import argparse
from pathlib import Path
from typing import Never, get_args
from molt.cli.build_request import BuildProfile, TypeHintPolicy, EmitMode
from molt.cli.run_tier import RunTier

from molt.backend_executable_names import CODEGEN_BACKENDS, default_codegen_backend
from molt.debug import DebugSubcommand
from molt.target_python_policy import DEFAULT_TARGET_PYTHON_SHORT_VERSION
from molt.cli import factgraph as _factgraph
from molt.cli.arg_helpers import (
    _BuildHelpFormatter,
    _MoltHelpFormatter,
    _add_debug_shared_selector_args,
)
from molt.cli.build_output_layout import (
    _BUILD_OR_DEPLOY_PROFILE_CHOICES,
    _BUILD_PROFILE_CHOICES,
    _DEPLOY_PROFILE_CHOICES,
)
from molt.cli.config_resolution import (
    STDLIB_PROFILE_CHOICES,
)
from molt.cli.dx_cli import add_dx_parser
from molt.cli.product_kinds import PRODUCT_KINDS
from molt.cli.source_extension_invocation import (
    SOURCE_EXTENSION_ABI_TIERS,
    add_source_extension_set_build_arguments,
)
from molt.wasm_optimization import WASM_OPT_LEVELS

_VALIDATE_SUITE_CHOICES = (
    "full",
    "smoke",
    "commands",
    "conformance",
    "bench",
    "custody-proof",
)

_CODEGEN_BACKEND_CHOICES = (*CODEGEN_BACKENDS, "auto")
_CODEGEN_BACKEND_HELP = (
    "Compilation backend. With auto, native release builds use "
    f"{default_codegen_backend(wasm=False, release=True)}, native dev builds use "
    f"{default_codegen_backend(wasm=False, release=False)}, and WebAssembly uses "
    f"{default_codegen_backend(wasm=True, release=False)}."
)


# The build options that change nothing but printed text: only the progress
# renderer reads them. The launcher's request key leaves them out
# (tools/gen_environment_registry.py renders the launcher's table from this
# tuple and the build parser). `--verbose` is not one: it selects the link
# policy (build_pipeline.defer_link_policy).
BUILD_PRESENTATION_OPTIONS = ("--progress", "--headless", "--quiet")


def _add_build_presentation(command_parser: argparse.ArgumentParser) -> None:
    command_parser.add_argument(
        "--progress",
        choices=("auto", "plain", "off"),
        default="auto",
        help="Build progress: terminal animation, plain phase lines, or off.",
    )
    command_parser.add_argument(
        "--headless",
        action="store_true",
        help="Use plain build progress without terminal control codes.",
    )
    command_parser.add_argument(
        "-q",
        "--quiet",
        action="store_true",
        help="Hide build progress and success messages; retain errors.",
    )


def _add_wasm_opt_level(command_parser: argparse.ArgumentParser) -> None:
    command_parser.add_argument(
        "--wasm-opt-level",
        choices=WASM_OPT_LEVELS,
        default=None,
        help=(
            "Post-link optimization for monolithic WASM. Use bounded for a "
            "short pass sequence with a lower build cost. Dev builds run no "
            "post-link optimizer unless a level is named; release builds default "
            "to the selected deployment profile's shipping level."
        ),
    )


def _add_build_parser(
    subparsers: argparse._SubParsersAction,
) -> argparse.ArgumentParser:
    build_parser = subparsers.add_parser(
        "build",
        help="Build a Python program",
        description="Compile a Python file to a native binary or WASM module.",
        formatter_class=_BuildHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt build app.py                      Build with default settings\n"
            "  molt build app.py --release             Optimized release build\n"
            "  molt build app.py --target wasm         Build for WebAssembly\n"
            "  molt build --module mypackage           Build a package by module name\n"
        ),
    )
    build_parser.add_argument("file", nargs="?", help="Path to Python source")
    build_parser.add_argument(
        "--module",
        help="Entry module name (uses pkg.__main__ when present).",
    )
    build_parser.add_argument(
        "--target",
        default=None,
        help=(
            "Build target: native (default), wasm, or a target triple "
            "(e.g., aarch64-unknown-linux-gnu, x86_64-unknown-linux-musl)."
        ),
    )
    build_parser.add_argument(
        "--release",
        action="store_true",
        default=False,
        help="Optimized release build (alias for --build-profile release).",
    )
    build_parser.add_argument(
        "--type-hints",
        choices=get_args(TypeHintPolicy),
        default=None,
        help="Apply type annotations to guide lowering and specialization.",
    )
    build_parser.add_argument(
        "--type-facts",
        help="Path to type facts JSON from `molt check`.",
    )
    build_parser.add_argument(
        "--python-version",
        default=None,
        help=(
            "Target Python major.minor semantics. Defaults from "
            "[tool.molt.build] or project.requires-python, then "
            f"{DEFAULT_TARGET_PYTHON_SHORT_VERSION}."
        ),
    )
    build_parser.add_argument(
        "--pgo-profile",
        help="Path to a Molt profile artifact (molt_profile.json) for PGO hints.",
    )
    build_parser.add_argument(
        "--pgo-collect",
        action="store_true",
        default=False,
        help=(
            "Instrument the compiled binary to collect PGO counters at runtime. "
            "The instrumented binary writes branch counts, call counts, and loop "
            "iteration counts to a profile JSON file on exit."
        ),
    )
    build_parser.add_argument(
        "--pgo-collect-output",
        help=(
            "Output path for the PGO collection profile (default: "
            "molt_pgo_collected.json in the project root). Only used with --pgo-collect."
        ),
    )
    build_parser.add_argument(
        "--runtime-feedback",
        help=(
            "Path to a Molt runtime feedback artifact "
            "(molt_runtime_feedback.json) for measured hot-function promotion hints."
        ),
    )
    build_parser.add_argument(
        "--output",
        help=(
            "Output path for the native binary or wasm artifact "
            "(relative to --out-dir when set, otherwise the project root for explicit paths; "
            "default final artifacts land under dist/ when omitted). "
            "If the path is a directory (or ends with a path separator), "
            "the default filename is used within that directory."
        ),
    )
    build_parser.add_argument(
        "--out-dir",
        help=(
            "Output directory for final artifacts (binary/wasm/object). "
            "Intermediates stay under MOLT_CACHE/build/<entry>-<identity> by default, "
            "within the cache retention budget. "
            "Native binaries otherwise default to MOLT_BIN."
        ),
    )
    build_parser.add_argument(
        "--sysroot",
        help=(
            "Sysroot path for native linking (relative paths resolve under the project "
            "root; defaults to MOLT_SYSROOT when set)."
        ),
    )
    build_parser.add_argument(
        "--emit",
        choices=get_args(EmitMode),
        default=None,
        help="Select which artifact to emit (native: bin/obj, wasm: wasm).",
    )
    build_parser.add_argument(
        "--linked",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Emit a linked wasm artifact (output_linked.wasm) alongside output.wasm.",
    )
    build_parser.add_argument(
        "--linked-output",
        help=(
            "Output path for the linked wasm artifact "
            "(relative to --out-dir when set, otherwise the project root for explicit paths; "
            "the default linked artifact lands under dist/ when omitted)."
        ),
    )
    build_parser.add_argument(
        "--require-linked",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require linked wasm output for wasm targets (fails if linking is unavailable).",
    )
    _add_wasm_opt_level(build_parser)
    build_parser.add_argument(
        "--precompile",
        action="store_true",
        default=None,
        help=(
            "After canonical manifest production, ask molt-wasm-host to publish "
            "a source-bound precompiled container for faster startup."
        ),
    )
    build_parser.add_argument(
        "--snapshot",
        action="store_true",
        default=False,
        help=(
            "Generate a non-restorable molt.snapshot.json metadata template "
            "alongside the WASM output. Records mount plan, capabilities, and "
            "complete linked or split-runtime execution identity; executable "
            "pause/resume snapshots are not yet supported."
        ),
    )
    build_parser.add_argument(
        "--split-runtime",
        action="store_true",
        default=False,
        help=(
            "Produce app.wasm, molt_runtime.wasm, worker.js and manifest.json. "
            "Pass --linked as well to emit a separate monolithic artifact. "
            "The shared runtime retains an app-independent ABI and the app "
            "uses LLVM's side-module link."
        ),
    )
    build_parser.add_argument(
        "--wasm-profile",
        choices=["auto", "full", "pure"],
        default=None,
        help=(
            "WASM import profile: auto (default) plans imports from observed IR; "
            "full registers all host imports; pure uses the same planner and "
            "fails closed for process/IO/time families in minimal pure-computation "
            "modules."
        ),
    )
    build_parser.add_argument(
        "--stdlib-profile",
        choices=list(STDLIB_PROFILE_CHOICES),
        default=None,
        help=(
            "Runtime stdlib profile intent: auto (default) selects the smallest "
            "reachable-feature tier; named tiers are explicit ceilings."
        ),
    )
    build_parser.add_argument(
        "--emit-ir",
        help="Write the lowered IR JSON to a file path.",
    )
    build_parser.add_argument(
        "--build-profile",
        choices=_BUILD_PROFILE_CHOICES,
        default=None,
        help="Build profile for backend/runtime (default: release).",
    )
    build_parser.add_argument(
        "--backend",
        choices=_CODEGEN_BACKEND_CHOICES,
        default="auto",
        help=_CODEGEN_BACKEND_HELP,
    )
    build_parser.add_argument(
        "--profile",
        choices=_BUILD_OR_DEPLOY_PROFILE_CHOICES,
        default=None,
        help=(
            "Build profile (dev/release) or legacy deployment platform/profile "
            "(cloudflare/browser/wasi/fastly)."
        ),
    )
    build_parser.add_argument(
        "--platform",
        choices=_DEPLOY_PROFILE_CHOICES,
        default=None,
        help="Deployment platform/profile (sets optimization defaults for the target platform).",
    )
    build_parser.add_argument(
        "--deterministic",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require deterministic inputs (lockfiles).",
    )
    build_parser.add_argument(
        "--deterministic-warn",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Warn instead of failing when deterministic lockfile checks fail.",
    )
    build_parser.add_argument(
        "--portable",
        action="store_true",
        default=False,
        help="Use baseline ISA (no host-specific CPU features). Ensures cross-machine reproducible codegen at ~5-15%% runtime cost.",
    )
    build_parser.add_argument(
        "--trusted",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Select the finite generated maximum built-in capability tier.",
    )
    build_parser.add_argument(
        "--cache",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Enable build cache under MOLT_CACHE (defaults to the OS cache).",
    )
    build_parser.add_argument(
        "--cache-dir",
        help="Override the build cache directory (default: MOLT_CACHE).",
    )
    build_parser.add_argument(
        "--cache-report",
        action="store_true",
        help="Print cache hit/miss details even without --verbose.",
    )
    build_parser.add_argument(
        "--rebuild",
        action="store_true",
        help="Disable the build cache (alias for --no-cache).",
    )
    build_parser.add_argument(
        "--respect-pythonpath",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Include PYTHONPATH entries as module roots during compilation.",
    )
    build_parser.add_argument(
        "-P",
        "--safe-path",
        action="store_true",
        help="Do not prepend the script directory or invocation cwd to import roots.",
    )
    build_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    build_parser.add_argument(
        "--capability-manifest",
        help="Path to a capability manifest file (toml/json/yaml) for build-time configuration.",
    )
    build_parser.add_argument(
        "--require-signed-manifest",
        action="store_true",
        default=False,
        help="Reject unsigned capability manifests. Requires --capability-manifest.",
    )
    build_parser.add_argument(
        "--audit-log",
        metavar="SINK:OUTPUT",
        help="Enable audit logging (e.g., 'jsonl:stderr', 'stderr:stderr')",
    )
    build_parser.add_argument(
        "--io-mode",
        choices=["real", "virtual", "callback"],
        default=None,
        help="IO mode: real (default), virtual (sandbox), callback (host-mediated)",
    )
    build_parser.add_argument(
        "--capture-link-inputs",
        action="store_true",
        default=False,
        help="Retain linker input buffers for installed admission (writes a full reproducer).",
    )
    build_parser.add_argument(
        "--diagnostics",
        action=argparse.BooleanOptionalAction,
        default=None,
        help=(
            "Enable compile diagnostics payloads (phase timings, module reasons, "
            "frontend lowering summaries)."
        ),
    )
    build_parser.add_argument(
        "--diagnostics-file",
        help=(
            "Optional path for compile diagnostics JSON (relative paths resolve "
            "under the build artifacts root). Implies --diagnostics."
        ),
    )
    build_parser.add_argument(
        "--diagnostics-verbosity",
        choices=["summary", "default", "full"],
        default=None,
        help=(
            "Select stderr build diagnostics detail level. "
            "JSON/file diagnostics remain complete."
        ),
    )
    build_parser.add_argument(
        "--lib-path",
        action="append",
        default=[],
        help="Additional directories to search for Python packages (repeatable).",
    )
    build_parser.add_argument(
        "--include-module",
        action="append",
        default=[],
        metavar="MODULE",
        help=(
            "Compile MODULE and what it imports although no static import reaches "
            "it, for code that imports it by a runtime name (repeatable; adds to "
            "[tool.molt.build] include-modules)."
        ),
    )
    build_parser.add_argument(
        "--bolt",
        action="store_true",
        default=False,
        help=(
            "Run BOLT post-link optimization on the output binary. "
            "Instruments, profiles with a training run, and reorders "
            "functions/basic blocks for optimal icache utilization. "
            "Requires llvm-bolt and a release Linux ELF x86_64/aarch64 build."
        ),
    )
    build_parser.add_argument(
        "--bolt-training-cmd",
        default=None,
        help=(
            "Custom training command for BOLT profiling (default: run the "
            "output binary with no arguments). Use {binary} as the explicit "
            "instrumented-binary placeholder. Only used with --bolt."
        ),
    )
    build_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    build_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    _add_build_presentation(build_parser)
    return build_parser


def _build_build_parser() -> argparse.ArgumentParser:
    """Project the public build grammar without constructing unrelated commands."""

    class RequestArgumentParser(argparse.ArgumentParser):
        def error(self, message: str) -> Never:
            # Wrapper callers own text/JSON diagnostics; argparse must not exit
            # their process or write an additional usage block to stderr.
            raise ValueError(message)

    parser = RequestArgumentParser(prog="molt")
    _add_build_parser(parser.add_subparsers(dest="command"))
    return parser


def _build_entrypoint_parser() -> argparse.ArgumentParser:
    from molt import __version__

    parser = argparse.ArgumentParser(
        prog="molt",
        usage="molt [-h] [--version] <command> [options]",
        description="The Molt Python compiler",
        formatter_class=_MoltHelpFormatter,
        epilog=(
            "Run 'molt <command> --help' for more information on a command.\n"
            "\n"
            "Examples:\n"
            "  molt build app.py                  Build a Python program\n"
            "  molt run app.py                    Build and run\n"
            "  molt run app.py --release          Build optimized and run\n"
            "  molt build app.py --target wasm    Build for WebAssembly\n"
            "  molt deploy cloudflare app.py      Deploy to Cloudflare Workers\n"
            "  molt test                          Run test suites\n"
        ),
    )
    parser.add_argument("--version", action="version", version=f"molt {__version__}")
    # Don't require command; show help when no args (like `go` with no args).
    subparsers = parser.add_subparsers(dest="command", title="commands")

    _add_build_parser(subparsers)

    _factgraph.add_factgraph_parser(
        subparsers,
        formatter_class=_BuildHelpFormatter,
        build_profile_choices=_BUILD_PROFILE_CHOICES,
    )

    extension_parser = subparsers.add_parser(
        "extension",
        help="Build and audit C extensions compiled against libmolt.",
    )
    extension_subparsers = extension_parser.add_subparsers(
        dest="extension_command", required=True
    )
    extension_build_parser = extension_subparsers.add_parser(
        "build",
        help="Compile a C extension against libmolt and emit a wheel + sidecar.",
    )
    extension_build_parser.add_argument(
        "--project",
        help="Project directory containing pyproject.toml (default: cwd).",
    )
    extension_build_parser.add_argument(
        "--out-dir",
        help="Output directory for wheel + extension_manifest.json (default: dist/).",
    )
    extension_build_parser.add_argument(
        "--module",
        help=(
            "Dotted extension module override. Required with --source-plan when "
            "[tool.molt.extension].module is not present."
        ),
    )
    extension_build_parser.add_argument(
        "--molt-abi",
        help=(
            "Molt C-API ABI version override "
            "(default: tool.molt.extension.molt_c_api_version or MOLT_C_API_VERSION)."
        ),
    )
    extension_build_parser.add_argument(
        "--abi-tier",
        choices=SOURCE_EXTENSION_ABI_TIERS,
        help=(
            "Extension ABI tier: source-compat uses include/molt/Python.h; "
            "cpython-abi uses runtime/molt-cpython-abi/include/Python.h."
        ),
    )
    extension_build_parser.add_argument(
        "--target",
        help="Target triple for extension build (default: native host target).",
    )
    extension_build_parser.add_argument(
        "--python-version",
        help=(
            "Target Python version recorded in the extension artifact "
            "(default: extension config, project.requires-python, then "
            f"{DEFAULT_TARGET_PYTHON_SHORT_VERSION})."
        ),
    )
    extension_build_parser.add_argument(
        "--source-plan",
        help=(
            "Upstream extension target plan. Meson intro-targets.json is "
            "supported for target/source membership; compile_commands.json "
            "owns per-source arguments."
        ),
    )
    extension_build_parser.add_argument(
        "--source-plan-target",
        help="Target id/name inside --source-plan (default: extension module leaf).",
    )
    extension_build_parser.add_argument(
        "--source-plan-source-root",
        help="Source root for resolving relative source-plan paths (default: project).",
    )
    extension_build_parser.add_argument(
        "--source-plan-build-root",
        help="Build root for resolving generated source-plan paths.",
    )
    extension_build_parser.add_argument(
        "--source-plan-compile-commands",
        help=(
            "compile_commands.json path for actual per-source compile arguments "
            "(default: <source-plan-build-root>/compile_commands.json)."
        ),
    )
    extension_build_parser.add_argument(
        "--source-plan-exclude-linked-static-library",
        action="append",
        dest="source_plan_exclude_linked_static_libraries",
        metavar="ARCHIVE",
        help=(
            "Name of a same-project static library (e.g. 'libnpymath.a' or "
            "'npymath') the source-plan target links but which a PRIMARY "
            "extension of the same package already statically exports. Its "
            "symbols are left undefined in this extension's object closure so "
            "they resolve against the primary at the final wasm link instead of "
            "duplicating (which would be a fatal wasm-ld 'duplicate symbol'). "
            "Repeat for multiple archives."
        ),
    )
    extension_build_parser.add_argument(
        "--capabilities",
        help=(
            "Capabilities allowlist/profiles override "
            "(default: tool.molt.extension.capabilities)."
        ),
    )
    extension_build_parser.add_argument(
        "--provided-capsules",
        action="append",
        help=(
            "Capsule provider declared by this extension; repeat for multiple "
            "capsules (default: tool.molt.extension.provided_capsules)."
        ),
    )
    extension_build_parser.add_argument(
        "--python-export",
        action="append",
        help=(
            "Dotted Python import/export name owned by this native artifact; "
            "repeat for package roots and module attributes."
        ),
    )
    extension_build_parser.add_argument(
        "--callable-export-json",
        action="append",
        help=(
            "JSON object describing one native callable export "
            "(module/name/binding/abi/symbol/provider_module/effects/deterministic)."
        ),
    )
    extension_build_parser.add_argument(
        "--support-file",
        action="append",
        help=(
            "Upstream support file to checksum and publish in support_files; "
            "repeat for provider Python sources or static support artifacts."
        ),
    )
    extension_build_parser.add_argument(
        "--deterministic",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require deterministic lockfile and reproducible wheel checks.",
    )
    extension_build_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    extension_build_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    extension_metadata_parser = extension_subparsers.add_parser(
        "metadata",
        help=(
            "Materialize Molt target metadata for upstream source-extension "
            "package builds."
        ),
    )
    extension_metadata_parser.add_argument(
        "--target",
        default="wasm",
        help="Target triple for package build metadata (default: wasm32-wasip1).",
    )
    extension_metadata_parser.add_argument(
        "--out-dir",
        required=True,
        help="Output directory for python3.pc, meson.cross, meson.native, and metadata sidecar.",
    )
    extension_metadata_parser.add_argument(
        "--python-version",
        required=True,
        help=(
            "Canonical CPython major.minor version for python3.pc and target "
            "metadata (for example, 3.12)."
        ),
    )
    extension_metadata_parser.add_argument(
        "--abi-tier",
        choices=SOURCE_EXTENSION_ABI_TIERS,
        help=(
            "Python C-API header tier for generated package metadata "
            "(default: source-compat)."
        ),
    )
    extension_metadata_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    extension_metadata_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    extension_produce_set_parser = extension_subparsers.add_parser(
        "produce-set",
        help=(
            "Build and atomically publish a registered source-extension set "
            "from upstream Meson metadata."
        ),
    )
    add_source_extension_set_build_arguments(
        extension_produce_set_parser, command="produce-set"
    )

    extension_attest_set_candidate_parser = extension_subparsers.add_parser(
        "attest-set-candidate",
        help=(
            "Build and validate an unregistered source-extension variant in "
            "detached candidate custody without publication authority."
        ),
    )
    add_source_extension_set_build_arguments(
        extension_attest_set_candidate_parser, command="attest-set-candidate"
    )

    extension_publish_set_candidate_parser = extension_subparsers.add_parser(
        "publish-set-candidate",
        help=(
            "Promote an exact sealed candidate only after its identity is "
            "registered; this command never builds package content."
        ),
    )
    extension_publish_set_candidate_parser.add_argument(
        "--candidate",
        required=True,
        help="Existing detached candidate bundle below package-candidates custody.",
    )
    extension_publish_set_candidate_parser.add_argument(
        "--expected-incumbent-seal-sha256",
        help=(
            "Required exact current canonical seal digest when replacing an "
            "existing seal."
        ),
    )
    extension_publish_set_candidate_parser.add_argument(
        "--expected-incumbent-identity-sha256",
        help=("Required current canonical identity when replacing an existing seal."),
    )
    extension_publish_set_candidate_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )

    extension_audit_parser = extension_subparsers.add_parser(
        "audit",
        help="Audit an extension manifest and wheel for ABI/capability compatibility.",
    )
    extension_audit_parser.add_argument(
        "--path",
        required=True,
        help="Path to a wheel, extension_manifest.json, or directory containing it.",
    )
    extension_audit_parser.add_argument(
        "--require-capabilities",
        action="store_true",
        help="Fail when the manifest capability list is empty.",
    )
    extension_audit_parser.add_argument(
        "--require-abi",
        help="Require an exact molt_c_api_version match.",
    )
    extension_audit_parser.add_argument(
        "--require-checksum",
        action="store_true",
        help="Require wheel and extension checksums in the manifest.",
    )
    extension_audit_parser.add_argument(
        "--require-loader-kind",
        help="Require an exact loader_kind manifest token.",
    )
    extension_audit_parser.add_argument(
        "--require-runtime-linkage",
        help="Require an exact runtime_linkage manifest token.",
    )
    extension_audit_parser.add_argument(
        "--require-artifact-kind",
        help="Require an exact artifact_kind manifest token.",
    )
    extension_audit_parser.add_argument(
        "--require-artifact-file",
        action="store_true",
        help="Fail when the manifest extension artifact path is missing or absent.",
    )
    extension_audit_parser.add_argument(
        "--require-object-closure",
        action="store_true",
        help="Fail when the manifest lacks reachable object-closure metadata.",
    )
    extension_audit_parser.add_argument(
        "--require-python-export",
        action="append",
        default=[],
        help=(
            "Require a manifest python_exports entry for a package/import owner; "
            "repeat for multiple required exports."
        ),
    )
    extension_audit_parser.add_argument(
        "--require-callable-export",
        action="append",
        default=[],
        help=(
            "Require a manifest callable_exports entry by dotted name; repeat "
            "for multiple required native callables."
        ),
    )
    extension_audit_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    extension_audit_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    extension_seal_parser = extension_subparsers.add_parser(
        "seal",
        help=(
            "Seal public export custody onto an existing validated static-link "
            "extension artifact."
        ),
    )
    extension_seal_parser.add_argument(
        "--path",
        required=True,
        help=(
            "Path to an extension_manifest.json or directory containing one. "
            "The manifest must already point at a valid static-link artifact."
        ),
    )
    extension_seal_parser.add_argument(
        "--out-dir",
        required=True,
        help="Output root for the sealed artifact, sidecars, and package init chain.",
    )
    extension_seal_parser.add_argument(
        "--python-export",
        action="append",
        default=[],
        help=(
            "Dotted Python import/export name to publish in the sealed sidecar; "
            "repeat for package roots and module attributes. When supplied, "
            "this replaces manifest python_exports in the sealed output."
        ),
    )
    extension_seal_parser.add_argument(
        "--callable-export-json",
        action="append",
        default=[],
        help=(
            "JSON object describing one native callable export to publish in "
            "the sealed sidecar. When supplied, this replaces manifest "
            "callable_exports in the sealed output."
        ),
    )
    extension_seal_parser.add_argument(
        "--support-file",
        action="append",
        default=[],
        help=(
            "Upstream support file to checksum and publish in the sealed "
            "support_files list; pass a path or JSON object with path/source "
            "to copy an upstream source to a stable sealed destination. Repeat "
            "for provider sources. When supplied, this replaces manifest "
            "support_files in the sealed output."
        ),
    )
    extension_seal_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    extension_seal_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    extension_scan_parser = extension_subparsers.add_parser(
        "scan",
        help=(
            "Scan extension sources for unsupported C/API usage against "
            "Molt's C/API surface; package headers come from package custody."
        ),
    )
    extension_scan_parser.add_argument(
        "--project",
        help="Project directory containing pyproject.toml (default: cwd).",
    )
    extension_scan_parser.add_argument(
        "--source",
        action="append",
        help=(
            "Source path to scan (repeatable). If omitted, uses "
            "tool.molt.extension.sources from pyproject.toml."
        ),
    )
    extension_scan_parser.add_argument(
        "--exclude-dir",
        action="append",
        default=[],
        help=(
            "Directory basename to skip while expanding source directories "
            "(repeatable)."
        ),
    )
    extension_scan_parser.add_argument(
        "--fail-on-missing",
        action="store_true",
        help="Return non-zero if unsupported C/API symbols are detected.",
    )
    extension_scan_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    extension_scan_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    internal_batch_parser = subparsers.add_parser(
        "internal-batch-build-server",
        help=argparse.SUPPRESS,
    )
    internal_batch_parser.add_argument(
        "--json", action="store_true", help=argparse.SUPPRESS
    )
    internal_batch_parser.add_argument(
        "--verbose", action="store_true", help=argparse.SUPPRESS
    )

    runtime_wasm_parser = subparsers.add_parser(
        "internal-runtime-wasm-build",
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--build-profile",
        choices=_BUILD_PROFILE_CHOICES,
        default="dev",
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--kind",
        choices=("shared", "reloc", "both"),
        default="both",
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--cargo-timeout",
        type=float,
        default=None,
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--stdlib-profile",
        choices=list(STDLIB_PROFILE_CHOICES),
        default=None,
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--runtime-feature",
        action="append",
        default=[],
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--no-simd",
        action="store_true",
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--freestanding",
        action="store_true",
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--json",
        action="store_true",
        help=argparse.SUPPRESS,
    )
    runtime_wasm_parser.add_argument(
        "--verbose",
        action="store_true",
        help=argparse.SUPPRESS,
    )

    # The program-independent inputs of `molt-backend --build`.
    toolchain_parser = subparsers.add_parser(
        "internal-build-toolchain",
        help=argparse.SUPPRESS,
    )
    toolchain_parser.add_argument(
        "--output", type=Path, action="append", required=True, help=argparse.SUPPRESS
    )
    toolchain_parser.add_argument(
        "--stdlib-profile",
        choices=list(STDLIB_PROFILE_CHOICES),
        required=True,
        help=argparse.SUPPRESS,
    )
    toolchain_parser.add_argument(
        "--build-profile",
        choices=_BUILD_PROFILE_CHOICES,
        default="dev",
        help=argparse.SUPPRESS,
    )
    # One for each --output, in the same order, or none at all.
    toolchain_parser.add_argument(
        "--capabilities", action="append", default=None, help=argparse.SUPPRESS
    )

    # `molt-backend --build` sends the C main that an `auto` receipt made, for
    # the runtime of the profile that a program needs.
    toolchain_parser.add_argument(
        "--main-stub", type=Path, default=None, help=argparse.SUPPRESS
    )
    # What the capabilities of that C main say of the program's source lines.
    toolchain_parser.add_argument(
        "--hides-source-lines", action="store_true", help=argparse.SUPPRESS
    )
    # The digest of the JSON on stdin: the capabilities of a request or a project,
    # as `received_capability_input` reads them. The stub that they make takes the
    # place of `--main-stub`.
    toolchain_parser.add_argument(
        "--capability-input", default=None, help=argparse.SUPPRESS
    )

    # Prewarms the backend compiler `molt build --target/--backend` admits.
    backend_build_parser = subparsers.add_parser(
        "internal-backend-build",
        help=argparse.SUPPRESS,
    )
    backend_build_parser.add_argument(
        "--target",
        default=None,
        help=argparse.SUPPRESS,
    )
    backend_build_parser.add_argument(
        "--backend",
        choices=_CODEGEN_BACKEND_CHOICES,
        default="auto",
        help=argparse.SUPPRESS,
    )
    # `auto` depends on the profile, so the prewarm names the one it serves;
    # release, as `molt build`'s own default.
    backend_build_parser.add_argument(
        "--build-profile",
        choices=_BUILD_PROFILE_CHOICES,
        default="release",
        help=argparse.SUPPRESS,
    )
    backend_build_parser.add_argument(
        "--cargo-timeout",
        type=float,
        default=None,
        help=argparse.SUPPRESS,
    )
    backend_build_parser.add_argument(
        "--json",
        action="store_true",
        help=argparse.SUPPRESS,
    )
    backend_build_parser.add_argument(
        "--verbose",
        action="store_true",
        help=argparse.SUPPRESS,
    )

    debug_parser = subparsers.add_parser(
        "debug",
        help="Inspect and retain canonical compiler debug artifacts.",
    )
    debug_subparsers = debug_parser.add_subparsers(
        dest="debug_subcommand",
        title="debug commands",
        required=True,
    )
    for debug_subcommand in DebugSubcommand:
        subparser = debug_subparsers.add_parser(
            debug_subcommand.value,
            help=f"Run canonical `{debug_subcommand.value}` debug flow.",
        )
        _add_debug_shared_selector_args(
            subparser, include_pass=debug_subcommand != DebugSubcommand.IR
        )
        if debug_subcommand == DebugSubcommand.IR:
            subparser.add_argument("source", help="Python source file to compile.")
        if debug_subcommand == DebugSubcommand.REPRO:
            subparser.add_argument(
                "source", help="Python source file to execute as a repro."
            )
        if debug_subcommand == DebugSubcommand.TRACE:
            subparser.add_argument("source", help="Python source file to trace.")
        if debug_subcommand == DebugSubcommand.TRACE:
            subparser.add_argument(
                "--family",
                action="append",
                help=(
                    "Trace family to enable. Repeat for multiple families; "
                    "defaults to all supported trace families."
                ),
            )
            subparser.add_argument(
                "--rebuild",
                action="store_true",
                help="Force a no-cache rebuild before executing the traced repro.",
            )
            subparser.add_argument(
                "--assert-no-pending-on-success",
                action="store_true",
                help="Enable the success-path pending-exception trap during traced execution.",
            )
        if debug_subcommand == DebugSubcommand.REPRO:
            subparser.add_argument(
                "--compare",
                action="store_true",
                help="Compare the repro against CPython instead of only running Molt.",
            )
            subparser.add_argument(
                "--python",
                help="Python executable used for compare mode.",
            )
            subparser.add_argument(
                "--rebuild",
                action="store_true",
                help="Force a no-cache rebuild before executing the repro.",
            )
        if debug_subcommand in {
            DebugSubcommand.REDUCE,
            DebugSubcommand.BISECT,
        }:
            subparser.add_argument(
                "input_path",
                help="Source or prior manifest path to inspect.",
            )
            subparser.add_argument(
                "--oracle-json",
                help="Canonical reduction/bisection oracle as a JSON object.",
            )
            subparser.add_argument(
                "--oracle-file",
                help="Path to a JSON file containing the canonical oracle.",
            )
            subparser.add_argument(
                "--eval-command",
                help=(
                    "Command executed for each candidate. It receives context via "
                    "MOLT_DEBUG_EVAL_* environment variables and may emit JSON on stdout."
                ),
            )
            subparser.add_argument(
                "--eval-timeout",
                type=int,
                default=30,
                help="Per-candidate evaluator timeout in seconds.",
            )
        if debug_subcommand == DebugSubcommand.BISECT:
            subparser.add_argument(
                "--passes",
                help="Comma-separated pass list for first-bad-pass bisection.",
            )
            subparser.add_argument(
                "--baseline-json",
                help="Baseline backend/profile/IC configuration as JSON.",
            )
            subparser.add_argument(
                "--failing-json",
                help="Known failing backend/profile/IC configuration as JSON.",
            )
        if debug_subcommand == DebugSubcommand.VERIFY:
            subparser.add_argument(
                "--require-probe-execution",
                action="store_true",
                help="Require required differential probes to have executed successfully.",
            )
            subparser.add_argument(
                "--probe-rss-metrics",
                help="Path to rss_metrics.jsonl from differential runs.",
            )
            subparser.add_argument(
                "--probe-run-id",
                help="Optional differential run_id to validate for probe execution.",
            )
            subparser.add_argument(
                "--failure-queue",
                help="Path to the differential failure queue file.",
            )
        if debug_subcommand == DebugSubcommand.DIFF:
            subparser.add_argument(
                "summary_path",
                help="Path to a diff summary.json artifact to inspect.",
            )
            subparser.add_argument(
                "--failure-queue",
                help="Optional path to the diff failure queue file.",
            )
        if debug_subcommand == DebugSubcommand.PERF:
            subparser.add_argument(
                "files",
                nargs="+",
                help="Profile JSON/log files containing runtime feedback.",
            )

    check_parser = subparsers.add_parser(
        "check",
        help="Type-check without compiling",
        description=(
            "Analyze a Python file or package and emit type facts without compiling.\n"
            "Type facts can be fed into `molt build --type-facts` for guided specialization."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt check src/app.py                  Type-check a file\n"
            "  molt check src/                        Type-check a package directory\n"
            "  molt check src/app.py --strict         Emit strict-tier type facts\n"
            "  molt check src/app.py --output facts.json\n"
            "                                         Write facts to a custom path\n"
        ),
    )
    check_parser.add_argument("path", help="Python file or package directory")
    check_parser.add_argument(
        "--output",
        default="type_facts.json",
        help="Output path for type facts JSON.",
    )
    check_parser.add_argument(
        "--strict",
        action="store_true",
        help="Mark facts as trusted (strict tier).",
    )
    check_parser.add_argument(
        "--deterministic",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require deterministic inputs (lockfiles).",
    )
    check_parser.add_argument(
        "--deterministic-warn",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Warn instead of failing when deterministic lockfile checks fail.",
    )
    check_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    check_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    run_parser = subparsers.add_parser(
        "run",
        help="Build and run a Python program",
        description=(
            "Compile a Python file with Molt and execute it.\n"
            "Executes native and WASM (via Node) targets."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt run app.py                       Build and run natively\n"
            "  molt run app.py --release              Optimized build and run\n"
            "  molt run app.py --target wasm          Build linked WASM and run with Node\n"
            "  molt run app.py --tier jit             Compile into memory and run (no link)\n"
            "  molt run app.py -- --arg1 val          Pass args to your script\n"
        ),
    )
    run_parser.add_argument("file", nargs="?", help="Path to Python source")
    run_parser.add_argument(
        "--module",
        help="Entry module name (uses pkg.__main__ when present).",
    )
    run_parser.add_argument(
        "--target",
        default=None,
        help=("Build target: native (default), wasm (Node host), or a target triple."),
    )
    _add_wasm_opt_level(run_parser)
    run_parser.add_argument(
        "--tier",
        choices=[tier.value for tier in RunTier],
        default=None,
        help=(
            "How to run a native program: aot (default) builds an executable "
            "and runs it; jit compiles it into the molt-jit runner's memory and "
            "runs it there, with no object, link or executable."
        ),
    )
    run_parser.add_argument(
        "--release",
        action="store_true",
        default=False,
        help="Optimized release build (alias for --build-profile release).",
    )
    run_parser.add_argument(
        "--build-arg",
        action="append",
        default=[],
        help="Extra args passed to `molt build`.",
    )
    run_parser.add_argument(
        "--python-version",
        default=None,
        help="Target Python major.minor semantics for the build side.",
    )
    run_parser.add_argument(
        "--profile",
        "--build-profile",
        choices=get_args(BuildProfile),
        default=None,
        help="Build profile passed to `molt build` (default: dev).",
    )
    run_parser.add_argument(
        "--rebuild",
        action="store_true",
        help="Disable build cache for `molt build`.",
    )
    run_parser.add_argument(
        "--timing",
        action="store_true",
        help="Emit timing summary (compile + run).",
    )
    run_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    run_parser.add_argument(
        "--capability-manifest",
        help="Path to a capability manifest file (toml/json/yaml) for runtime configuration.",
    )
    run_parser.add_argument(
        "--require-signed-manifest",
        action="store_true",
        default=False,
        help="Reject unsigned capability manifests. Requires --capability-manifest.",
    )
    run_parser.add_argument(
        "--audit-log",
        metavar="SINK:OUTPUT",
        help="Enable audit logging (e.g., 'jsonl:stderr', 'stderr:stderr')",
    )
    run_parser.add_argument(
        "--io-mode",
        choices=["real", "virtual", "callback"],
        default=None,
        help="IO mode: real (default), virtual (sandbox), callback (host-mediated)",
    )
    run_parser.add_argument(
        "--trusted",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Select the finite generated maximum built-in capability tier.",
    )
    run_parser.add_argument(
        "--backend",
        choices=_CODEGEN_BACKEND_CHOICES,
        default=None,
        help=_CODEGEN_BACKEND_HELP,
    )
    run_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    run_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )
    run_parser.add_argument(
        "script_args",
        nargs="*",
        help="Arguments passed to the script (use -- to separate).",
    )

    repl_parser = subparsers.add_parser(
        "repl",
        help="Start the guarded Molt REPL",
        description=(
            "Start an interactive Molt REPL. Each submitted snippet is compiled "
            "and executed through the shared adaptive memory guard."
        ),
    )
    repl_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    repl_parser.add_argument(
        "--io-mode",
        choices=["real", "virtual", "callback"],
        default="real",
        help="IO mode: real (default), virtual (sandbox), callback (host-mediated)",
    )
    repl_parser.add_argument(
        "--molt-cmd",
        help=(
            "Override the Molt command used for snippet execution. Defaults to "
            "the current Python interpreter running `-m molt.cli`."
        ),
    )
    repl_parser.add_argument(
        "--timeout-sec",
        type=float,
        default=None,
        help="Per-snippet timeout in seconds (default: MOLT_REPL_TIMEOUT_SEC or 30).",
    )

    compare_parser = subparsers.add_parser(
        "compare",
        help="Compare CPython vs Molt output",
        description="Build and run a Python file with both CPython and Molt, then compare output.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt compare app.py                    Compare output side by side\n"
            "  molt compare --python 3.13 app.py      Compare against Python 3.13\n"
            "  molt compare app.py -- --flag           Pass args to both interpreters\n"
        ),
    )
    compare_parser.add_argument("file", nargs="?", help="Path to Python source")
    compare_parser.add_argument(
        "--module",
        help="Entry module name (uses pkg.__main__ when present).",
    )
    compare_parser.add_argument(
        "--python",
        help=(
            "CPython interpreter path/command or exact supported minor (e.g. 3.12). "
            "Versions are resolved and identity-verified across platforms."
        ),
    )
    compare_parser.add_argument(
        "--python-version",
        help="Python version alias (e.g. 3.12).",
    )
    compare_parser.add_argument(
        "--build-arg",
        action="append",
        default=[],
        help="Extra args passed to `molt build` for the Molt side.",
    )
    compare_parser.add_argument(
        "--profile",
        "--build-profile",
        choices=get_args(BuildProfile),
        default=None,
        help="Build profile passed to `molt build` (default: dev).",
    )
    compare_parser.add_argument(
        "--rebuild",
        action="store_true",
        help="Disable build cache for the Molt build.",
    )
    compare_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    compare_parser.add_argument(
        "--trusted",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Select the finite generated maximum built-in capability tier.",
    )
    compare_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    compare_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )
    compare_parser.add_argument(
        "script_args",
        nargs=argparse.REMAINDER,
        help="Arguments passed to the script (use -- to separate).",
    )

    parity_run_parser = subparsers.add_parser(
        "parity-run", help="Run the entrypoint with CPython (no Molt compilation)"
    )
    parity_run_parser.add_argument("file", nargs="?", help="Path to Python source")
    parity_run_parser.add_argument(
        "--module",
        help="Entry module name (uses pkg.__main__ when present).",
    )
    parity_run_parser.add_argument(
        "--python",
        help=(
            "CPython interpreter path/command or exact supported minor (e.g. 3.12). "
            "Versions are resolved and identity-verified across platforms."
        ),
    )
    parity_run_parser.add_argument(
        "--python-version",
        help="Python version alias (e.g. 3.12).",
    )
    parity_run_parser.add_argument(
        "--timing",
        action="store_true",
        help="Emit timing summary for the CPython run.",
    )
    parity_run_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    parity_run_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )
    parity_run_parser.add_argument(
        "script_args",
        nargs=argparse.REMAINDER,
        help="Arguments passed to the script (use -- to separate).",
    )

    test_parser = subparsers.add_parser(
        "test",
        help="Discover and run tests",
        description=(
            "Discover and run test suites.\n"
            "Supports Molt's built-in dev suite, CPython differential tests, and pytest."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt test                             Run the default dev test suite\n"
            "  molt test --suite diff                Run differential tests against CPython\n"
            "  molt test --suite pytest              Run tests with pytest\n"
            "  molt test --suite pytest tests/test_math.py\n"
            "                                        Run a specific pytest file\n"
            "  molt diff tests/differential/basic/a.py\n"
            "                                        Run specific differential files\n"
            "  molt test --suite diff --profile release\n"
            "                                        Diff tests with release builds\n"
        ),
    )
    test_parser.add_argument(
        "--suite",
        choices=["dev", "diff", "pytest"],
        default="dev",
        help="Test suite to run.",
    )
    test_parser.add_argument(
        "--python-version",
        help="Python version for diff suite (e.g. 3.13).",
    )
    test_parser.add_argument(
        "--profile",
        "--build-profile",
        choices=get_args(BuildProfile),
        default=None,
        help="Build profile for Molt builds in suite=diff (default: dev).",
    )
    test_parser.add_argument(
        "--trusted",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Select the finite generated maximum built-in capability tier.",
    )
    test_parser.add_argument("path", nargs="?", help="Optional test path.")
    test_parser.add_argument(
        "pytest_args",
        nargs=argparse.REMAINDER,
        help="Extra pytest args when --suite pytest (use -- to separate).",
    )
    test_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    test_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    diff_parser = subparsers.add_parser(
        "diff",
        help="Run differential tests against CPython",
        description="Run differential tests that compare Molt output against CPython.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt diff                              Run all diff tests\n"
            "  molt diff tests/differential/basic/   Run diff tests in a directory\n"
            "  molt diff --python-version 3.13        Test against Python 3.13\n"
        ),
    )
    diff_parser.add_argument("path", nargs="?", help="File or directory to test.")
    diff_parser.add_argument(
        "--python-version", help="Python version to test against (e.g. 3.13)."
    )
    diff_parser.add_argument(
        "--profile",
        "--build-profile",
        choices=get_args(BuildProfile),
        default=None,
        help="Build profile for Molt builds in the diff harness (default: dev).",
    )
    diff_parser.add_argument(
        "--trusted",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Select the finite generated maximum built-in capability tier.",
    )
    diff_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    diff_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    bench_parser = subparsers.add_parser(
        "bench",
        help="Run benchmarks",
        description=(
            "Run performance benchmarks.\n"
            "Uses the native bench harness by default, or the WASM harness with --wasm."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt bench                             Run all benchmarks\n"
            "  molt bench --wasm                      Run WASM benchmarks\n"
            "  molt bench --script bench/fib.py       Benchmark a custom script\n"
            "  molt bench -- --filter sort             Pass args to bench tool\n"
        ),
    )
    bench_parser.add_argument(
        "--wasm", action="store_true", help="Use the WASM bench harness."
    )
    bench_parser.add_argument(
        "--script",
        action="append",
        dest="bench_script",
        default=[],
        help="Benchmark a custom script path (repeatable).",
    )
    bench_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    bench_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )
    bench_parser.add_argument(
        "bench_args",
        nargs=argparse.REMAINDER,
        help="Arguments passed to the bench tool (use -- to separate).",
    )

    profile_parser = subparsers.add_parser(
        "profile",
        help="Profile benchmarks",
        description="Profile Molt benchmarks with detailed performance instrumentation.",
    )
    profile_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    profile_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )
    profile_parser.add_argument(
        "profile_args",
        nargs=argparse.REMAINDER,
        help="Arguments passed to the profile tool (use -- to separate).",
    )

    lint_parser = subparsers.add_parser(
        "lint",
        help="Run linting checks",
        description="Run Molt-specific linting checks on the project.",
    )
    lint_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    lint_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    setup_parser = subparsers.add_parser(
        "setup",
        help="Inspect toolchain readiness and plan explicit setup",
        description=(
            "Report the toolchains, environment variables, and\n"
            "backend readiness required for Molt development and release work."
        ),
    )
    installs = setup_parser.add_mutually_exclusive_group()
    installs.add_argument(
        "--install-completion-shells",
        metavar="HOST",
        dest="completion_shells",
        help="Install the pinned Ubuntu completion shells on an inventoried WSL guest.",
    )
    installs.add_argument(
        "--install-cargo-tools",
        metavar="HOST",
        dest="cargo_tools",
        help="Build and install the pinned Cargo tools that an inventoried farm host is approved for, in that host's tool directory.",
    )
    installs.add_argument(
        "--install-miri",
        metavar="HOST",
        dest="miri",
        help="Install the pinned Rust nightly with Miri on an inventoried farm host that is approved for it.",
    )
    installs.add_argument(
        "--install-stdlib-sources",
        metavar="RELEASE",
        help="Fetch the pinned upstream files for one exact CPython release (Lib, the admitted C sources, and the parser reference and test files where pinned) and verify both Git and SHA-256 identities.",
    )
    installs.add_argument(
        "--install-pinned-python",
        action="store_true",
        help="Install or replace the checkout's uv-managed CPython with the pinned standalone build and verify its Lib hashes. Stop other users of this interpreter first.",
    )
    installs.add_argument(
        "--install-cli-dependencies",
        action="store_true",
        help=(
            "Packaged launcher only: explicitly install the locked CLI dependencies "
            "in its private environment; use alone after setup. No PATH or toolchain changes."
        ),
    )
    setup_parser.add_argument(
        "--strict",
        action="store_true",
        help="Return non-zero exit on missing required setup items.",
    )
    setup_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    setup_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    doctor_parser = subparsers.add_parser(
        "doctor",
        help="Check toolchain setup",
        description=(
            "Verify that the Molt toolchain is installed and configured correctly.\n"
            "Checks for Rust/Cargo, wasm-opt, wasmtime, and other dependencies."
        ),
    )
    doctor_parser.add_argument(
        "--strict",
        action="store_true",
        help="Return non-zero exit on missing requirements.",
    )
    farm_checks = doctor_parser.add_mutually_exclusive_group()
    farm_checks.add_argument(
        "--completion-shells",
        metavar="HOST",
        dest="completion_shells",
        help="Verify the pinned Ubuntu completion shells on an inventoried WSL guest.",
    )
    farm_checks.add_argument(
        "--cargo-tools",
        metavar="HOST",
        dest="cargo_tools",
        help="Verify the pinned Cargo tools on an inventoried farm host.",
    )
    farm_checks.add_argument(
        "--miri",
        metavar="HOST",
        dest="miri",
        help="Verify the pinned Rust nightly with Miri on an inventoried farm host.",
    )
    doctor_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    doctor_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    add_dx_parser(subparsers)

    queue_parser = subparsers.add_parser(
        "queue",
        help="Submit, run, and inspect proof queue lanes",
        description=(
            "Forward to the canonical proof queue using the same syntax on "
            "Windows, macOS, and Linux. Use `molt queue --queue-size N run "
            "--detach` to launch up to N independent proof rows."
        ),
    )
    queue_parser.add_argument(
        "--queue-size",
        help=(
            "Portable session-local capacity default for proof_queue run. "
            "Equivalent to MOLT_PROOF_QUEUE_SIZE for this invocation without "
            "shell-specific environment syntax."
        ),
    )
    queue_parser.add_argument("queue_args", nargs=argparse.REMAINDER)

    update_parser = subparsers.add_parser(
        "update",
        help="Refresh toolchains and dependency state",
        description=(
            "Refresh toolchains and dependency state.\n"
            "In a Molt source checkout this refreshes the rustup-managed pinned Rust\n"
            "toolchain plus all tracked Cargo, uv and npm lockfiles; --all also upgrades Rust dependency\n"
            "requirements in Cargo.toml. An installed Molt never uses or updates\n"
            "Rust: `molt update --no-locks` only provisions its pinned wasm-tools, and\n"
            "Molt itself is upgraded with its installer, package manager or pip."
        ),
    )
    update_parser.add_argument(
        "--all",
        action="store_true",
        help="Include manifest requirement upgrades (may be breaking).",
    )
    update_parser.add_argument(
        "--toolchains",
        action=argparse.BooleanOptionalAction,
        default=True,
        help=(
            "Refresh toolchains: the rustup-managed pinned Rust toolchain in a "
            "source checkout, pinned wasm-tools everywhere (default: enabled)."
        ),
    )
    update_parser.add_argument(
        "--locks",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Refresh all tracked Cargo, uv and npm lockfiles (default: enabled).",
    )
    update_parser.add_argument(
        "--manifests",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Upgrade Rust dependency requirements in Cargo.toml files.",
    )
    update_parser.add_argument(
        "--check",
        action="store_true",
        help="Print the planned update steps without executing them.",
    )
    update_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    update_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    validate_parser = subparsers.add_parser(
        "validate",
        help="Run the canonical end-to-end local validation matrix",
        description=(
            "Run the release-readiness matrix across CLI smoke, backend parity,\n"
            "conformance, and benchmark lanes."
        ),
    )
    validate_parser.add_argument(
        "--suite",
        choices=_VALIDATE_SUITE_CHOICES,
        default="full",
        help="Validation scope (default: full).",
    )
    validate_parser.add_argument(
        "--backend",
        choices=["all", "native", "llvm", "wasm"],
        default="all",
        help="Restrict validation to one backend family.",
    )
    validate_parser.add_argument(
        "--profile",
        choices=["all", "dev", "release"],
        default="all",
        help="Restrict validation to one build profile where applicable.",
    )
    validate_parser.add_argument(
        "--check",
        action="store_true",
        help="Print the validation plan without executing it.",
    )
    validate_parser.add_argument(
        "--summary-out",
        help=(
            "Write the validation JSON summary to this path. Executed runs default "
            "to logs/validate-<suite>-<backend>-<profile>.json; check-only runs "
            "write only when this option is provided."
        ),
    )
    validate_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    validate_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    package_parser = subparsers.add_parser(
        "package", help="Bundle a distributable package"
    )
    package_parser.add_argument("artifact", help="Path to the package artifact.")
    package_parser.add_argument(
        "manifest",
        help=(
            "Path to manifest JSON (fields per "
            "docs/spec/areas/compat/contracts/package_abi_contract.md)."
        ),
    )
    package_parser.add_argument(
        "--output",
        help="Output .moltpkg path (default dist/<name>-<version>-<target>.moltpkg).",
    )
    package_parser.add_argument(
        "--deterministic",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require deterministic package metadata.",
    )
    package_parser.add_argument(
        "--deterministic-warn",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Warn instead of failing when deterministic lockfile checks fail.",
    )
    package_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    package_parser.add_argument(
        "--sbom",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Emit a CycloneDX SBOM sidecar (default: enabled).",
    )
    package_parser.add_argument(
        "--sbom-output",
        help="Override the SBOM output path (defaults next to the package).",
    )
    package_parser.add_argument(
        "--sbom-format",
        choices=["cyclonedx", "spdx"],
        default="cyclonedx",
        help="SBOM format to emit (default: cyclonedx).",
    )
    package_parser.add_argument(
        "--signature",
        help="Path to a signature file to attach and record in metadata.",
    )
    package_parser.add_argument(
        "--signature-output",
        help="Override the signature sidecar output path (defaults next to the package).",
    )
    package_parser.add_argument(
        "--sign",
        action=argparse.BooleanOptionalAction,
        default=False,
        help="Sign the artifact with cosign or codesign.",
    )
    package_parser.add_argument(
        "--signer",
        choices=["auto", "cosign", "codesign"],
        default="auto",
        help="Select the signing tool (default: auto).",
    )
    package_parser.add_argument(
        "--signing-key",
        help="Signing key path for cosign (or set COSIGN_KEY).",
    )
    package_parser.add_argument(
        "--signing-identity",
        help="Signing identity for codesign (or set MOLT_CODESIGN_IDENTITY).",
    )
    package_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    package_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    publish_parser = subparsers.add_parser("publish", help="Publish to registry")
    publish_parser.add_argument("package", help="Path to the .moltpkg file.")
    publish_parser.add_argument(
        "--registry",
        default="dist/registry",
        help="Registry directory, file path, or HTTP(S) URL.",
    )
    publish_parser.add_argument(
        "--registry-token",
        help=(
            "Bearer token for remote registry auth (or MOLT_REGISTRY_TOKEN; "
            "prefix @ for file)."
        ),
    )
    publish_parser.add_argument(
        "--registry-user",
        help="Username for basic auth (or MOLT_REGISTRY_USER).",
    )
    publish_parser.add_argument(
        "--registry-password",
        help=(
            "Password for basic auth (or MOLT_REGISTRY_PASSWORD; prefix @ for file)."
        ),
    )
    publish_parser.add_argument(
        "--registry-timeout",
        type=float,
        help="Registry request timeout in seconds (or MOLT_REGISTRY_TIMEOUT).",
    )
    publish_parser.add_argument(
        "--dry-run", action="store_true", help="Print the publish plan only."
    )
    publish_parser.add_argument(
        "--deterministic",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Verify package determinism before publishing.",
    )
    publish_parser.add_argument(
        "--deterministic-warn",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Warn instead of failing when deterministic lockfile checks fail.",
    )
    publish_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    publish_parser.add_argument(
        "--require-signature",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require a package signature when publishing.",
    )
    publish_parser.add_argument(
        "--verify-signature",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Verify package signatures when publishing.",
    )
    publish_parser.add_argument(
        "--trusted-signers",
        help="Path to a trust policy for allowed signers.",
    )
    publish_parser.add_argument(
        "--signer",
        choices=["auto", "cosign", "codesign"],
        default="auto",
        help="Select the verification tool (default: auto).",
    )
    publish_parser.add_argument(
        "--signing-key",
        help="Verification key path for cosign (or set COSIGN_KEY).",
    )
    publish_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    publish_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    verify_parser = subparsers.add_parser(
        "verify", help="Verify a package manifest and checksum"
    )
    verify_parser.add_argument(
        "--package",
        help="Path to the .moltpkg archive (alternative to --manifest/--artifact).",
    )
    verify_parser.add_argument("--manifest", help="Manifest JSON path.")
    verify_parser.add_argument("--artifact", help="Artifact path.")
    verify_parser.add_argument(
        "--require-checksum",
        action="store_true",
        help="Fail when checksum is missing.",
    )
    verify_parser.add_argument(
        "--extension-metadata",
        action=argparse.BooleanOptionalAction,
        default=None,
        help=(
            "Treat manifest as extension metadata and enforce extension ABI/wheel "
            "checks (default: auto-detect from manifest keys)."
        ),
    )
    verify_parser.add_argument(
        "--require-extension-capabilities",
        action="store_true",
        help="Fail when extension manifest capability list is empty.",
    )
    verify_parser.add_argument(
        "--require-extension-abi",
        help="Require an exact extension molt_c_api_version match.",
    )
    verify_parser.add_argument(
        "--require-deterministic",
        action="store_true",
        help="Fail when manifest is not deterministic.",
    )
    verify_parser.add_argument(
        "--require-signature",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require a package signature.",
    )
    verify_parser.add_argument(
        "--verify-signature",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Verify package signatures when present.",
    )
    verify_parser.add_argument(
        "--trusted-signers",
        help="Path to a trust policy for allowed signers.",
    )
    verify_parser.add_argument(
        "--signer",
        choices=["auto", "cosign", "codesign"],
        default="auto",
        help="Select the verification tool (default: auto).",
    )
    verify_parser.add_argument(
        "--signing-key",
        help="Verification key path for cosign (or set COSIGN_KEY).",
    )
    verify_parser.add_argument(
        "--capabilities",
        help="Capability profiles/tokens or path to manifest (toml/json).",
    )
    verify_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    verify_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    deps_parser = subparsers.add_parser("deps", help="Show dependency info")
    deps_parser.add_argument(
        "--include-dev", action="store_true", help="Include dev dependencies"
    )
    deps_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    deps_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )
    vendor_parser = subparsers.add_parser(
        "vendor", help="Vendor pure-Python dependencies"
    )
    vendor_parser.add_argument(
        "--include-dev", action="store_true", help="Include dev dependencies"
    )
    vendor_parser.add_argument(
        "--output",
        help="Output directory for vendored artifacts (default: vendor).",
    )
    vendor_parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Show vendoring plan without downloading artifacts.",
    )
    vendor_parser.add_argument(
        "--allow-non-tier-a",
        action="store_true",
        help="Proceed even if non-Tier A dependencies are present.",
    )
    vendor_parser.add_argument(
        "--extras",
        action="append",
        help="Extras to include from project optional-dependencies.",
    )
    vendor_parser.add_argument(
        "--deterministic",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Require deterministic inputs (lockfiles).",
    )
    vendor_parser.add_argument(
        "--deterministic-warn",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="Warn instead of failing when deterministic lockfile checks fail.",
    )
    vendor_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    vendor_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    install_parser = subparsers.add_parser(
        "install",
        help="Install packages into .molt-venv/ using UV",
        description=(
            "Manage third-party Python packages with UV.\n\n"
            "Without arguments, syncs dependencies from pyproject.toml and\n"
            "requirements.txt into the .molt-venv/ virtual environment.\n"
            "Installed packages are automatically available to `molt build`\n"
            "and `molt run`.\n\n"
            "Use `molt install add <pkg>` to install a package AND persist it\n"
            "to pyproject.toml."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt install                        Sync deps from pyproject.toml\n"
            "  molt install requests flask          Install specific packages\n"
            "  molt install -r requirements.txt     Install from requirements file\n"
            "  molt install add requests            Add and persist a dependency\n"
        ),
    )
    # This leading literal selects persistence without restricting package names.
    # Dispatch and completion consume the same parser-owned value.
    install_parser.set_defaults(_install_add_command="add")
    install_parser.add_argument(
        "packages",
        nargs="*",
        default=[],
        help=(
            "Package(s) to install (e.g. requests, 'flask>=2.0'), "
            "or 'add <pkg>...' to add and persist to pyproject.toml."
        ),
    )
    install_parser.add_argument(
        "-r",
        "--requirements",
        help="Path to a requirements.txt file.",
    )
    install_parser.add_argument(
        "--sync",
        action="store_true",
        help="Sync venv to match pyproject.toml + requirements.txt.",
    )
    install_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    install_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    clean_parser = subparsers.add_parser(
        "clean",
        help="Dry-run or apply canonical ignored artifact/cache cleanup",
    )
    clean_parser.add_argument(
        "--apply",
        action="store_true",
        help="Delete ignored artifacts. Default is a dry run.",
    )
    clean_parser.add_argument(
        "--kill-processes",
        action="store_true",
        help="Run the repo process sentinel before cleanup.",
    )
    clean_parser.add_argument(
        "--extra-path",
        action="append",
        default=[],
        help="Additional repo-relative git-clean pathspec. Still removes ignored files only.",
    )
    clean_parser.add_argument(
        "--list-paths",
        action="store_true",
        help="Print canonical cleanup pathspecs and exit.",
    )
    clean_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    clean_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    cache_parser = subparsers.add_parser("cache", help="Manage the Molt build cache")
    cache_subparsers = cache_parser.add_subparsers(dest="cache_command", required=True)
    cache_prune_parser = cache_subparsers.add_parser(
        "prune",
        help=(
            "Apply the cache budget now (MOLT_CACHE_MAX_GB, MOLT_CACHE_MAX_AGE_DAYS); "
            "builds also apply it at most once a day"
        ),
    )
    cache_prune_parser.add_argument(
        "--cache-dir", help="Cache root to prune (default: MOLT_CACHE or the default)."
    )
    cache_prune_parser.add_argument(
        "--max-gb", type=float, help="Budget for evictable cache bytes, in GiB."
    )
    cache_prune_parser.add_argument(
        "--max-age-days",
        type=int,
        help="Remove inactive entries older than this many days.",
    )
    cache_prune_parser.add_argument(
        "--dry-run", action="store_true", help="Report what would be removed."
    )
    cache_prune_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    cache_evict_parser = cache_subparsers.add_parser(
        "evict",
        help=(
            "Remove one product store entry (a corrupt one a build named); "
            "the next build rebuilds it"
        ),
    )
    cache_evict_parser.add_argument(
        "kind", choices=PRODUCT_KINDS, help="The entry's product kind."
    )
    cache_evict_parser.add_argument(
        "identity", help="The entry's identity digest, as the build named it."
    )
    cache_evict_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )

    config_parser = subparsers.add_parser("config", help="Show/set configuration")
    config_parser.add_argument(
        "--file",
        help="Resolve project root from a source file path.",
    )
    config_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    config_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    completion_parser = subparsers.add_parser(
        "completion", help="Generate shell completions"
    )
    completion_parser.add_argument(
        "--shell",
        choices=["bash", "zsh", "fish"],
        default="bash",
        help="Shell type to emit.",
    )
    completion_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    completion_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    # --- deploy command ---
    deploy_parser = subparsers.add_parser(
        "deploy",
        help="Build and deploy to a platform",
        description=(
            "Build and deploy a Python program to a target platform.\n"
            "Automatically sets the correct build target and optimization defaults."
        ),
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "Examples:\n"
            "  molt deploy cloudflare src/app.py      Deploy to Cloudflare Workers\n"
            "  molt deploy cloudflare app.py --release  Optimized production deploy\n"
            "  molt deploy cloudflare app.py --dry-run  Build only, skip wrangler\n"
            "\n"
            "Platforms:\n"
            "  cloudflare    Build as WASM with --split-runtime, deploy via wrangler\n"
        ),
    )
    deploy_parser.add_argument(
        "platform",
        choices=["cloudflare"],
        help="Deployment target: cloudflare (WASM Workers).",
    )
    deploy_parser.add_argument("file", nargs="?", help="Path to Python source")
    deploy_parser.add_argument(
        "--module",
        help="Entry module name (uses pkg.__main__ when present).",
    )
    deploy_parser.add_argument(
        "--release",
        action="store_true",
        default=False,
        help="Optimized release build (alias for --build-profile release).",
    )
    deploy_parser.add_argument(
        "--build-profile",
        choices=get_args(BuildProfile),
        default=None,
        help="Build profile for backend/runtime (default: release).",
    )
    deploy_parser.add_argument(
        "--output",
        help="Output path for the build artifact.",
    )
    deploy_parser.add_argument(
        "--out-dir",
        help="Output directory for build artifacts.",
    )
    deploy_parser.add_argument(
        "--wrangler-args",
        default="",
        help="Extra arguments passed to wrangler deploy (cloudflare only).",
    )
    deploy_parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Build only; do not run wrangler deploy or copy to project.",
    )
    deploy_parser.add_argument(
        "--build-arg",
        action="append",
        default=[],
        help="Extra args passed to `molt build`.",
    )
    deploy_parser.add_argument(
        "--json", action="store_true", help="Emit JSON output for tooling."
    )
    deploy_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    # --- harness command ---
    harness_parser = subparsers.add_parser(
        "harness",
        help="Run the Molt quality harness",
        description="Run layered quality checks (compile, lint, test, fuzz, etc.).",
    )
    harness_parser.add_argument(
        "profile",
        nargs="?",
        default="standard",
        choices=["quick", "standard", "deep"],
        help="Test profile (default: standard).",
    )
    harness_parser.add_argument(
        "--no-fail-fast",
        action="store_true",
        help="Continue running layers after a failure.",
    )
    harness_parser.add_argument(
        "--json", action="store_true", help="Print JSON report to stdout."
    )
    harness_parser.add_argument(
        "--verbose", action="store_true", help="Emit verbose diagnostics."
    )

    _add_build_presentation(run_parser)
    return parser
