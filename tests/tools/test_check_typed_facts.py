"""tools/check_typed_facts.py: new untyped facts block; old lines do not.

The oracle is a real Git repository and the real ruff: a plausible wrong
checker either flags the whole file (blocking the backlog it must leave alone)
or misses a new unannotated signature.
"""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from tests.process_guard_common import run_guarded_test_process
from tools import check_typed_facts
from tools.check_typed_facts import Finding, Severity

OLD = "def old(value):\n    return value\n"


def _git(root: Path, *args: str) -> None:
    run_guarded_test_process(
        ["git", "-C", str(root), *args],
        check=True,
        capture_output=True,
        text=True,
    )


def _commit(root: Path) -> None:
    _git(root, "add", "-A")
    _git(
        root,
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.invalid",
        "commit",
        "-q",
        "-m",
        "base",
    )


def _findings(root: Path, path: str) -> tuple[Finding, ...]:
    change = check_typed_facts.added_lines(root, "HEAD")
    return check_typed_facts.check(root, change, (Path(path),))


@pytest.fixture
def repo(tmp_path: Path) -> Path:
    root = tmp_path / "repo"
    (root / "tools").mkdir(parents=True)
    (root / "pyproject.toml").write_text(
        '[tool.ty.src]\nexclude = ["vendored/**"]\n', encoding="utf-8"
    )
    (root / "tools" / "generator_manifest.toml").write_text(
        '[[generator]]\noutputs = ["generated.py"]\n', encoding="utf-8"
    )
    (root / "lib.py").write_text(OLD, encoding="utf-8")
    _git(root, "init", "-q", "-b", "main")
    _commit(root)
    return root


def test_a_new_untyped_signature_blocks_and_the_old_backlog_does_not(
    repo: Path,
) -> None:
    (repo / "lib.py").write_text(
        OLD
        + "\n\ndef new(value):\n    return value\n\n\ndef typed(value: int) -> int:\n"
        "    return value\n",
        encoding="utf-8",
    )
    findings = _findings(repo, "lib.py")
    blocking = [f for f in findings if f.severity is Severity.BLOCKING]
    assert {(f.line, f.rule) for f in blocking} == {(5, "ANN001"), (5, "ANN201")}


BODY = OLD + "".join(f"\n\nROW_{n} = {n}\n" for n in range(20))


@pytest.mark.parametrize(
    ("text", "expected"),
    [
        (BODY, set()),
        (BODY + "\n\ndef new(value) -> int:\n    return 1\n", {(65, "ANN001")}),
        (BODY.replace("old(value)", "old(other)"), {(1, "ANN001"), (1, "ANN201")}),
    ],
    ids=["moved", "one new line", "one edited line"],
)
def test_a_moved_line_is_old_and_a_line_that_the_move_adds_is_new(
    repo: Path, text: str, expected: set[tuple[int, str]]
) -> None:
    # The switch moved the frozen front end; a diff of one path called each of
    # its lines new, and 144 old signatures blocked the landing.
    (repo / "lib.py").write_text(BODY, encoding="utf-8")
    _commit(repo)
    (repo / "donor").mkdir()
    _git(repo, "mv", "lib.py", "donor/lib.py")
    (repo / "donor" / "lib.py").write_text(text, encoding="utf-8")
    findings = _findings(repo, "donor/lib.py")
    assert {(f.line, f.rule) for f in findings} == expected


def test_an_identity_shaped_str_is_advisory_and_other_strings_are_not(
    repo: Path,
) -> None:
    (repo / "lib.py").write_text(
        OLD
        + "\n\nclass Row:\n    kind: str\n    reason: str\n    surface_kind: str | None\n",
        encoding="utf-8",
    )
    findings = _findings(repo, "lib.py")
    advisory = {(f.line, f.rule) for f in findings if f.severity is Severity.ADVISORY}
    assert advisory == {(6, "TYPED-IDENTITY"), (8, "TYPED-IDENTITY")}


