"""The ledger merge driver: findings rows merge by their ID, not by line.

Each case is a three-way merge whose right answer follows from what each side
did to which row. The last tests run the driver inside real Git rebases and
cherry-picks, the operations the landing queue performs, on the exact shapes
that conflicted on 2026-10-21: two lanes each adding a row at the top of a
section, and a lane editing a row next to one that main moved.
"""

from __future__ import annotations

import re
import sys
import shutil
import time
from collections.abc import Callable, Sequence
from pathlib import Path
from subprocess import CompletedProcess

import pytest

from tests.process_guard_common import run_guarded_test_process
from tools import ledger_merge

ROOT = Path(__file__).resolve().parents[2]


def _ledger(
    open_rows: list[str], fixed_rows: list[str], prose: str = "Open findings."
) -> str:
    def rows(items: list[str]) -> str:
        return "".join(f"| {item} | x |\n" for item in items)

    return (
        "# Ledger\n\n"
        "## Open\n\n"
        f"{prose}\n\n"
        "| ID | Finding |\n|----|---------|\n"
        f"{rows(open_rows)}\n"
        "## Fixed\n\n"
        "| ID | Fix |\n|----|-----|\n"
        f"{rows(fixed_rows)}"
    )


def _row(text: str, key: str, body: str) -> str:
    return text.replace(f"| {key} | x |", f"| {key} | {body} |")


def _merge(base: str, ours: str, theirs: str) -> ledger_merge.MergeResult:
    return ledger_merge.merge_documents(base, ours, theirs)


def _keys(text: str) -> list[str]:
    return [
        line.split("|")[1].strip()
        for line in text.splitlines()
        if ledger_merge._ROW.match(line)
    ]


def test_rows_both_sides_add_at_the_same_spot_are_both_kept() -> None:
    base = _ledger(["HF-1", "HF-2"], ["HF-0"])
    ours = _ledger(["HF-10", "HF-1", "HF-2"], ["HF-0"])
    theirs = _ledger(["HF-11", "HF-1", "HF-2"], ["HF-9", "HF-0"])

    result = _merge(base, ours, theirs)

    assert result.conflicts == ()
    assert _keys(result.text) == ["HF-11", "HF-10", "HF-1", "HF-2", "HF-9", "HF-0"]


def test_a_moved_and_rewritten_row_follows_its_side() -> None:
    base = _ledger(["HF-1", "HF-2"], ["HF-0"])
    # Main fixed HF-2: it leaves Open for the top of Fixed with new text.
    ours = _row(_ledger(["HF-1"], ["HF-2", "HF-0"]), "HF-2", "fixed by main")
    # The lane rewrote HF-1, the row next to it.
    theirs = _row(base, "HF-1", "lane progress")

    result = _merge(base, ours, theirs)

    assert result.conflicts == ()
    assert _keys(result.text) == ["HF-1", "HF-2", "HF-0"]
    assert "| HF-1 | lane progress |" in result.text
    assert "| HF-2 | fixed by main |" in result.text
    assert result.text.count("| HF-2 |") == 1


def test_the_other_side_moves_a_row_the_frame_left_alone() -> None:
    base = _ledger(["HF-1", "HF-2"], ["HF-0"])
    ours = _row(base, "HF-1", "ours")
    theirs = _ledger(["HF-1"], ["HF-2", "HF-0"])

    result = _merge(base, ours, theirs)

    assert _keys(result.text) == ["HF-1", "HF-2", "HF-0"]
    assert "## Fixed" in result.text.split("| HF-2 |")[0]


def test_a_deleted_row_stays_deleted_and_an_edit_elsewhere_survives() -> None:
    base = _ledger(["HF-1", "HF-2"], ["HF-0"])
    ours = _ledger(["HF-1"], ["HF-0"])
    theirs = _row(base, "HF-0", "theirs")

    result = _merge(base, ours, theirs)

    assert _keys(result.text) == ["HF-1", "HF-0"]
    assert "| HF-0 | theirs |" in result.text


def test_one_side_changes_prose_and_the_other_changes_rows() -> None:
    base = _ledger(["HF-1"], ["HF-0"])
    ours = _ledger(["HF-1"], ["HF-0"], prose="Open findings, all of them.")
    theirs = _row(_ledger(["HF-7", "HF-1"], ["HF-0"]), "HF-1", "theirs")

    result = _merge(base, ours, theirs)

    assert result.conflicts == ()
    assert "Open findings, all of them." in result.text
    assert _keys(result.text) == ["HF-7", "HF-1", "HF-0"]
    assert "| HF-1 | theirs |" in result.text


def test_both_sides_rewriting_one_row_is_a_conflict() -> None:
    base = _ledger(["HF-1", "HF-2"], ["HF-0"])
    ours = _row(base, "HF-1", "ours")
    theirs = _row(_row(base, "HF-1", "theirs"), "HF-2", "theirs too")

    result = _merge(base, ours, theirs)

    assert result.conflicts == ("HF-1",)
    block = result.text.split("<<<<<<< ours\n")[1].split(">>>>>>> theirs\n")[0]
    assert block == "| HF-1 | ours |\n=======\n| HF-1 | theirs |\n"
    assert "| HF-2 | theirs too |" in result.text


