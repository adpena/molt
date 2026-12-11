"""Gate + robustness tests for tools/check_generator_manifest.py.

The semantic-fact-plane meta-gate (doc 59 Phases 1-3). Two jobs, mirroring the
tests/test_structural_audit.py + tests/test_gen_op_kinds.py discipline:

  1. GATE: the live tree passes the meta-gate — every generated authority is
     registered + --check-gated, there are no orphan generated files, and the
     closed-domain silent-default ratchet is at/under baseline (no regression).

  2. PROVEN-TO-FIND-DEBT: the auditor is exercised against SYNTHETIC inputs so a
     parser regression cannot silently zero it out (a tool that finds nothing
     must be PROVEN to find nothing, never broken into finding nothing). The
     closed-domain auditor TRIPS on an injected missing-arm match; the orphan
     scan TRIPS on an injected unregistered generated file; the manifest loader
     fails loud on a malformed manifest.

Run: pytest -q tests/test_generator_manifest.py
CI : python3 tools/check_generator_manifest.py --check  (the same gate)
"""

from __future__ import annotations
from tests.process_guard_common import (
    check_output_guarded_test_process,
    install_module_view,
    keep_probe_commands_as_written,
    run_guarded_test_process,
)

from concurrent.futures import ThreadPoolExecutor
import os
import shlex
import sys
from pathlib import Path
import time

import pytest

from tools import check_generator_manifest as CGM
from tools.scan_records import ScanRecords
from tools.generator_io import (
    generated_file_matches,
    write_generated_text,
    write_generated_texts,
)

ROOT = Path(__file__).resolve().parents[1]


def test_repository_text_checkout_has_one_cross_platform_eol_authority() -> None:
    representative_text_authorities = (
        "runtime/molt-runtime/src/object/heap_kinds_generated.rs",
        "src/molt/compiler_analysis/python_effects_generated.py",
        ".github/proof-plan.generated.json",
        "docs/agent/PROOF_PLAN.generated.md",
        "packaging/install.ps1",
    )
    attributes = check_output_guarded_test_process(
        ["git", "check-attr", "eol", "--", *representative_text_authorities],
        cwd=ROOT,
        text=True,
        encoding="utf-8",
    ).splitlines()

    assert attributes == [
        f"{path}: eol: lf" for path in representative_text_authorities
    ]


# --- 1. the live gate -----------------------------------------------------


def test_manifest_loads_and_self_validates():
    """The committed manifest is structurally valid (fail-loud loader passes)."""
    manifest = CGM.load_manifest(ROOT)
    assert manifest.schema_version == 1
    assert manifest.generators, "manifest must register at least one generator"
    # Every gen_*.py in tools/ must be registered (no undiscovered generator).
    on_disk = {f"tools/{p.name}" for p in (ROOT / "tools").glob("gen_*.py")}
    registered = {g["tool"] for g in manifest.generators}
    missing = on_disk - registered
    assert not missing, f"generators on disk but not in the manifest: {sorted(missing)}"


def test_generated_io_is_checkout_newline_invariant(tmp_path: Path) -> None:
    output = tmp_path / "generated.py"
    output.write_bytes(b"first\r\nsecond\r\n")

    assert generated_file_matches(output, "first\nsecond\n")

    write_generated_text(output, "first\r\nsecond\r\n")
    assert output.read_bytes() == b"first\nsecond\n"


def test_generated_io_rejects_indirect_destinations(tmp_path: Path) -> None:
    sentinel = tmp_path / "operator-file"
    sentinel.write_bytes(b"preserve")
    indirect = tmp_path / "generated.py"
    try:
        indirect.symlink_to(sentinel)
    except OSError as exc:
        pytest.skip(f"host cannot create the required symlink oracle: {exc}")
    for publish in (
        lambda: write_generated_text(indirect, "replacement"),
        lambda: write_generated_texts(
            {tmp_path / "first": "first", indirect: "replacement"}
        ),
    ):
        with pytest.raises(ValueError, match="link|indirect"):
            publish()
        assert sentinel.read_bytes() == b"preserve"
        assert not (tmp_path / "first").exists()