def test_new_type_erasure_blocks_but_record_metadata_and_old_debt_do_not(
    repo: Path,
) -> None:
    path = Path("lib.py")
    source = """import typing as t
from typing import Any as Dynamic, cast as convert
old: Dynamic
pair: tuple[
    Dynamic,
    int,
]
"""
    (repo / path).write_text(source, encoding="utf-8")
    _commit(repo)
    (repo / path).write_text(
        source.replace("    int,", "    t.Any,")
        + """row: 'dict[str, Dynamic]' = {}
value = convert(list[Dynamic], row)
other = t.cast(t.Any, row)
label: t.Literal["Any"]
amount: t.Annotated[int, "Any"]
counts: dict[str, int] = {}
counts["name"] = 1
data = {}
data["name"] = value
data = counts
data["other"] = 2
""",
        encoding="utf-8",
    )
    findings = check_typed_facts.check(
        repo, check_typed_facts.added_lines(repo, "HEAD"), (path,)
    )
    assert [(f.line, f.rule, f.severity) for f in findings] == [
        (6, "TYPED-ANY", Severity.BLOCKING),
        (8, "TYPED-ANY", Severity.BLOCKING),
        (9, "TYPED-CAST", Severity.BLOCKING),
        (10, "TYPED-CAST", Severity.BLOCKING),
        (16, "TYPED-FIELD", Severity.ADVISORY),
    ]


def test_any_in_a_signature_container_and_behind_an_alias_blocks(repo: Path) -> None:
    (repo / "lib.py").write_text(
        """from typing import Any
Report = dict[str, Any]
def take(row: dict[str, Any]) -> list[Any]:
    return [row]
def give(report: Report) -> int:
    held: Report = report
    return len(held)
""",
        encoding="utf-8",
    )
    assert [(f.line, f.rule) for f in _findings(repo, "lib.py")] == [
        (3, "TYPED-ANY"),
        (3, "TYPED-ANY"),
        (5, "TYPED-ANY"),
        (6, "TYPED-ANY"),
    ]


def test_non_python_change_needs_no_python_manifest_or_git(tmp_path: Path) -> None:
    paths = check_typed_facts.checked_python_paths(tmp_path, ["README.md"])
    nothing = check_typed_facts.AddedLines(tmp_path, {}, frozenset())
    assert check_typed_facts.check(tmp_path, nothing, paths) == ()


def test_excluded_and_generated_files_are_not_checked(repo: Path) -> None:
    (repo / "vendored").mkdir()
    for path in ("vendored/mirror.py", "generated.py", "lib.py"):
        (repo / path).write_text("def f(x):\n    return x\n", encoding="utf-8")
    assert check_typed_facts.checked_python_paths(
        repo, ["vendored/mirror.py", "generated.py", "lib.py", "notes.md"]
    ) == (Path("lib.py"),)


def test_the_hook_reports_the_edited_files_new_findings(repo: Path) -> None:
    (repo / "lib.py").write_text(
        OLD + "\n\ndef new(value):\n    pass\n", encoding="utf-8"
    )
    event = {"tool_name": "Edit", "tool_input": {"file_path": str(repo / "lib.py")}}
    context = check_typed_facts.hook_context(repo, event)
    assert context is not None
    assert "lib.py:5: ANN001" in context
    assert (
        check_typed_facts.hook_context(repo, {"tool_input": {"file_path": "x.md"}})
        is None
    )
    json.dumps({"additionalContext": context})  # serializable as hook output


def test_abi_member_names_belong_to_their_implementing_type() -> None:
    # The front-half merge reported two unrelated enumeration tables and
    # a function-local field filter as copies of generated ABI members.
    items = check_typed_facts._abi_declarations(
        """impl Event { const ALL: [Self; 0] = []; }
impl SpecialMethod { pub const ALL: [Self; 0] = []; }
impl AnextDefaultPayload {
    fn select() { const FIELDS: [&str; 0] = []; }
    pub const FIELDS: [usize; 0] = [];
}
impl crate::ExceptionLayoutKind { const ALL: [Self; 0] = []; }
impl<T> TrackedVecBox<T> { const VECTOR_OFFSET: usize = 0; }
"""
    )
    generated = {
        ("ExceptionLayoutKind", "ALL"),
        ("AnextDefaultPayload", "FIELDS"),
        ("TrackedVecBox", "VECTOR_OFFSET"),
    }
    assert {line for line, keys in items.items() if keys & generated} == {5, 7, 8}