@pytest.mark.parametrize(
    "ours_prose", ["Ours changed the prose.", "Ours changed it differently."]
)
def test_prose_both_sides_changed_falls_back_to_a_text_merge(ours_prose: str) -> None:
    base = _ledger(["HF-1"], ["HF-0"])
    ours = _ledger(["HF-1"], ["HF-0"], prose=ours_prose)
    theirs = _ledger(["HF-1"], ["HF-0"], prose="Theirs changed the prose.")

    with pytest.raises(ledger_merge._Unmergeable):
        _merge(base, ours, theirs)


def test_a_duplicated_row_key_falls_back_to_a_text_merge() -> None:
    base = _ledger(["HF-1"], ["HF-0"])
    with pytest.raises(ledger_merge._Unmergeable):
        _merge(base, _ledger(["HF-1", "HF-1"], ["HF-0"]), base)


def test_class_tables_key_their_rows_apart_from_the_findings() -> None:
    # 2026-11-20: the `| Row | v0.1 class |` table repeats finding ids; keyed by
    # bare id its rows collided with the findings rows ("row V1-01 appears
    # twice") and sent every ledger merge to a text merge with conflicts.
    def ledger(rows: list[str]) -> str:
        return (
            "# Ledger\n\n## Open\n\n| ID | Finding |\n|----|---------|\n"
            + "".join(f"| {row} | x |\n" for row in rows)
            + "\n## Classes\n\n| Row | V1 class |\n|----|---------|\n"
            + "".join(f"| {row} | release_blocking |\n" for row in rows)
            + "\n| Row | v0.1 class |\n|----|---------|\n"
            + "".join(f"| {row} | post_v0_1 |\n" for row in rows)
        )

    result = _merge(
        ledger(["HF-1"]), ledger(["HF-2", "HF-1"]), ledger(["HF-3", "HF-1"])
    )
    assert not result.conflicts
    for row in ("HF-2", "HF-3"):
        assert f"| {row} | x |" in result.text
        assert f"| {row} | release_blocking |" in result.text
        assert f"| {row} | post_v0_1 |" in result.text


def _git(repo: Path, *args: str):
    return run_guarded_test_process(
        ["git", *args], cwd=str(repo), check=True, capture_output=True, text=True
    )


def _repo_with_driver(tmp_path: Path, base: str) -> Path:
    repo = tmp_path / "repo"
    repo.mkdir()
    _git(repo, "init", "-q", "-b", "main")
    _git(repo, "config", "user.email", "test@example.invalid")
    _git(repo, "config", "user.name", "Test")
    driver = f'"{sys.executable}" "{ROOT / "tools" / "ledger_merge.py"}" %O %A %B'
    _git(repo, "config", "merge.molt-ledger.driver", driver)
    (repo / ".gitattributes").write_text(
        "LEDGER.md merge=molt-ledger\n", encoding="utf-8"
    )
    (repo / "LEDGER.md").write_text(base, encoding="utf-8")
    _git(repo, "add", ".")
    _git(repo, "commit", "-q", "-m", "base")
    return repo


def test_a_cherry_pick_merges_two_rows_added_at_the_same_spot(tmp_path: Path) -> None:
    base = _ledger(["HF-1"], ["HF-0"])
    repo = _repo_with_driver(tmp_path, base)
    _git(repo, "switch", "-q", "-c", "lane")
    (repo / "LEDGER.md").write_text(
        _ledger(["HF-11", "HF-1"], ["HF-0"]), encoding="utf-8"
    )
    _git(repo, "commit", "-q", "-am", "lane opens HF-11")
    _git(repo, "switch", "-q", "main")
    (repo / "LEDGER.md").write_text(
        _ledger(["HF-10", "HF-1"], ["HF-0"]), encoding="utf-8"
    )
    _git(repo, "commit", "-q", "-am", "main opens HF-10")

    _git(repo, "cherry-pick", "lane")

    assert _keys((repo / "LEDGER.md").read_text(encoding="utf-8")) == [
        "HF-11",
        "HF-10",
        "HF-1",
        "HF-0",
    ]


def test_a_rebase_merges_a_row_move_beside_a_row_edit(tmp_path: Path) -> None:
    base = _ledger(["HF-1", "HF-2"], ["HF-0"])
    repo = _repo_with_driver(tmp_path, base)
    _git(repo, "switch", "-q", "-c", "lane")
    (repo / "LEDGER.md").write_text(
        _row(base, "HF-1", "lane progress"), encoding="utf-8"
    )
    _git(repo, "commit", "-q", "-am", "lane records HF-1")
    _git(repo, "switch", "-q", "main")
    fixed = _row(_ledger(["HF-1"], ["HF-2", "HF-0"]), "HF-2", "fixed by main")
    (repo / "LEDGER.md").write_text(fixed, encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "main fixes HF-2")
    _git(repo, "switch", "-q", "lane")

    _git(repo, "rebase", "main")

    text = (repo / "LEDGER.md").read_text(encoding="utf-8")
    assert _keys(text) == ["HF-1", "HF-2", "HF-0"]
    assert "| HF-1 | lane progress |" in text and "| HF-2 | fixed by main |" in text