def test_generated_family_rolls_back_a_partial_replacement(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt import artifact_publication

    first, second = tmp_path / "a" / "one", tmp_path / "b" / "two"
    for path in (first, second):
        path.parent.mkdir()
        path.write_bytes(b"old")
    original = artifact_publication._durable_replace

    def fail_second(staged: Path, final: Path) -> None:
        if final == second:
            assert first.read_bytes() == b"new-one\n"
            raise OSError("injected second-output publication failure")
        original(staged, final)

    monkeypatch.setattr(artifact_publication, "_durable_replace", fail_second)
    with pytest.raises(OSError, match="second-output"):
        write_generated_texts({first: "new-one\r\n", second: "new-two\r\n"})
    assert first.read_bytes() == second.read_bytes() == b"old"
    assert not list(tmp_path.rglob("*.tmp"))
    assert not list(tmp_path.rglob(".molt-artifact-publication-*.json"))


def test_manifest_generators_implement_the_generator_io_contract() -> None:
    """Every generated authority renders and publishes through tools/generator_io.py."""
    manifest = CGM.load_manifest(ROOT)
    violations: list[str] = []
    for generator in manifest.generators:
        if generator.get("discovery_only", False):
            continue
        tool = str(generator["tool"])
        if not CGM.implements_generator_contract(ROOT / tool):
            violations.append(f"{tool}: generated_outputs() + generator_main")
        if "tools/generator_io.py" not in str(generator.get("source", "")):
            violations.append(f"{tool}: manifest source authority")

    assert violations == []


def _observe_release_matrix_import(root: Path) -> None:
    # Import the generator from the requested source tree only.
    code = (
        "import sys\n"
        "from pathlib import Path\n"
        "root = Path(sys.argv[1]).resolve()\n"
        "sys.path[:0] = [str(root), str(root / 'src')]\n"
        "sys.modules.pop('molt.target_python_policy', None)\n"
        "sys.modules.pop('molt', None)\n"
        "from tools import gen_release_matrix, generator_io\n"
        "import molt\n"
        "from molt import target_python_policy\n"
        "assert gen_release_matrix.generator_main.__module__ == "
        "'tools.generator_io', gen_release_matrix.generator_main.__module__\n"
        "for module, relative in ("
        "(gen_release_matrix, 'tools/gen_release_matrix.py'),"
        "(generator_io, 'tools/generator_io.py'),"
        "(molt, 'src/molt/__init__.py'),"
        "(target_python_policy, 'src/molt/target_python_policy.py')):\n"
        "    actual = Path(module.__file__).resolve()\n"
        "    expected = root / relative\n"
        "    assert actual == expected, (module.__name__, str(actual), str(expected))\n"
    )
    result = run_guarded_test_process(
        # Isolation ignores environment bytecode controls, so the read-only
        # observer carries its no-write policy in the interpreter argv. No site
        # startup: the editable install would load this checkout's molt, and
        # the generator's repository binding refuses to mix two checkouts.
        [sys.executable, "-B", "-I", "-S", "-c", code, str(root)],
        cwd=root,
        capture_output=True,
        check=False,
        text=True,
        encoding="utf-8",
    )
    assert result.returncode == 0, (
        f"source observer exited {result.returncode}:\n"
        f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
    )


def test_release_matrix_generator_imports_as_canonical_package() -> None:
    _observe_release_matrix_import(ROOT)


def test_release_matrix_import_preserves_fresh_source_tree(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    disposable = tmp_path / "source"
    # Minimal real import closure: no generated outputs or whole-checkout copy.
    for relative in (
        "tools/gen_release_matrix.py",
        "tools/generator_io.py",
        "tools/import_file.py",
        # The repository marker the bootstrap's root search requires.
        "pyproject.toml",
        "src/molt/__init__.py",
        "src/molt/package_import_custody.py",
        "src/molt/target_python_policy.py",
    ):
        destination = disposable / relative
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes((ROOT / relative).read_bytes())

    def snapshot():
        return {
            path.relative_to(disposable).as_posix(): (
                None if path.is_dir() else path.read_bytes()
            )
            for path in disposable.rglob("*")
        }

    before = snapshot()
    assert not list(disposable.rglob("__pycache__"))
    monkeypatch.setenv("PYTHONDONTWRITEBYTECODE", "1")
    monkeypatch.setenv("PYTHONPYCACHEPREFIX", str(tmp_path / "external-pycache"))
    _observe_release_matrix_import(disposable)
    assert snapshot() == before
    assert not list(disposable.rglob("__pycache__"))


def test_live_gate_has_no_gating_violations():
    """The whole meta-gate is green on the live tree (the CI --check contract)."""
    _violations, summary, gating = CGM.run_all(ROOT)
    assert gating == [], "meta-gate gating violations on main:\n" + "\n".join(
        f"  [{v.kind}] {v.location}: {v.detail}" for v in gating
    )
    # No orphan generated files, every authority --check-gated.
    assert summary["by_kind"]["orphan"] == 0
    assert summary["by_kind"]["ungated"] == 0
    assert summary["regressions"] == 0
    # Keep an independent ratchet comparison without scanning the live tree twice.
    counts = dict.fromkeys(summary["closed_domains"], 0)
    counts.update(summary["closed_domain_counts"])
    baseline = CGM.load_baseline(ROOT)
    for name, live in counts.items():
        allowed = baseline.get(name, 0)
        assert live <= allowed, (
            f"closed domain {name} regressed: live={live} > baseline={allowed}"
        )


def test_generator_family_parallel_checks_preserve_source_state() -> None:
    """The repository-policy fanout must remain source-pure at peak concurrency."""
    manifest = CGM.load_manifest(ROOT)
    generators = [
        generator
        for generator in manifest.generators
        if generator.get("check_mode", False) and generator.get("ci_checkable", True)
    ]
    assert len(generators) >= 16
    baseline = check_output_guarded_test_process(
        [
            "git",
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
        cwd=ROOT,
    )

    def run_check(generator: dict[str, object]) -> tuple[str, int, str]:
        command = str(generator["check_command"])
        completed = run_guarded_test_process(
            [sys.executable, *shlex.split(command, posix=True)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
            timeout=180,
        )
        return command, completed.returncode, completed.stdout + completed.stderr

    transient_states: list[bytes] = []
    with ThreadPoolExecutor(max_workers=4) as executor:
        futures = [executor.submit(run_check, generator) for generator in generators]
        while not all(future.done() for future in futures):
            current = check_output_guarded_test_process(
                [
                    "git",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignore-submodules=none",
                ],
                cwd=ROOT,
            )
            if current != baseline:
                transient_states.append(current)
            time.sleep(0.01)
        results = [future.result() for future in futures]

    failures = [
        f"{tool}: rc={returncode}\n{output}"
        for tool, returncode, output in results
        if returncode != 0
    ]
    assert failures == [], "\n".join(failures)
    assert transient_states == [], (
        "parallel generator checks transiently changed source state:\n"
        + "\n".join(repr(state) for state in transient_states[:5])
    )


def test_closed_domains_parse_to_live_enums():
    """Each declared closed domain resolves to a non-empty live enum (the
    discovery parser still finds the variants — drift in the enum location or a
    parser regression is caught here, not silently zeroed)."""
    sa = CGM._load_structural_audit()
    manifest = CGM.load_manifest(ROOT)
    assert manifest.closed_domains, "expected at least one declared closed domain"
    for cd in manifest.closed_domains:
        enum_file = ROOT / cd["enum_file"]
        assert enum_file.is_file(), f"{cd['name']}: missing {cd['enum_file']}"
        variants = sa._count_enum_variants(
            enum_file.read_text(errors="replace", encoding="utf-8"), cd["enum_name"]
        )
        assert variants, f"{cd['name']}: parsed 0 variants of {cd['enum_name']}"


def test_backlog_collection_reports_sites_and_declared_zero_domains(tmp_path: Path):
    """Baseline writing retains exact sites and zero entries after source edits."""
    root = _mirror_min_tree(tmp_path)
    relative = "runtime/molt-passes/src/collector_probe.rs"
    offending = root / relative
    offending.parent.mkdir(parents=True, exist_ok=True)
    offending.write_text(_silent_default_match("Terminator"), encoding="utf-8")

    counts, sites = CGM.collect_backlog_sites(root)
    assert counts["Terminator"] == 1
    assert sites["Terminator"] == [f"{relative}:2"]
    assert counts["OpCode"] == 0
    assert sites["OpCode"] == []
    assert sum(counts.values()) == 1

    offending.unlink()
    counts, sites = CGM.collect_backlog_sites(root)
    assert counts["Terminator"] == 0
    assert sites["Terminator"] == []
    assert counts["OpCode"] == 0
    assert sites["OpCode"] == []
    assert sum(counts.values()) == 0


# --- 2. proven-to-find-debt: the closed-domain auditor --------------------


def _silent_default_match(enum: str) -> str:
    return (
        f"fn classify(t: &{enum}) -> bool {{\n"
        f"    match t {{\n"
        f"        {enum}::Branch {{ .. }} => true,\n"
        f"        {enum}::CondBranch {{ .. }} => true,\n"
        f"        _ => false,\n"
        f"    }}\n"
        f"}}\n"
    )


def _failloud_default_match(enum: str) -> str:
    return (
        f"fn lower(t: &{enum}) {{\n"
        f"    match t {{\n"
        f"        {enum}::Branch {{ .. }} => emit_branch(),\n"
        f"        {enum}::CondBranch {{ .. }} => emit_cond(),\n"
        f'        _ => panic!("unsupported terminator {{:?}}", t),\n'
        f"    }}\n"
        f"}}\n"
    )


def _value_producer_match(enum: str) -> str:
    # Produces enum values in arm BODIES; does NOT dispatch on the enum.
    return (
        f"fn pick(step: i64) -> {enum} {{\n"
        f"    match step.signum() {{\n"
        f"        -1 => {enum}::Branch {{ target: a }},\n"
        f"        _ => {enum}::CondBranch {{ cond: c }},\n"
        f"    }}\n"
        f"}}\n"
    )


def _scan(rust: str, enum: str, variants: set[str], audited: set[str] | None = None):
    sa = CGM._load_structural_audit()
    return CGM._scan_closed_domain_matches(
        sa,
        rust,
        "runtime/molt-passes/src/tir/passes/synthetic.rs",
        enum,
        variants,
        audited or set(),
    )


_TERM_VARIANTS = {
    "Branch",
    "CondBranch",
    "Switch",
    "StateDispatch",
    "Return",
    "Unreachable",
}


def test_silent_default_closed_domain_match_is_flagged():
    """The core defense: a `match` over a closed domain that covers a SUBSET then
    silently defaults IS the dispatch-handler-mirror-hazard and must be flagged."""
    findings = _scan(_silent_default_match("Terminator"), "Terminator", _TERM_VARIANTS)
    assert len(findings) == 1, f"expected 1 silent-default finding, got {findings}"
    assert findings[0].kind == "closed_domain"
    assert "SILENT default" in findings[0].detail


def test_failloud_default_closed_domain_match_is_not_flagged():
    """A fail-loud default (panic/unreachable/Err) is the CORRECT fail-closed
    dispatch pattern — a new variant panics, never silently miscompiles."""
    findings = _scan(
        _failloud_default_match("Terminator"), "Terminator", _TERM_VARIANTS
    )
    assert findings == [], f"fail-loud default wrongly flagged: {findings}"


def test_value_producer_match_is_not_flagged():
    """A match that PRODUCES enum values in arm bodies (but dispatches on
    something else) is not a closed-domain classifier and must not be flagged —
    the arm-pattern-vs-arm-body precision guard."""
    findings = _scan(_value_producer_match("Terminator"), "Terminator", _TERM_VARIANTS)
    assert findings == [], f"value-producer match wrongly flagged: {findings}"


def test_audited_default_is_not_flagged():
    """A file explicitly listed in the domain's audited_defaults is exempt (the
    per-site justified escape valve)."""
    audited = {"runtime/molt-passes/src/tir/passes/synthetic.rs"}
    findings = _scan(
        _silent_default_match("Terminator"), "Terminator", _TERM_VARIANTS, audited
    )
    assert findings == [], f"audited default wrongly flagged: {findings}"


def test_generated_table_consumer_match_is_not_flagged():
    """A match that consumes a generated *_table() result is a generated-role
    consumer, not a hand-maintained authority over the raw enum."""
    rust = (
        "fn scan(t: &Terminator) {\n"
        "    match terminator_kind_table(t) {\n"
        "        TerminatorKind::Branch => record(),\n"
        "        TerminatorKind::CondBranch => record(),\n"
        "        _ => {}\n"
        "    }\n"
        "}\n"
    )
    findings = _scan(rust, "Terminator", _TERM_VARIANTS)
    assert findings == [], f"generated-table consumer wrongly flagged: {findings}"


def test_single_variant_guard_is_not_flagged():
    """A single `Terminator::X` mention (a guard/equality check, not a
    classifier) must not be flagged — needs >= 2 dispatched variants."""
    rust = (
        "fn is_return(t: &Terminator) -> bool {\n"
        "    match t {\n"
        "        Terminator::Return { .. } => true,\n"
        "        _ => false,\n"
        "    }\n"
        "}\n"
    )
    findings = _scan(rust, "Terminator", _TERM_VARIANTS)
    assert findings == [], f"single-variant guard wrongly flagged: {findings}"


def test_longer_enum_name_does_not_alias_closed_domain():
    """`LirTerminator::` is a distinct enum and must not be counted as the raw
    `Terminator` domain merely because its spelling has the same suffix."""
    rust = _silent_default_match("LirTerminator")
    findings = _scan(rust, "Terminator", _TERM_VARIANTS)
    assert findings == [], f"longer enum name aliased Terminator: {findings}"


def test_exhaustive_no_wildcard_match_is_not_flagged():
    """A match with no wildcard is rustc-enforced exhaustive — trusted (the
    discovery firewall: the parser cannot manufacture a pass rustc would fail)."""
    rust = (
        "fn lower(t: &Terminator) {\n"
        "    match t {\n"
        "        Terminator::Branch { .. } => a(),\n"
        "        Terminator::CondBranch { .. } => b(),\n"
        "        Terminator::Switch { .. } => c(),\n"
        "        Terminator::StateDispatch { .. } => d(),\n"
        "        Terminator::Return { .. } => e(),\n"
        "        Terminator::Unreachable => f(),\n"
        "    }\n"
        "}\n"
    )
    findings = _scan(rust, "Terminator", _TERM_VARIANTS)
    assert findings == [], f"exhaustive match wrongly flagged: {findings}"


# --- 2b. proven-to-find-debt: end-to-end regression detection -------------


def _mirror_min_tree(
    tmp_path: Path, *, exclude_toolchains: frozenset[str] = frozenset()
) -> Path:
    """Build a minimal but VALID mirror of the meta-gate's inputs in tmp_path:
    the manifest, closed-domain enum files, and a CI file that satisfies every
    ci_checkable generator's --check-step requirement (so the only gating signal
    is whatever WE inject). Executable audit code remains canonical repository
    authority; the mirror is scan data only. Returns the temp root."""

    import shutil

    (tmp_path / "tools").mkdir()
    shutil.copy(ROOT / "tools" / "generator_manifest.toml", tmp_path / "tools")
    manifest = CGM.load_manifest(ROOT)
    # Make every registered generator file exist + every output exist, so the
    # gating/orphan checks are clean in the mirror.
    for g in manifest.generators:
        gtool = tmp_path / g["tool"]
        gtool.parent.mkdir(parents=True, exist_ok=True)
        gtool.write_text(_CONTRACT_STUB, encoding="utf-8")
        for out in g["outputs"]:
            op = tmp_path / out
            op.parent.mkdir(parents=True, exist_ok=True)
            if not op.exists():
                op.write_text("// stub output\n", encoding="utf-8")
        # A declared sync_test must exist (the loader validates this).
        st = g.get("sync_test")
        if st:
            sp = tmp_path / st
            sp.parent.mkdir(parents=True, exist_ok=True)
            if not sp.exists():
                sp.write_text("# stub sync test\n", encoding="utf-8")
    for og in manifest.orphan_generated:
        op = tmp_path / og["path"]
        op.parent.mkdir(parents=True, exist_ok=True)
        op.write_text("// @generated stub. DO NOT EDIT.\n", encoding="utf-8")
    for cd in manifest.closed_domains:
        dst = tmp_path / cd["enum_file"]
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / cd["enum_file"], dst)
    # The proof plan gates every CI-checkable generator through the one
    # in-process runner, whose receipt carries every generator's toolchains.
    toolchains = sorted(
        {
            name
            for g in manifest.generators
            if g.get("ci_checkable", True) and not g.get("discovery_only", False)
            for name in g.get("toolchains", [])
            if name not in exclude_toolchains
        }
    )
    (tmp_path / "tools" / "proof_plan.toml").write_text(
        'schema = "synthetic"\n'
        "[[command]]\n"
        'id = "repository.generators"\n'
        'argv = ["python3", "tools/generators.py", "check"]\n'
        f"toolchains = {toolchains!r}\n".replace("'", '"'),
        encoding="utf-8",
    )
    return tmp_path


_CONTRACT_STUB = (
    "from tools.generator_io import generator_main\n"
    "def generated_outputs():\n"
    "    return {}\n"
    "def main(argv=None):\n"
    "    return generator_main(generated_outputs, argv)\n"
)


def _write_baseline(tmp_path: Path, counts: dict[str, int]) -> None:
    import json

    (tmp_path / "tools" / "generator_manifest_baseline.json").write_text(
        json.dumps({"closed_domain_silent_defaults": counts}) + "\n",
        encoding="utf-8",
    )


def test_canonical_structural_audit_scans_synthetic_root(tmp_path: Path):
    root = _mirror_min_tree(tmp_path)
    assert not (root / "tools" / "structural_audit.py").exists()
    offending = root / "runtime" / "molt-passes" / "src" / "synthetic_probe.rs"
    offending.parent.mkdir(parents=True, exist_ok=True)
    offending.write_text(_silent_default_match("Terminator"), encoding="utf-8")

    structural_audit = CGM._load_structural_audit()
    assert (
        Path(structural_audit.__file__).resolve()
        == (ROOT / "tools" / "structural_audit.py").resolve()
    )
    findings = CGM.audit_closed_domains(
        root,
        CGM.load_manifest(root),
        structural_audit,
    )
    assert any(
        finding.kind == "closed_domain"
        and finding.location.split(":", 1)[0].endswith("synthetic_probe.rs")
        for finding in findings
    )


def test_closed_domain_test_ownership_does_not_exclude_production(tmp_path: Path):
    root = _mirror_min_tree(tmp_path)
    crate = root / "runtime" / "molt-passes"
    crate.mkdir(parents=True, exist_ok=True)
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "synthetic"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    fixture = crate / "tests" / "independent_oracle.rs"
    fixture.parent.mkdir(parents=True, exist_ok=True)
    fixture.write_text(_silent_default_match("Terminator"), encoding="utf-8")
    production = crate / "src" / "tests" / "production.rs"
    production.parent.mkdir(parents=True, exist_ok=True)
    production.write_text(_silent_default_match("Terminator"), encoding="utf-8")

    findings = CGM.audit_closed_domains(
        root, CGM.load_manifest(root), CGM._load_structural_audit()
    )
    sites = [
        finding.location for finding in findings if finding.kind == "closed_domain"
    ]
    assert any("src/tests/production.rs" in site for site in sites)
    assert not any("independent_oracle.rs" in site for site in sites)


def test_injected_regression_fails_the_gate(tmp_path: Path):
    """THE central proof the gate is real, not theater: with a baseline of 0,
    inject ONE silent-default match over the closed Terminator domain and prove
    the ratchet fires a gating regression. (The clean mirror has 0 offending
    sites, so baseline=0 is its true baseline; the injected site makes live=1.)"""
    root = _mirror_min_tree(tmp_path)
    _write_baseline(root, {"OpCode": 0, "Terminator": 0})

    # Sanity: before injection the mirror is GREEN.
    _v, summary0, gating0 = CGM.run_all(root)
    assert gating0 == [], f"clean mirror unexpectedly had gating violations: {gating0}"
    assert summary0["closed_domain_counts"].get("Terminator", 0) == 0

    # Inject ONE new offending hand-written match over Terminator.
    offending = root / "runtime" / "molt-passes" / "src" / "tir" / "passes"
    offending.mkdir(parents=True, exist_ok=True)
    (offending / "synthetic_regression.rs").write_text(
        _silent_default_match("Terminator"), encoding="utf-8"
    )

    _violations, summary, gating = CGM.run_all(root)
    assert summary["closed_domain_counts"].get("Terminator", 0) == 1, (
        "expected the injected match to raise the live Terminator count to 1"
    )
    regressions = [v for v in gating if v.kind == "closed_domain_regression"]
    assert regressions, (
        "injected silent-default match did NOT trip the ratchet — the gate is theater"
    )
    assert "Terminator" in regressions[0].location


def test_injected_orphan_generated_file_fails_the_gate(tmp_path: Path):
    """Inject an unregistered @generated file under an owned source root and prove
    the orphan scan fires (proven-to-find-debt for the orphan half)."""
    root = _mirror_min_tree(tmp_path)
    _write_baseline(root, {"OpCode": 0, "Terminator": 0})
    # An unregistered generated file under an owned root, matching no output.
    orphan_dir = root / "runtime" / "molt-ir" / "src"
    orphan_dir.mkdir(parents=True, exist_ok=True)
    (orphan_dir / "ghost_generated.rs").write_text(
        "// @generated by nobody. DO NOT EDIT.\npub const X: u8 = 0;\n",
        encoding="utf-8",
    )

    # A mixed producer owns its explicit output; family prose cannot hide a
    # generated sibling that was never declared.
    mixed = next(
        row
        for row in CGM.load_manifest(root).generators
        if row.get("output_family") and row["outputs"]
    )
    fixed = root / mixed["outputs"][0]
    fixed.write_text("# @generated by the declared producer\n", encoding="utf-8")
    sibling = fixed.with_name(f"{fixed.stem}_undeclared{fixed.suffix}")
    sibling.write_text("# @generated by an undeclared producer\n", encoding="utf-8")

    _violations, _summary, gating = CGM.run_all(root)
    orphans = [v for v in gating if v.kind == "orphan"]
    assert orphans, "injected orphan generated file did NOT trip the scan"
    assert any("ghost_generated.rs" in v.location for v in orphans)
    assert any(v.location == sibling.relative_to(root).as_posix() for v in orphans)
    assert all(v.location != fixed.relative_to(root).as_posix() for v in orphans)


def _scan_records(cache: Path) -> ScanRecords:
    CGM._load_structural_audit()
    return ScanRecords("generator_manifest", owner=CGM.__file__, cache_root=cache)


def test_generator_records_keep_inventory_and_gate_verdict_fresh(
    tmp_path: Path,
) -> None:
    root = _mirror_min_tree(tmp_path)
    _write_baseline(root, {"OpCode": 0, "Terminator": 0})
    target = root / "runtime/molt-passes/src/probe.rs"
    target.parent.mkdir(parents=True, exist_ok=True)
    original = _failloud_default_match("Terminator")
    target.write_text(original, encoding="utf-8")

    def scan():
        records = _scan_records(tmp_path / "cache")
        result = CGM.run_all(root, records=records)
        assert result == CGM.run_all(root)
        if records.misses:
            assert records.publish()
        return result, records

    assert scan()[0][2] == []
    _result, warm = scan()
    assert warm.hits > 0 and warm.misses == 0

    # Same size and mtime cannot hide changed bytes behind a passing record.
    stamp = target.stat()
    target.write_text(original.replace("panic!", "quiet!"), encoding="utf-8")
    os.utime(target, ns=(stamp.st_atime_ns, stamp.st_mtime_ns))
    assert target.stat().st_size == stamp.st_size
    (_findings, summary, gating), changed = scan()
    assert changed.misses > 0
    assert summary["closed_domain_counts"]["Terminator"] == 1
    assert any(v.kind == "closed_domain_regression" for v in gating)

    # The baseline is live policy, never a cached final verdict.
    _write_baseline(root, {"OpCode": 0, "Terminator": 1})
    (_findings, _summary, gating), changed_baseline = scan()
    assert changed_baseline.misses == 0 and changed_baseline.hits > 0
    assert gating == []
    _write_baseline(root, {"OpCode": 0, "Terminator": 0})
    assert scan()[0][2]
    target.write_text(original, encoding="utf-8")
    assert scan()[0][2] == []

    # Inventory is live even when all earlier file facts replay.
    orphan = target.with_name("new_authority.rs")
    orphan.write_text("// @generated by no registered producer\n", encoding="utf-8")
    assert any(v.kind == "orphan" for v in scan()[0][2])
    orphan.unlink()
    assert scan()[0][2] == []
    target.unlink()
    assert scan()[0][2] == []


def test_generator_records_key_live_domain_and_path_policy(tmp_path: Path) -> None:
    root = _mirror_min_tree(tmp_path)
    manifest = CGM.load_manifest(root)
    domain = next(
        cd for cd in manifest.closed_domains if cd["enum_name"] == "Terminator"
    )
    target = root / "runtime/molt-passes/src/probe.rs"
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(_silent_default_match("Terminator"), encoding="utf-8")
    sa = CGM._load_structural_audit()

    def scan():
        records = _scan_records(tmp_path / "cache")
        findings = CGM.audit_closed_domains(root, manifest, sa, records=records)
        assert findings == CGM.audit_closed_domains(root, manifest, sa)
        if records.misses:
            assert records.publish()
        return [
            v
            for v in findings
            if v.location.startswith(target.relative_to(root).as_posix())
        ], records

    before, _cold = scan()
    assert len(before) == 1 and before[0].severity == "high"
    assert scan()[1].misses == 0

    enum_file = root / domain["enum_file"]
    enum_text = enum_file.read_text(encoding="utf-8")
    enum_file.write_text(
        enum_text.replace("enum Terminator {", "enum Terminator {\n    CacheProbe,", 1),
        encoding="utf-8",
    )
    expanded, variants = scan()
    assert variants.misses > 0
    assert expanded[0].detail != before[0].detail

    target = target.rename(target.with_name("exception.rs"))
    moved, location = scan()
    assert location.misses > 0 and moved[0].severity == "critical"
    domain["audited_defaults"] = [target.relative_to(root).as_posix()]
    audited, policy = scan()
    assert audited == [] and policy.misses > 0
    domain["audited_defaults"] = []
    assert scan()[0] == moved

    enum_file.unlink()
    missing = CGM.audit_closed_domains(
        root, manifest, sa, records=_scan_records(tmp_path / "cache")
    )
    assert any(v.kind == "closed_domain_structural" for v in missing)


def test_generator_records_do_not_freeze_rust_test_ownership(tmp_path: Path) -> None:
    root = _mirror_min_tree(tmp_path)
    crate = root / "runtime/molt-passes"
    crate.mkdir(parents=True, exist_ok=True)
    (crate / "Cargo.toml").write_text(
        '[package]\nname = "probe"\nversion = "0.1.0"\n', encoding="utf-8"
    )
    production = crate / "src/probe.rs"
    production.parent.mkdir(parents=True, exist_ok=True)
    production.write_text(_silent_default_match("Terminator"), encoding="utf-8")
    manifest, sa = CGM.load_manifest(root), CGM._load_structural_audit()
    records = _scan_records(tmp_path / "cache")
    assert any(
        "src/probe.rs" in v.location
        for v in CGM.audit_closed_domains(root, manifest, sa, records=records)
    )
    assert records.publish()
    tests = crate / "tests"
    tests.mkdir()
    production.rename(tests / "probe.rs")
    findings = CGM.audit_closed_domains(
        root, manifest, sa, records=_scan_records(tmp_path / "cache")
    )
    assert not any("probe.rs" in v.location for v in findings)


def test_generator_orphan_inventory_prunes_excluded_directories(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    root = _mirror_min_tree(tmp_path)
    excluded = root / "runtime/target"
    excluded.mkdir()
    (excluded / "ignored.rs").write_text("// @generated\n", encoding="utf-8")
    sa = CGM._load_structural_audit()
    scandir = sa.os.scandir
    observed = []

    def observe(path):
        observed.append(Path(path))
        assert Path(path) != excluded, "an excluded directory must never be enumerated"
        return scandir(path)

    install_module_view(monkeypatch, "os", sa.os, sa, scandir=observe)
    assert (
        CGM.detect_orphans(root, CGM.load_manifest(root), CGM._load_structural_audit())
        == []
    )
    assert root / "runtime" in observed


def test_runner_renders_every_generator_after_its_upstreams() -> None:
    """tools/generators.py owns generator order: upstreams first, proof plan last."""
    import tomllib
    from tools import generators

    order = [g.tool for g in generators.manifest_generators()]
    position = {tool: index for index, tool in enumerate(order)}
    manifest = CGM.load_manifest(ROOT)
    expected = {
        g["tool"]
        for g in manifest.generators
        if g.get("check_mode") and not g.get("discovery_only", False)
    }
    assert set(order) == expected
    assert order[-1] == generators.PROOF_PLAN
    for g in manifest.generators:
        for upstream in g.get("upstream_generators", []):
            if g["tool"] in position and upstream in position:
                assert position[upstream] < position[g["tool"]], (g["tool"], upstream)
    assets = tomllib.loads(
        (ROOT / "src/molt/browser_asset_graph.toml").read_text("utf-8")
    )
    asset_paths = {"wasm/" + row["path"] for row in assets["asset"]}
    producers = {
        row["tool"]
        for row in manifest.generators
        if asset_paths.intersection(row["outputs"])
    }
    graph = next(
        row
        for row in manifest.generators
        if row["tool"] == "tools/gen_browser_asset_graph.py"
    )
    assert producers <= set(graph["upstream_generators"])


def test_targeted_write_synchronizes_declared_consumers_once_in_order(
    tmp_path, monkeypatch
):
    import hashlib
    from contextlib import nullcontext
    from types import SimpleNamespace
    from tools import generators

    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text("", encoding="utf-8")
    upstream, middle, downstream = (tmp_path / name for name in ("a", "b", "c"))
    for path in (upstream, middle, downstream):
        path.write_text("old\n", encoding="utf-8")
    manifest = tmp_path / "tools/generator_manifest.toml"
    manifest.write_text(
        """
[[generator]]
tool = "producer"
check_mode = true
toolchains = []
[[generator]]
tool = "consumer"
check_mode = true
toolchains = []
upstream_generators = ["producer"]
[[generator]]
tool = "leaf"
check_mode = true
toolchains = []
upstream_generators = ["producer", "consumer"]
[[generator]]
tool = "unrelated"
check_mode = true
toolchains = []
""",
        encoding="utf-8",
    )
    read_manifest = generators.manifest_generators
    monkeypatch.setattr(
        generators, "manifest_generators", lambda: read_manifest(manifest)
    )
    monkeypatch.setattr(generators, "ROOT", tmp_path)
    monkeypatch.setattr(
        generators.harness_memory_guard,
        "repo_process_sentinel",
        lambda **_: nullcontext(),
    )
    rendered = []

    def render(tool):
        rendered.append(tool)
        if tool == "producer":
            return {upstream: "current\n"}
        if tool == "consumer":
            return {middle: hashlib.sha256(upstream.read_bytes()).hexdigest() + "\n"}
        if tool == "leaf":
            return {downstream: "seen:" + middle.read_text(encoding="utf-8")}
        pytest.fail("targeted write rendered an unrelated generator")

    monkeypatch.setattr(
        generators,
        "load_generator",
        lambda tool: SimpleNamespace(generated_outputs=lambda: render(tool)),
    )
    assert generators.main(["write", "--only", "producer", "--only", "producer"]) == 0
    assert rendered == ["producer", "consumer", "leaf"]
    expected = hashlib.sha256(b"current\n").hexdigest() + "\n"
    assert middle.read_text(encoding="utf-8") == expected
    assert downstream.read_text(encoding="utf-8") == "seen:" + expected
    rendered.clear()
    assert generators.main(["check", "--only", "producer"]) == 0
    assert rendered == ["producer"]


@pytest.mark.parametrize("explicit_host", [False, True])
def test_targeted_write_requires_explicit_host_input_consumers(
    tmp_path, monkeypatch, explicit_host
):
    from contextlib import nullcontext
    from types import SimpleNamespace
    from tools import generators

    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text("", encoding="utf-8")
    rows = [
        generators.Generator("producer", (), True, ()),
        generators.Generator("host-input", ("producer",), False, ()),
    ]
    monkeypatch.setattr(generators, "ROOT", tmp_path)
    monkeypatch.setattr(generators, "manifest_generators", lambda: rows)
    monkeypatch.setattr(
        generators.harness_memory_guard,
        "repo_process_sentinel",
        lambda **_: nullcontext(),
    )
    rendered = []
    monkeypatch.setattr(
        generators,
        "load_generator",
        lambda tool: SimpleNamespace(
            generated_outputs=lambda: rendered.append(tool) or {}
        ),
    )
    arguments = ["write", "--only", "producer"]
    if explicit_host:
        assert generators.main([*arguments, "--only", "host-input"]) == 0
        assert rendered == ["producer", "host-input"]
    else:
        with pytest.raises(SystemExit) as caught:
            generators.main(arguments)
        assert caught.value.code == 2
        assert rendered == []


def test_per_generator_check_command_is_flagged_as_duplicate(tmp_path: Path) -> None:
    root = _mirror_min_tree(tmp_path)
    proof_plan_path = root / "tools" / "proof_plan.toml"
    proof_plan_path.write_text(
        proof_plan_path.read_text(encoding="utf-8") + "[[command]]\n"
        'id = "repository.op-kinds"\n'
        'argv = ["python3", "tools/gen_op_kinds.py", "--check"]\n',
        encoding="utf-8",
    )

    _violations, _summary, gating = CGM.run_all(root)
    assert any(
        violation.kind == "ungated"
        and violation.location == "tools/gen_op_kinds.py"
        and "repository.op-kinds" in violation.detail
        for violation in gating
    )


def test_generator_without_the_contract_fails_gate(tmp_path: Path) -> None:
    root = _mirror_min_tree(tmp_path)
    (root / "tools" / "gen_op_kinds.py").write_text(
        "import sys\nif '--check' in sys.argv:\n    raise SystemExit(0)\n",
        encoding="utf-8",
    )

    _violations, _summary, gating = CGM.run_all(root)
    assert any(
        violation.kind == "ungated"
        and violation.location == "tools/gen_op_kinds.py"
        and "generator_io.py contract" in violation.detail
        for violation in gating
    )


def test_generator_toolchain_missing_from_proof_receipt_fails_gate(
    tmp_path: Path,
) -> None:
    import tomllib

    root = _mirror_min_tree(tmp_path, exclude_toolchains=frozenset({"rustfmt"}))
    proof_plan_path = root / "tools" / "proof_plan.toml"
    plan = tomllib.loads(proof_plan_path.read_text(encoding="utf-8"))
    assert "rustfmt" not in plan["command"][0]["toolchains"]

    _violations, _summary, gating = CGM.run_all(root)
    assert any(
        violation.kind == "ungated"
        and violation.location == "tools/gen_python_effects.py"
        and "rustfmt" in violation.detail
        for violation in gating
    )


def test_generated_marker_inside_string_literal_is_not_an_orphan(tmp_path: Path):
    """Generated banners emitted as data are not generated-file headers."""
    root = _mirror_min_tree(tmp_path)
    _write_baseline(root, {"OpCode": 0, "Terminator": 0})
    handwritten = root / "runtime" / "molt-backend-native" / "src" / "codegen_ssa"
    handwritten.mkdir(parents=True, exist_ok=True)
    (handwritten / "prelude.rs").write_text(
        "fn emit_header(output: &mut String) {\n"
        "    output.push_str(concat!(\n"
        '        "// Auto-generated - do not edit\\n",\n'
        '        "#![allow(dead_code)]\\n",\n'
        "    ));\n"
        "}\n",
        encoding="utf-8",
    )

    _violations, _summary, gating = CGM.run_all(root)
    orphans = [v for v in gating if v.kind == "orphan"]
    assert orphans == []


# --- 2c. proven-to-find-debt: gating & manifest validation ----------------


def test_ungated_generator_is_flagged(tmp_path: Path):
    """A registered generator with no proof-plan command (and ci_checkable true) is
    flagged ungated."""
    import shutil

    (tmp_path / "tools").mkdir()
    shutil.copy(ROOT / "tools" / "structural_audit.py", tmp_path / "tools")
    shutil.copy(ROOT / "tools" / "check_generator_manifest.py", tmp_path / "tools")
    # A minimal manifest with one ci_checkable generator and an empty proof plan.
    (tmp_path / "tools" / "generator_manifest.toml").write_text(
        "schema_version = 1\n"
        'generated_scan_roots = ["runtime", "src", "tools"]\n'
        "[[generator]]\n"
        'tool = "tools/gen_op_kinds.py"\n'
        'outputs = ["runtime/molt-ir/src/tir/op_kinds_generated.rs"]\n'
        'source = "x"\n'
        "toolchains = []\n"
        "check_mode = true\n"
        'check_command = "tools/gen_op_kinds.py --check"\n'
        'sync_test_reason = "stub"\n'
        "closed_domains = []\n"
        "discovery_only = false\n",
        encoding="utf-8",
    )
    # The generator file must exist for the "ungated, not missing" path.
    (tmp_path / "tools" / "gen_op_kinds.py").write_text("# stub\n", encoding="utf-8")
    (tmp_path / "tools" / "proof_plan.toml").write_text(
        'schema = "synthetic"\n', encoding="utf-8"
    )
    _violations, summary, gating = CGM.run_all(tmp_path)
    ungated = [v for v in gating if v.kind == "ungated"]
    assert ungated, "a generator with no proof-plan --check command was not flagged"


def test_phantom_sync_test_fails_loud(tmp_path: Path):
    """A declared sync_test that names a non-existent file is a fail-loud
    ManifestError — the manifest must not claim coverage that does not exist."""
    import shutil

    (tmp_path / "tools").mkdir()
    shutil.copy(ROOT / "tools" / "check_generator_manifest.py", tmp_path / "tools")
    (tmp_path / "tools" / "generator_manifest.toml").write_text(
        "schema_version = 1\n"
        'generated_scan_roots = ["runtime"]\n'
        "[[generator]]\n"
        'tool = "tools/gen_x.py"\n'
        'outputs = ["a"]\n'
        'source = "s"\n'
        "toolchains = []\n"
        "check_mode = true\n"
        'check_command = "tools/gen_x.py --check"\n'
        'sync_test = "tests/test_does_not_exist.py"\n'
        "closed_domains = []\n"
        "discovery_only = false\n",
        encoding="utf-8",
    )
    with pytest.raises(CGM.ManifestError, match="sync_test .* does not exist"):
        CGM.load_manifest(tmp_path)


@pytest.mark.parametrize(
    ("outputs", "family", "error"),
    [
        ('["a"]', None, None),
        ("[]", '"stub files"', None),
        ("[]", None, "declare a non-empty outputs list or an output_family"),
        ('["a"]', '"stub files"', None),
        ("[]", '"  "', "output_family must be a non-empty string"),
    ],
)
def test_generator_declares_fixed_outputs_and_or_an_output_family(
    tmp_path: Path, outputs: str, family: str | None, error: str | None
) -> None:
    """A producer names its fixed outputs, dynamic family, or both.

    An unexplained empty outputs list is a lie; family prose never exempts an
    undeclared generated file from the orphan scan.
    """
    (tmp_path / "tools").mkdir()
    (tmp_path / "tests").mkdir()
    (tmp_path / "tests" / "test_x.py").write_text("", encoding="utf-8")
    (tmp_path / "tools" / "generator_manifest.toml").write_text(
        "schema_version = 1\n"
        'generated_scan_roots = ["runtime"]\n'
        "[[generator]]\n"
        'tool = "tools/gen_x.py"\n'
        f"outputs = {outputs}\n"
        + ("" if family is None else f"output_family = {family}\n")
        + 'source = "s"\n'
        "toolchains = []\n"
        "check_mode = true\n"
        'sync_test = "tests/test_x.py"\n'
        "closed_domains = []\n"
        "discovery_only = false\n",
        encoding="utf-8",
    )
    if error is None:
        CGM.load_manifest(tmp_path)
        return
    with pytest.raises(CGM.ManifestError, match=error):
        CGM.load_manifest(tmp_path)


def test_malformed_manifest_temp(tmp_path: Path):
    """Concrete fail-loud check via a temp manifest (the closed_domain owner does
    not declare the domain)."""
    import shutil

    (tmp_path / "tools").mkdir()
    shutil.copy(ROOT / "tools" / "check_generator_manifest.py", tmp_path / "tools")
    (tmp_path / "tools" / "generator_manifest.toml").write_text(
        "schema_version = 1\n"
        'generated_scan_roots = ["runtime"]\n'
        "[[generator]]\n"
        'tool = "tools/gen_x.py"\n'
        'outputs = ["a"]\n'
        'source = "s"\n'
        "toolchains = []\n"
        "check_mode = true\n"
        'sync_test_reason = "synthetic domain-ownership fixture"\n'
        "closed_domains = []\n"
        "discovery_only = false\n"
        "[[closed_domain]]\n"
        'name = "OpCode"\n'
        'enum_file = "x.rs"\n'
        'enum_name = "OpCode"\n'
        'owned_by = "tools/gen_x.py"\n',
        encoding="utf-8",
    )
    with pytest.raises(CGM.ManifestError, match="closed_domain OpCode not listed"):
        CGM.load_manifest(tmp_path)


def test_generator_scans_use_selected_root_and_refresh_manifest(tmp_path):
    left, right = tmp_path / "left", tmp_path / "right"
    left.mkdir()
    right.mkdir()
    for root in (left, right):
        _mirror_min_tree(root)
        target = root / "runtime/molt-passes/src/custody_probe.rs"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(_silent_default_match("Terminator"), encoding="utf-8")
    relative = "runtime/molt-passes/src/custody_probe.rs"
    manifest_path = left / "tools/generator_manifest.toml"
    original = manifest_path.read_text(encoding="utf-8")
    declaration = (
        '\n[[orphan_generated]]\npath = "' + relative + '"\n'
        'producer = "independent fixture"\nreason = "declared source projection"\n'
    )
    manifest_path.write_text(original + declaration, encoding="utf-8")
    sa = CGM._load_structural_audit()

    def findings(root):
        return [
            v
            for v in CGM.audit_closed_domains(root, CGM.load_manifest(root), sa)
            if v.location.split(":", 1)[0] == relative
        ]

    assert findings(left) == []  # manifest-only ownership, no magic header
    assert findings(right), "the other root must retain its real missing-arm finding"
    manifest_path.write_text(original, encoding="utf-8")
    assert findings(left), "a new operation must observe removed generator ownership"
    # Orphan detection uses the same explicit-root authority, even when the
    # caller deliberately supplies a manifest without the on-disk declaration.
    before = CGM.load_manifest(left)
    manifest_path.write_text(original + declaration, encoding="utf-8")
    orphans = CGM.detect_orphans(left, before, sa)
    assert any(v.kind == "orphan" and v.location == relative for v in orphans)
    manifest_path.write_text(original, encoding="utf-8")
    assert not any(v.location == relative for v in CGM.detect_orphans(left, before, sa))


@pytest.mark.parametrize("action", ["check", "write"])
def test_generator_selected_preflight_reports_all_before_any_render(
    tmp_path, monkeypatch, capsys, action
):
    from tools import generators, proof_plan

    source = tmp_path / "src/molt/target_python_policy.py"
    source.parent.mkdir(parents=True)
    source.write_text(
        "REQUIRED_TARGET_PYTHON_SHORT_VERSIONS = ('3.13', '3.14')\n", encoding="utf-8"
    )
    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text(
        """
[[toolchain_policy]]
name = "uv"
executable = "uv"
version_pattern = '^ok$'
[[toolchain_policy]]
name = "target-pythons"
python_versions = "required-targets"
[[toolchain_policy]]
name = "node"
executable = "node"
version_pattern = '^ok$'
[[toolchain_policy]]
name = "acorn"
executable = "node"
version_pattern = '^ok$'
dependencies = ["node"]
""",
        encoding="utf-8",
    )
    rows = [
        generators.Generator("unicode", (), True, ("target-pythons",)),
        generators.Generator("browser", (), True, ("acorn",)),
    ]
    monkeypatch.setattr(generators, "ROOT", tmp_path)
    monkeypatch.setattr(generators, "manifest_generators", lambda: rows)

    def probe(policy, **kwargs):
        if policy.name == "uv":
            return {
                "version": "ok",
                "launcher_sha256": "a" * 64,
                "executable_sha256": "b" * 64,
            }
        if policy.name == "target-pythons.3.13":
            raise OSError("CPython probe unavailable")
        if policy.name == "target-pythons.3.14":
            return {
                "version": "wrong",
                "launcher_sha256": "a" * 64,
                "executable_sha256": "b" * 64,
            }
        if policy.name == "node":
            return None
        pytest.fail("blocked Acorn probe ran")

    monkeypatch.setattr(proof_plan, "_version_fingerprint", probe)
    monkeypatch.setattr(
        generators,
        "load_generator",
        lambda _: pytest.fail("render/import began before admission"),
    )
    assert generators.main([action]) == 1
    message = capsys.readouterr().err
    for expected in (
        "3.13",
        "3.14",
        "node",
        "acorn",
        "blocked",
        "OSError",
        "unicode",
        "browser",
    ):
        assert expected in message
    assert not list(tmp_path.rglob("*.generated*"))


def test_generator_only_avoids_unrelated_tools_and_policy_materialization(
    tmp_path, monkeypatch
):
    from contextlib import nullcontext
    from types import SimpleNamespace
    from tools import generators, proof_plan

    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text(
        """
[[toolchain_policy]]
name = "unrelated"
node_package = "missing"
package_lock = "missing/lock"
""",
        encoding="utf-8",
    )
    rows = [
        generators.Generator("simple", (), True, ()),
        generators.Generator("browser", (), True, ("unrelated",)),
    ]
    monkeypatch.setattr(generators, "ROOT", tmp_path)
    monkeypatch.setattr(generators, "manifest_generators", lambda: rows)
    monkeypatch.setattr(
        proof_plan,
        "_version_fingerprint",
        lambda _, **_kw: pytest.fail("unselected tool probed"),
    )
    rendered = []
    monkeypatch.setattr(
        generators,
        "load_generator",
        lambda tool: SimpleNamespace(
            generated_outputs=lambda: rendered.append(tool) or {}
        ),
    )
    monkeypatch.setattr(
        generators.harness_memory_guard,
        "repo_process_sentinel",
        lambda **_: nullcontext(),
    )
    assert generators.main(["check", "--only", "simple"]) == 0
    assert rendered == ["simple"]


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX executable fixture")
def test_generator_admission_projects_its_explicit_source_root(tmp_path, monkeypatch):
    import os
    from types import SimpleNamespace
    from molt import tool_releases
    from tools import generators

    provider = tmp_path / "selected generator tools"
    provider.mkdir()
    executable = provider / "cat"
    # Retain the native image and its utility basename: multicall coreutils
    # dispatch by argv[0], and macOS system images cannot safely be copied.
    executable.symlink_to("/bin/cat")
    (tmp_path / "tool-version.txt").write_text(
        "selected-generator-tool\n", encoding="utf-8"
    )
    observed_roots = []

    def discover(name, root, *, environ, cwd):
        assert cwd is None
        assert name == "cat"
        assert root == tmp_path
        observed_roots.append(root)
        return SimpleNamespace(executable=executable)

    monkeypatch.setattr(tool_releases, "discover_pinned_tool", discover)
    before = dict(os.environ)
    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text(
        """
[[toolchain_policy]]
name = "cat"
projection = "tool-release"
executable = "cat"
version_args = ["tool-version.txt"]
version_pattern = '^selected-generator-tool$'
""",
        encoding="utf-8",
    )
    rows = [generators.Generator("selected-generator", (), True, ("cat",))]
    admission = generators.admit_generators(rows, root=tmp_path)
    # Admission discovers once to decide whether to provision and once to
    # fingerprint the admitted installation; both read the explicit root.
    assert observed_roots == [tmp_path, tmp_path]
    assert admission.fingerprints["cat"]["version"] == "selected-generator-tool"
    assert admission.fingerprints["cat"]["path"] == str(executable)
    assert admission.bindings == {}
    # The projection is the caller's to apply: admission wrote nothing here.
    assert dict(os.environ) == before


def test_generator_manifest_refuses_undeclared_prerequisites(tmp_path):
    (tmp_path / "tools").mkdir()
    source = (ROOT / "tools/generator_manifest.toml").read_text(encoding="utf-8")
    import re

    source, count = re.subn(r"(?m)^toolchains = .*\n", "", source, count=1)
    assert count == 1
    (tmp_path / "tools/generator_manifest.toml").write_text(source, encoding="utf-8")
    with pytest.raises(CGM.ManifestError, match="missing explicit toolchains"):
        CGM.load_manifest(tmp_path)


@pytest.mark.parametrize("action", ["check", "write"])
def test_all_missing_selected_unicode_providers_refuse_before_any_generator_import(
    tmp_path, monkeypatch, capsys, action
):
    import subprocess

    keep_probe_commands_as_written(monkeypatch)
    from tools import generators, proof_plan, toolchain_probe
    from tests.tools.test_tool_identity_reuse import selected_runtime_fixture

    fixture = selected_runtime_fixture(tmp_path, monkeypatch)
    monkeypatch.setattr(generators, "BuildPythonAdmission", fixture.admission_class)
    current = fixture.minor
    other = f"3.{int(current.split('.')[1]) + 1}"
    source = tmp_path / "src/molt/target_python_policy.py"
    source.parent.mkdir(parents=True)
    source.write_text(
        f"REQUIRED_TARGET_PYTHON_SHORT_VERSIONS = ({current!r}, {other!r})\n",
        encoding="utf-8",
    )
    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text(
        """
[[toolchain_policy]]
name = "uv"
executable = "uv"
version_args = ["--version"]
version_pattern = '^uv 0.13.1$'
[[toolchain_policy]]
name = "target-pythons"
python_versions = "required-targets"
""",
        encoding="utf-8",
    )
    installed = list(fixture.installations)
    for _library, unicode_file in fixture.installations.values():
        unicode_file.unlink()
    original_run = toolchain_probe.subprocess.run

    def run(command, **kwargs):
        argv = list(command)
        if argv[0] == "uv":
            version = argv[argv.index("--python") + 1]
            output = installed[0 if version == current else 1]
            return subprocess.CompletedProcess(argv, 0, output + "\n", "")
        if argv == [str(fixture.uv), "--version"]:
            return subprocess.CompletedProcess(argv, 0, "uv 0.13.1\n", "")
        return original_run(command, **kwargs)

    install_module_view(monkeypatch, "subprocess", subprocess, toolchain_probe, run=run)
    monkeypatch.setattr(
        proof_plan,
        "find_executable",
        lambda _command, *, environment, cwd=None: Path(str(fixture.uv)),
    )
    monkeypatch.setattr(generators, "ROOT", tmp_path)
    rows = [
        generators.Generator("first-generator", (), True, ()),
        generators.Generator("unicode", (), True, ("target-pythons",)),
    ]
    monkeypatch.setattr(generators, "manifest_generators", lambda: rows)
    monkeypatch.setattr(
        generators,
        "load_generator",
        lambda _: pytest.fail("generator imported before Unicode admission"),
    )
    assert generators.main([action]) == 1
    error = capsys.readouterr().err
    assert current in error and other in error and "unicode" in error
    assert error.count("FileNotFoundError") == 2


def test_unicode_generation_has_no_target_interpreter_prerequisite():
    from tools import gen_unicode_width

    entry = next(
        item
        for item in CGM.load_manifest(ROOT).generators
        if item["tool"] == "tools/gen_unicode_width.py"
    )
    assert not entry.get("toolchains", [])
    assert entry["outputs"] == ["runtime/molt-obj-model/src/unicode_generated.rs"]
    assert not hasattr(gen_unicode_width, "harness_memory_guard")
    # Generation consumes the admitted source catalog; interpreter selection is
    # only a differential-test oracle and cannot alter a production table.
    assert gen_unicode_width.OUTPUT == ROOT / entry["outputs"][0]


def test_changed_generators_select_by_derived_inputs_and_declared_outputs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools.generators import Generator, changed_generators

    files = {
        "data/table.toml": "x = 1\n",
        "data/other.toml": "y = 1\n",
        "data/glob/rows.toml": "r = 1\n",
        "tools/table_reader.py": (
            "from pathlib import Path\n\n"
            "TABLE = Path(__file__).resolve().parents[1] / 'data' / 'table.toml'\n\n"
            "def load():\n    return TABLE.read_text(encoding='utf-8')\n"
        ),
        # The generator reads the table one import away, never by name.
        "tools/gen_table.py": (
            "from tools.table_reader import load\n\n"
            "def generated_outputs():\n    return {'out/table.txt': load()}\n"
        ),
        "tools/gen_other.py": "def generated_outputs():\n    return {}\n",
        # The manifest path lives in another module's constant, which the
        # static scan cannot follow; the manifest `source` names it.
        "data/manifest.toml": "m = 1\n",
        "tools/manifest_paths.py": (
            "from pathlib import Path\n\n"
            "MANIFEST = Path(__file__).resolve().parents[1] / 'data/manifest.toml'\n"
        ),
        "tools/gen_manifest.py": (
            "from tools.manifest_paths import MANIFEST\n\n"
            "def generated_outputs():\n    return {'out/m.txt': MANIFEST.read_text()}\n"
        ),
        "tools/gen_host.py": (
            "from tools.table_reader import load\n\n"
            "def generated_outputs():\n    return {}\n"
        ),
        "out/table.txt": "x = 1\n",
        "out/other.txt": "fixed\n",
    }
    for relative, text in files.items():
        path = tmp_path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def git(*args: str, stdin: str | None = None) -> str:
        return run_guarded_test_process(
            ["git", "-C", str(tmp_path), *args], check=True, input=stdin
        ).stdout.strip()

    git("init", "-q")
    git("add", "-A")
    git(
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-qm",
        "base",
    )
    base = git("rev-parse", "HEAD")
    generators = [
        Generator("tools/gen_table.py", (), True, (), ("out/table.txt",)),
        Generator(
            "tools/gen_other.py",
            (),
            True,
            (),
            ("out/other.txt",),
            ("data/*/rows.toml",),
        ),
        Generator(
            "tools/gen_manifest.py",
            (),
            True,
            (),
            (),
            ("data/manifest.toml", "tools/manifest_paths.py", "prose (not a path)"),
        ),
        # A host-input generator renders only when named, even when reached.
        Generator("tools/gen_host.py", (), False, (), ()),
    ]
    assert changed_generators(generators, base, root=tmp_path) == ()
    # An input two hops away (gen_table -> table_reader -> data/table.toml).
    (tmp_path / "data/table.toml").write_text("x = 2\n", encoding="utf-8")
    assert changed_generators(generators, base, root=tmp_path) == (
        "tools/gen_table.py",
    )
    # A path no generator reads selects none of them.
    (tmp_path / "data/table.toml").write_text("x = 1\n", encoding="utf-8")
    (tmp_path / "data/other.toml").write_text("y = 2\n", encoding="utf-8")
    assert changed_generators(generators, base, root=tmp_path) == ()
    # A hand edit of a declared output selects the generator that owns it.
    (tmp_path / "out/other.txt").write_text("edited\n", encoding="utf-8")
    assert changed_generators(generators, base, root=tmp_path) == (
        "tools/gen_other.py",
    )
    (tmp_path / "out/other.txt").write_text("fixed\n", encoding="utf-8")
    # A declared source glob selects its generator.
    (tmp_path / "data/glob/rows.toml").write_text("r = 2\n", encoding="utf-8")
    assert changed_generators(generators, base, root=tmp_path) == (
        "tools/gen_other.py",
    )
    (tmp_path / "data/glob/rows.toml").write_text("r = 1\n", encoding="utf-8")
    # A declared `source` file the scan cannot see still selects its generator.
    (tmp_path / "data/manifest.toml").write_text("m = 2\n", encoding="utf-8")
    assert changed_generators(generators, base, root=tmp_path) == (
        "tools/gen_manifest.py",
    )
    # Relative to the empty tree every path changed: every reproducible one,
    # with no dependency graph to build.
    import tools.test_dependency_graph as graph_module

    def no_graph(*_args, **_kwargs):
        raise AssertionError("the empty tree selects every generator")

    monkeypatch.setattr(graph_module, "load_graph", no_graph)
    empty = git("hash-object", "-t", "tree", "--stdin", stdin="")
    assert changed_generators(generators, empty, root=tmp_path) == (
        "tools/gen_table.py",
        "tools/gen_other.py",
        "tools/gen_manifest.py",
    )


def test_consumers_of_a_republished_python_module_render_in_a_fresh_interpreter(
    tmp_path, monkeypatch
):
    """The runner renders every generator in one interpreter. On 2026-11-06 a
    CPython pin bump rewrote src/molt/_python_release_generated.py, yet
    gen_host_capabilities (which declares gen_stdlib_module_union upstream and
    reads the module through molt.target_python, already imported) rendered the
    old release facts: three outputs stayed stale until a second `write`.
    A consumer of a republished Python module now renders in a fresh child."""
    from contextlib import nullcontext
    from types import SimpleNamespace
    from tools import generators

    (tmp_path / "tools").mkdir()
    (tmp_path / "tools/proof_plan.toml").write_text("", encoding="utf-8")
    module, table, leaf, data, reader = (
        tmp_path / name for name in ("release.py", "t.rs", "l.rs", "d.json", "r.rs")
    )
    for path in (module, table, leaf, data, reader):
        path.write_text("old\n", encoding="utf-8")
    manifest = tmp_path / "tools/generator_manifest.toml"
    manifest.write_text(
        f"""
[[generator]]
tool = "python-producer"
check_mode = true
toolchains = []
outputs = ["{module.name}"]
[[generator]]
tool = "module-consumer"
check_mode = true
toolchains = []
upstream_generators = ["python-producer"]
outputs = ["{table.name}"]
[[generator]]
tool = "transitive"
check_mode = true
toolchains = []
upstream_generators = ["module-consumer"]
outputs = ["{leaf.name}"]
[[generator]]
tool = "data-producer"
check_mode = true
toolchains = []
outputs = ["{data.name}"]
[[generator]]
tool = "data-consumer"
check_mode = true
toolchains = []
upstream_generators = ["data-producer"]
outputs = ["{reader.name}"]
""",
        encoding="utf-8",
    )
    read_manifest = generators.manifest_generators
    monkeypatch.setattr(
        generators, "manifest_generators", lambda: read_manifest(manifest)
    )
    monkeypatch.setattr(generators, "ROOT", tmp_path)
    monkeypatch.setattr(
        generators.harness_memory_guard,
        "repo_process_sentinel",
        lambda **_: nullcontext(),
    )
    outputs = {
        "python-producer": {module: "RELEASE = (3, 12, 16)\n"},
        "data-producer": {data: "{}\n"},
        "data-consumer": {reader: "read\n"},
        "transitive": {leaf: "leaf\n"},
    }
    in_process, fresh = [], []

    def render(tool):
        in_process.append(tool)
        if tool not in outputs:
            pytest.fail(f"{tool} rendered beside a stale import of its upstream")
        return outputs[tool]

    monkeypatch.setattr(
        generators,
        "load_generator",
        lambda tool: SimpleNamespace(generated_outputs=lambda: render(tool)),
    )
    monkeypatch.setattr(generators, "_write_in_fresh_interpreter", fresh.append)
    assert generators.main(["write"]) == 0
    # The direct consumer may import the republished module, so it renders in
    # a child. Its own consumer renders fresh only if the child published a
    # Python module; here it published Rust, so that consumer stays in-process.
    assert fresh == ["module-consumer"]
    assert sorted(in_process) == sorted(
        ["python-producer", "transitive", "data-producer", "data-consumer"]
    )
    assert module.read_text(encoding="utf-8") == "RELEASE = (3, 12, 16)\n"