def test_a_conflicting_row_stops_the_cherry_pick(tmp_path: Path) -> None:
    base = _ledger(["HF-1"], ["HF-0"])
    repo = _repo_with_driver(tmp_path, base)
    _git(repo, "switch", "-q", "-c", "lane")
    (repo / "LEDGER.md").write_text(_row(base, "HF-1", "lane"), encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "lane")
    _git(repo, "switch", "-q", "main")
    (repo / "LEDGER.md").write_text(_row(base, "HF-1", "main"), encoding="utf-8")
    _git(repo, "commit", "-q", "-am", "main")

    picked = run_guarded_test_process(
        ["git", "cherry-pick", "lane"], cwd=str(repo), capture_output=True, text=True
    )

    assert picked.returncode != 0
    assert "<<<<<<< ours" in (repo / "LEDGER.md").read_text(encoding="utf-8")


def _with_families(text: str, families: dict[str, tuple[str, str]]) -> str:
    rows = "".join(
        f"| {letter}. {name} | apparatus | - | cause | {keys} |\n"
        for letter, (name, keys) in families.items()
    )
    return text.replace(
        "## Fixed\n",
        "### Family dependency order\n\n"
        "| Family | Stratum | HF-459 axes | Cause | Keys |\n|---|---|---|---|---|\n"
        f"{rows}\n"
        "## Fixed\n",
    )


def _family_keys(text: str, letter: str) -> str:
    line = next(line for line in text.splitlines() if line.startswith(f"| {letter}. "))
    return line.strip().strip("|").split("|")[-1].strip()


def test_family_keys_merge_as_a_set_when_both_sides_edit_one_family() -> None:
    # The 2026-10-29 refusal: one lane opened a row in family C, main closed
    # another; both edited C's key list, so the old driver merged as text.
    base = _with_families(
        _ledger(["HF-1", "HF-2"], ["HF-0"]), {"C": ("Cells", "HF-1, HF-2")}
    )
    ours = _with_families(
        _ledger(["HF-10", "HF-1", "HF-2"], ["HF-0"]),
        {"C": ("Cells", "HF-1, HF-2, HF-10")},
    )
    theirs = _with_families(
        _ledger(["HF-1"], ["HF-2", "HF-0"]), {"C": ("Cells", "HF-1")}
    )

    result = _merge(base, ours, theirs)

    assert result.conflicts == ()
    assert _family_keys(result.text, "C") == "HF-1, HF-10"
    assert _keys(result.text) == ["HF-10", "HF-1", "HF-2", "HF-0"]


def test_both_sides_renaming_one_family_is_a_conflict() -> None:
    base = _with_families(_ledger(["HF-1"], []), {"C": ("Cells", "HF-1")})
    ours = _with_families(_ledger(["HF-1"], []), {"C": ("Graph cells", "HF-1")})
    theirs = _with_families(_ledger(["HF-1"], []), {"C": ("Proof cells", "HF-1")})

    result = _merge(base, ours, theirs)

    assert result.conflicts == ("family C",)


def test_generated_merge_attributes_are_the_manifest_projection() -> None:
    from tools import generated_merge

    assert generated_merge.generated_outputs()[ROOT / ".gitattributes"] == (
        ROOT / ".gitattributes"
    ).read_text(encoding="utf-8")
    owners = generated_merge.output_owners(ROOT)
    result = _git(ROOT, "check-attr", "merge", "--", *owners)
    attributes = {
        line.rsplit(": ", 2)[0]: line.rsplit(": ", 1)[1]
        for line in result.stdout.splitlines()
    }
    for path, owner in owners.items():
        assert (attributes[path] == "binary") == owner.eligible


# The checkout, its base commit, the source file and its generated output.
GeneratedRepo = tuple[Path, str, Path, Path]

NUMERIC_TOOL = "tools/gen_python_numeric_errors.py"
NUMERIC_SOURCE = "config/python_numeric_errors.toml"
NUMERIC_OUTPUT = "runtime/molt-runtime-core/src/numeric_error_policy_generated.rs"


def _numeric_source(**messages: str) -> str:
    """The live policy with a new CPython 3.12 message in each named context."""
    text = (ROOT / NUMERIC_SOURCE).read_text(encoding="utf-8")
    for name, message in messages.items():
        text, count = re.subn(
            rf'(name = "{name}"\n(?:.+\n)*?python_3_12 = )".*"',
            rf'\g<1>"{message}"',
            text,
        )
        assert count == 1, name
    return text


def _numeric_output(source: Path) -> str:
    from tools import gen_python_numeric_errors as numeric

    return numeric.render(
        numeric.load_policy(source), **numeric.render_options(Path(NUMERIC_OUTPUT))
    )


@pytest.fixture
def generated_repo(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> GeneratedRepo:
    """Real generator/CLI sources, selected image, and two independent source edits."""
    from tools import generated_merge

    repo = tmp_path / "repo"
    repo.mkdir()
    for directory in ("tools", "src", "config"):
        shutil.copytree(
            ROOT / directory,
            repo / directory,
            ignore=shutil.ignore_patterns("__pycache__", "node_modules"),
        )
    for file in (
        "pyproject.toml",
        "uv.lock",
        ".python-version",
        "Cargo.toml",
        ".gitignore",
        # The producer's import closure reads the finding keys.
        "tests/__init__.py",
        "tests/findings/__init__.py",
        "docs/agent/V1_HANDOFF_FINDINGS.md",
    ):
        (repo / file).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / file, repo / file)
    # The selected producer needs no external toolchain. Keep the real runner,
    # import boundary and guard, with just this proof cell's declared producers.
    (repo / "tools/proof_plan.toml").write_text("", encoding="utf-8")
    manifest = f"""schema_version = 1
[[generator]]
tool = "{NUMERIC_TOOL}"
outputs = ["{NUMERIC_OUTPUT}"]
check_mode = true
idempotent = true
toolchains = []
[[generator]]
tool = "tools/generated_merge.py"
outputs = [".gitattributes"]
check_mode = true
idempotent = true
toolchains = []
[[generator]]
tool = "tools/external.py"
outputs = ["external.txt"]
ci_checkable = false
ci_skip_reason = "external oracle is absent"
idempotent = true
check_mode = true
toolchains = []
"""
    (repo / "tools/generator_manifest.toml").write_text(manifest, encoding="utf-8")
    with monkeypatch.context() as patch:
        patch.setattr(generated_merge, "ROOT", repo)
        (repo / ".gitattributes").write_text(
            generated_merge.generated_outputs()[repo / ".gitattributes"],
            encoding="utf-8",
        )
    source = repo / NUMERIC_SOURCE
    output = repo / NUMERIC_OUTPUT
    output.parent.mkdir(parents=True)
    output.write_text(_numeric_output(source), encoding="utf-8")
    (repo / "external.txt").write_text("base\n", encoding="utf-8")
    _git(repo, "init", "-q", "-b", "main")
    _git(repo, "config", "user.name", "Test")
    _git(repo, "config", "user.email", "test@example.invalid")
    # Support sources stay outside the fixture's branch content. Only the
    # actual merge inputs are versioned; neither source is a fake generator.
    (repo / ".git/info/exclude").write_text(
        "tools/\n/src/\nconfig/\ntests/\ndocs/\npyproject.toml\nuv.lock\nCargo.toml\n",
        encoding="utf-8",
    )
    _git(
        repo,
        "add",
        ".gitattributes",
        ".gitignore",
        ".python-version",
        "external.txt",
    )
    _git(repo, "add", "-f", NUMERIC_SOURCE, NUMERIC_OUTPUT)
    _git(repo, "commit", "-qm", "base")
    base = _git(repo, "rev-parse", "HEAD").stdout.strip()
    _git(repo, "branch", "lane")
    for branch, edit in (
        ("main", {"IntegerTrueDivision": "main edit"}),
        ("lane", {"ModularPowerZero": "lane edit"}),
    ):
        _git(repo, "switch", "-q", branch)
        source.write_text(_numeric_source(**edit), encoding="utf-8")
        output.write_text(_numeric_output(source), encoding="utf-8")
        _git(repo, "commit", "-qam", f"{branch} edit")
    _git(repo, "switch", "-q", "main")
    # This tiny Git fixture borrows the runner's image; it does not publish a
    # managed image bound to the disposable merged checkout.
    monkeypatch.setenv("MOLT_VENV", sys.prefix)
    monkeypatch.delenv("UV_PROJECT_ENVIRONMENT", raising=False)
    return repo, base, source, output


def _pending_merge(repo: Path, ref: str = "lane"):
    return run_guarded_test_process(
        ["git", "merge", "--no-edit", ref], cwd=repo, capture_output=True, text=True
    )


def _assert_generated_union(repo: Path, source: Path, output: Path) -> None:
    # Independent membership oracle plus byte identity with the canonical producer.
    generated = output.read_text(encoding="utf-8")
    assert '"main edit"' in generated and '"lane edit"' in generated
    assert generated == _numeric_output(source)
    assert _git(repo, "show", f"HEAD:{NUMERIC_OUTPUT}").stdout == generated
    assert _git(repo, "status", "--porcelain").stdout == ""
    assert (
        len(_git(repo, "rev-list", "--parents", "-n", "1", "HEAD").stdout.split()) == 3
    )


def _landing_generated_candidate(repo: Path, ref: str = "lane"):
    from tools import molt_dev_queue as queue

    upstream = _git(repo, "rev-parse", "main").stdout.strip()
    tip = _git(repo, "rev-parse", ref).stdout.strip()
    request = queue.LandingRequest(
        "merge-fixture", tip, str(repo), ref, "2026-11-01T08:00:00+00:00"
    )
    calls = []

    def run(args):
        calls.append(tuple(args))
        result = run_guarded_test_process(
            ["git", *args], cwd=repo, capture_output=True, text=True
        )
        return queue.GitResult(result.returncode, result.stdout, result.stderr)

    return queue.build_candidate(run, upstream, (request,)), calls


@pytest.mark.parametrize("entry", ["resolver", "worker", "runner"])
def test_generated_merge_uses_the_merged_source_tree(
    generated_repo: GeneratedRepo,
    entry: str,
    capsys: pytest.CaptureFixture[str],
    record_property: Callable[[str, object], None],
) -> None:
    from tools import generated_merge

    repo, _base, source, output = generated_repo
    started = time.perf_counter()
    if entry == "worker":
        from molt.process_environment import ProcessEnvironment
        import os

        environment = ProcessEnvironment(os.environ).updated(
            {"PYTHONPATH": os.pathsep.join((str(repo / "src"), str(repo)))}
        )
        result = run_guarded_test_process(
            [
                sys.executable,
                "-B",
                str(repo / "tools/generated_merge.py"),
                "merge",
                "lane",
            ],
            cwd=repo,
            env=environment,
            capture_output=True,
            text=True,
        )
        assert result.returncode == 0, result.stdout + result.stderr
        rendered = result.stdout
    elif entry == "resolver":
        merge = _pending_merge(repo)
        assert merge.returncode != 0
        assert (
            _git(repo, "diff", "--name-only", "--diff-filter=U").stdout.strip()
            == NUMERIC_OUTPUT
        )
        assert "<<<<<<<" not in output.read_text(encoding="utf-8")
        assert generated_merge.resolve_generated_merge(lambda args: _git(repo, *args))
        rendered = capsys.readouterr().out
    else:
        result, _calls = _landing_generated_candidate(repo)
        assert len(result.included) == 1 and result.conflicted == ()
        rendered = capsys.readouterr().out
    assert rendered.count(f"s {NUMERIC_TOOL}") == 1
    _assert_generated_union(repo, source, output)
    elapsed = time.perf_counter() - started
    record_property("merge_elapsed_seconds", elapsed)
    record_property("producer_renders", 1)
    print(f"generated merge {entry}: {elapsed:.6f}s; one producer render")


@pytest.mark.parametrize(
    ("current_version", "incoming_version", "conflict", "expected"),
    [
        (8, 8, False, 9),
        (7, 8, False, 8),
        (7, 7, False, 7),
        (6, 7, False, 8),
        (8, 6, False, 9),
        (6, 5, False, 8),
        (8, 8, True, None),
        (6, 7, True, None),
    ],
)
def test_methodology_lock_follows_merged_authored_sources(
    tmp_path: Path,
    current_version: int,
    incoming_version: int,
    conflict: bool,
    expected: int | None,
) -> None:
    import hashlib
    import json
    import tomllib

    from tools import generated_merge

    repo = tmp_path
    (repo / "tools").mkdir()
    (repo / "tools/generator_manifest.toml").write_text(
        "generator = []\n", encoding="utf-8"
    )
    (repo / "config").mkdir()
    lock = repo / "config/perf_methodology.toml"
    header = 'schema = "molt-perf-methodology-v1"\nmechanics = []\n'
    rows = '[[methodology]]\npath = "first"\nrole = "first phase"\n'
    rows += '[[methodology]]\npath = "second"\nrole = "second phase"\n'

    def digest(first: str, second: str) -> str:
        payload = {
            "schema": "molt-perf-methodology-v1",
            "files": {
                name: hashlib.sha256(value.encode()).hexdigest()
                for name, value in (("first", first), ("second", second))
            },
        }
        data = json.dumps(payload, separators=(",", ":"), sort_keys=True).encode()
        return hashlib.sha256(data).hexdigest()

    def write(version: int, first: str, second: str, description: str) -> None:
        (repo / "first").write_text(first, encoding="utf-8")
        (repo / "second").write_text(second, encoding="utf-8")
        lock.write_text(
            header
            + f'version = {version}\ncontent_sha256 = "{digest(first, second)}"\n'
            + rows.replace("first phase", description),
            encoding="utf-8",
        )

    _git(repo, "init", "-q", "-b", "main")
    _git(repo, "config", "user.name", "Test")
    _git(repo, "config", "user.email", "test@example.invalid")
    write(7, "base first", "base second", "first phase")
    _git(repo, "add", ".")
    _git(repo, "commit", "-qm", "base")
    _git(repo, "branch", "lane")
    write(current_version, "current first", "base second", "current phase")
    _git(repo, "commit", "-qam", "current edit")
    _git(repo, "switch", "-q", "lane")
    role = "incoming phase" if conflict else "first phase"
    write(incoming_version, "base first", "incoming second", role)
    _git(repo, "commit", "-qam", "incoming edit")
    _git(repo, "switch", "-q", "main")
    assert _pending_merge(repo).returncode != 0
    assert _git(repo, "diff", "--name-only", "--diff-filter=U").stdout.strip() == str(
        lock.relative_to(repo).as_posix()
    )
    before = lock.read_bytes()

    def git(args: Sequence[str]) -> CompletedProcess[str]:
        return run_guarded_test_process(
            ["git", *args], cwd=repo, capture_output=True, text=True
        )

    merged = generated_merge.resolve_generated_merge(git)
    if expected is None:
        assert not merged
        assert lock.read_bytes() == before
        assert _git(repo, "ls-files", "-u").stdout
        return

    assert merged
    actual = tomllib.loads(lock.read_text(encoding="utf-8"))
    assert actual["version"] == expected
    assert actual["content_sha256"] == digest("current first", "incoming second")
    assert actual["methodology"][0]["role"] == "current phase"
    assert _git(repo, "status", "--porcelain").stdout == ""
    assert (
        len(_git(repo, "rev-list", "--parents", "-n", "1", "HEAD").stdout.split()) == 3
    )


def test_methodology_hashes_the_regenerated_union(
    generated_repo: GeneratedRepo,
) -> None:
    import hashlib
    import json
    import tomllib

    from tools import generated_merge

    repo, base, source, output = generated_repo
    relative = output.relative_to(repo).as_posix()
    lock = repo / "config/perf_methodology.toml"
    ignore = repo / ".git/info/exclude"
    ignore.write_text(
        ignore.read_text(encoding="utf-8").replace(
            "config/\n", "config/*\n!config/perf_methodology.toml\n"
        ),
        encoding="utf-8",
    )

    def digest() -> str:
        schema = "molt-perf-methodology-v1"
        files = {relative: hashlib.sha256(output.read_bytes()).hexdigest()}
        data = json.dumps(
            {"schema": schema, "files": files}, separators=(",", ":"), sort_keys=True
        ).encode()
        return hashlib.sha256(data).hexdigest()

    def write(version: int) -> None:
        lock.write_text(
            'schema = "molt-perf-methodology-v1"\nmechanics = []\n'
            f'version = {version}\ncontent_sha256 = "{digest()}"\n'
            f'[[methodology]]\npath = "{relative}"\nrole = "input"\n',
            encoding="utf-8",
        )

    _git(repo, "switch", "-qc", "lock-base", base)
    write(7)
    _git(repo, "add", "-f", lock.relative_to(repo).as_posix())
    _git(repo, "commit", "-qm", "lock the generated input")
    for branch in ("main", "lane"):
        _git(repo, "switch", "-q", branch)
        _git(repo, "rebase", "--onto", "lock-base", base)
        write(8)
        _git(repo, "commit", "-qam", "classify changed input")
    _git(repo, "switch", "-q", "main")
    assert _pending_merge(repo).returncode != 0
    assert set(_git(repo, "diff", "--name-only", "--diff-filter=U").stdout.split()) == {
        lock.relative_to(repo).as_posix(),
        relative,
    }
    assert generated_merge.resolve_generated_merge(lambda args: _git(repo, *args))
    _assert_generated_union(repo, source, output)
    admitted = tomllib.loads(lock.read_text(encoding="utf-8"))
    assert admitted["version"] == 9
    assert admitted["content_sha256"] == digest()


def test_generated_merge_preserves_source_conflicts_without_running_a_generator(
    generated_repo: GeneratedRepo, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import generated_merge

    repo, _base, source, output = generated_repo
    source.write_text(
        _numeric_source(IntegerTrueDivision="main edit", FloatModulo="main side"),
        encoding="utf-8",
    )
    _git(repo, "commit", "-qam", "main edits shared row")
    _git(repo, "switch", "-q", "lane")
    source.write_text(
        _numeric_source(ModularPowerZero="lane edit", FloatModulo="lane side"),
        encoding="utf-8",
    )
    _git(repo, "commit", "-qam", "lane edits shared row")
    _git(repo, "switch", "-q", "main")
    assert _pending_merge(repo).returncode != 0
    before = {p: p.read_bytes() for p in (source, output)}
    index = _git(repo, "ls-files", "--stage").stdout
    assert (
        generated_merge.resolve_generated_merge(lambda args: _git(repo, *args)) is False
    )
    assert {p: p.read_bytes() for p in before} == before
    assert _git(repo, "ls-files", "--stage").stdout == index

    # `continue` refuses the open source conflict, then completes the merge.
    monkeypatch.setattr(generated_merge, "ROOT", repo)
    assert generated_merge.main(["continue"]) == 1
    assert _git(repo, "ls-files", "--stage").stdout == index
    source.write_text(
        _numeric_source(
            IntegerTrueDivision="main edit",
            ModularPowerZero="lane edit",
            FloatModulo="both sides",
        ),
        encoding="utf-8",
    )
    _git(repo, "add", "-f", NUMERIC_SOURCE)
    assert generated_merge.main(["continue"]) == 0
    _assert_generated_union(repo, source, output)


def test_generated_merge_generator_error_does_not_commit_ours(
    generated_repo: GeneratedRepo,
) -> None:
    from tools import generated_merge

    repo, _base, source, output = generated_repo
    assert _pending_merge(repo).returncode != 0
    # A real malformed merged source is rejected by the real producer.
    text = source.read_text(encoding="utf-8")
    source.write_text(text + text[text.rindex("\n[[context]]") :], encoding="utf-8")
    _git(repo, "add", "-f", NUMERIC_SOURCE)
    before = _git(repo, "rev-parse", "HEAD").stdout
    with pytest.raises(
        generated_merge.GeneratedMergeError, match="names must be unique"
    ):
        generated_merge.resolve_generated_merge(lambda args: _git(repo, *args))
    assert _git(repo, "rev-parse", "HEAD").stdout == before
    assert (
        _git(repo, "diff", "--name-only", "--diff-filter=U").stdout.strip()
        == NUMERIC_OUTPUT
    )


def test_external_generator_conflict_names_its_owner(
    generated_repo: GeneratedRepo,
) -> None:
    from tools import generated_merge

    repo, _base, _source_path, _output = generated_repo
    for branch in ("main", "lane"):
        _git(repo, "switch", "-q", branch)
        (repo / "external.txt").write_text(branch + "\n", encoding="utf-8")
        _git(repo, "commit", "-qam", branch)
    _git(repo, "switch", "-q", "main")
    assert _pending_merge(repo).returncode != 0
    with pytest.raises(
        generated_merge.GeneratedMergeError,
        match="tools/external.py: external oracle is absent",
    ):
        generated_merge.resolve_generated_merge(lambda args: _git(repo, *args))
    assert "<<<<<<<" in (repo / "external.txt").read_text(encoding="utf-8")


def test_clean_generated_merge_starts_no_resolver_or_producer(
    generated_repo: GeneratedRepo,
    monkeypatch: pytest.MonkeyPatch,
    record_property: Callable[[str, object], None],
) -> None:
    from tools import generated_merge

    repo, base, source, output = generated_repo
    expected = output.read_bytes()
    _git(repo, "switch", "-qc", "unrelated", base)
    (repo / "source.txt").write_text("independent source\n", encoding="utf-8")
    _git(repo, "add", "source.txt")
    _git(repo, "commit", "-qm", "source only")
    _git(repo, "switch", "-q", "main")

    def forbidden(_run):
        pytest.fail("clean merge invoked the generated resolver")

    monkeypatch.setattr(generated_merge, "resolve_generated_merge", forbidden)
    started = time.perf_counter()
    candidate, calls = _landing_generated_candidate(repo, "unrelated")
    elapsed = time.perf_counter() - started
    assert len(candidate.included) == 1 and candidate.conflicted == ()
    assert output.read_bytes() == expected
    assert not any(args[0] in ("diff", "add", "commit") for args in calls)
    assert _git(repo, "status", "--porcelain").stdout == ""
    record_property("merge_elapsed_seconds", elapsed)
    record_property("producer_renders", 0)
    record_property("resolver_calls", 0)
    print(
        f"clean landing merge: {elapsed:.6f}s; zero resolver/producer calls; {len(calls)} existing Git calls"
    )


@pytest.mark.parametrize("boundary", ["pin", "image"])
def test_merge_regeneration_refuses_another_interpreter_identity(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, boundary: str
) -> None:
    from tools import generators, venv_exec

    monkeypatch.setattr(generators, "ROOT", tmp_path)
    pin = ".".join(map(str, sys.version_info[:3]))
    (tmp_path / ".python-version").write_text(
        "3.12.0" if boundary == "pin" else pin, encoding="utf-8"
    )
    monkeypatch.setattr(
        venv_exec,
        "resolve_venv",
        lambda **kwargs: (
            Path(sys.prefix) if boundary == "pin" else tmp_path / "foreign-image"
        ),
    )
    with pytest.raises(ValueError, match="requires the selected CPython"):
        generators.require_merge_python()


def test_landing_generated_failure_keeps_its_error_and_restores_the_candidate(
    generated_repo: GeneratedRepo,
) -> None:
    repo, _base, _source_path, _output = generated_repo
    before = _git(repo, "rev-parse", "HEAD").stdout.strip()
    producer = repo / NUMERIC_TOOL
    source = producer.read_text(encoding="utf-8")
    assert "    contexts = load_policy()\n" in source
    producer.write_text(
        source.replace(
            "    contexts = load_policy()\n",
            '    raise ValueError("injected producer failure after source merge")\n',
        ),
        encoding="utf-8",
    )
    candidate, _calls = _landing_generated_candidate(repo)
    assert candidate.included == ()
    assert len(candidate.conflicted) == 1
    assert "injected producer failure after source merge" in candidate.conflicted[0][1]
    assert _git(repo, "rev-parse", "HEAD").stdout.strip() == before
    assert _git(repo, "status", "--porcelain").stdout == ""


def test_merge_regeneration_names_an_unavailable_selected_image(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from tools import generated_merge

    monkeypatch.delenv("MOLT_VENV", raising=False)
    monkeypatch.setenv("UV_PROJECT_ENVIRONMENT", str(tmp_path / "missing-image"))
    with pytest.raises(generated_merge.GeneratedMergeError, match="missing-image"):
        generated_merge.regenerate(ROOT, (NUMERIC_TOOL,))


def test_membership_edges_and_findings_have_distinct_merge_identity() -> None:
    from tests.integration_driver_fixture import FIXTURE_LEDGER
    from tools import finding_status

    # One lane changes classification and an edge; the other fixes an
    # unrelated row's prose. The same HF key occurs in all three tables.
    base = FIXTURE_LEDGER
    ours = base.replace("| HF-3 | post_1_0 |", "| HF-3 | apparatus |")
    ours = ours.replace(
        "| HF-2 | HF-7 | seven consumes two |",
        "| HF-9 | HF-7 | seven consumes closed nine |",
    )
    theirs = base.replace("| HF-1 | d | e | n |", "| HF-1 | actual defect | e | n |")
    result = _merge(base, ours, theirs)
    assert result.conflicts == ()
    status = finding_status.project(result.text)
    assert status.problems == ()
    assert status.classes["HF-3"] == finding_status.V1Class.APPARATUS
    assert any(
        e.source == "HF-9" and e.target == "HF-7" for e in status.dependency_edges
    )
    assert "| HF-1 | actual defect | e | n |" in result.text


def test_first_membership_and_edge_insertions_stay_in_their_own_tables() -> None:
    from tests.integration_driver_fixture import FIXTURE_LEDGER
    from tools import finding_status

    # Both sides add at the first row of a metadata table. There is no
    # preceding metadata row to anchor either addition.
    base = FIXTURE_LEDGER
    ours = base.replace("| HF-1 | d | e | n |", "| HF-1 | changed defect | e | n |")
    theirs = (
        base.replace(
            "| HF-1 | release_blocking |",
            "| HF-8 | apparatus |\n| HF-1 | release_blocking |",
        )
        .replace(
            "| A. First | engine | loop/per_op | a | HF-1, HF-3, HF-4 |",
            "| A. First | engine | loop/per_op | a | HF-1, HF-3, HF-4, HF-8 |",
        )
        .replace(
            "| HF-1 | d | e | n |",
            "| HF-8 | independent apparatus | e | n |\n| HF-1 | d | e | n |",
        )
    )
    theirs = theirs.replace(
        "| A | B | b needs a |",
        "| HF-9 | HF-6 | closed prerequisite |\n| A | B | b needs a |",
    )
    result = _merge(base, ours, theirs)
    assert result.conflicts == ()
    status = finding_status.project(result.text)
    assert len(status.v1_membership) == 8
    assert len(status.dependency_edges) == 4
    assert finding_status.dependency_problems(status) == []
    assert "| HF-1 | changed defect | e | n |" in result.text


def test_notes_both_sides_add_to_one_row_merge_cell_by_cell() -> None:
    """Two lanes each record a dated note on one finding (ledger_edit note):
    the row merges instead of conflicting, keeping both notes; a cell that
    only one side changed takes that side (2026-11-29: HF-847 conflicted on
    three rebases in one night)."""
    base = (
        _ledger(["HF-1"], ["HF-0"])
        .replace("| HF-1 | x |", "| HF-1 | Defect. | Evidence: base. | Next. |")
        .replace(
            "| ID | Finding |\n|----|---------|",
            "| ID | D | E | N |\n|---|---|---|---|",
        )
    )
    ours = base.replace("Evidence: base.", "Evidence: base. Note A (lane one).")
    theirs = base.replace(
        "Evidence: base.", "Evidence: base. Note B (lane two)."
    ).replace("| Next. |", "| Next, revised. |")

    result = _merge(base, ours, theirs)

    assert result.conflicts == ()
    assert (
        "| HF-1 | Defect. | Evidence: base. Note A (lane one). Note B (lane two). "
        "| Next, revised. |"
    ) in result.text


def test_overlapping_edits_of_one_cell_still_conflict() -> None:
    base = _ledger(["HF-1"], ["HF-0"]).replace(
        "| HF-1 | x |", "| HF-1 | the old words here |"
    )
    ours = base.replace("the old words here", "the new words here")
    theirs = base.replace("the old words here", "the other words here")

    assert _merge(base, ours, theirs).conflicts == ("HF-1",)
