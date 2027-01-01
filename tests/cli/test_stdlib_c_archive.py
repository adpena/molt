"""What the build of the standard library's C modules must refuse."""

from __future__ import annotations

import hashlib
from pathlib import Path

import pytest

from molt import stdlib_sources
from molt._stdlib_members_generated import CModule, ReleaseIndex, SourcePin
from molt.cli import stdlib_c_archive

SOURCE = "Modules/_probe.c"


@pytest.mark.parametrize(
    ("text", "imports", "refusal"),
    [
        ('PyImport_ImportModule("re");', ("re",), None),
        ('PyImport_ImportModule("re");', (), "lists the imports"),
        ("", ("re",), "lists the imports"),
        ("\nPyImport_ImportModule(name);", ("re",), r"_probe\.c:2: .* not a literal"),
    ],
)
def test_a_c_module_imports_only_what_its_row_roots(
    tmp_path: Path, text: str, imports: tuple[str, ...], refusal: str | None
) -> None:
    path = tmp_path / SOURCE
    path.parent.mkdir()
    path.write_text(text, encoding="utf-8")
    row = CModule(SOURCE, (), imports)
    if refusal is None:
        stdlib_c_archive._check_literal_imports("_probe", row, tmp_path)
        return
    with pytest.raises(ValueError, match=refusal):
        stdlib_c_archive._check_literal_imports("_probe", row, tmp_path)


def test_one_changed_byte_of_the_c_text_is_refused(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    original = b"int x;\n"
    # git hash-object --stdin over the fixture.
    pin = SourcePin(
        sha256=hashlib.sha256(original).hexdigest(),
        git_object="6d1a0d47b7f73eacb962f3711df06b21ed11f7ca",
    )
    index = ReleaseIndex(
        "3.15.2", frozenset(), {}, frozenset(), None, "0" * 40, {}
    )._replace(c_sources={SOURCE: pin})
    monkeypatch.setattr(stdlib_sources, "source_index", lambda release: index)
    monkeypatch.setattr(
        stdlib_sources, "_directory", lambda checkout, index: tmp_path.resolve()
    )
    root = stdlib_sources._c_tree(tmp_path, index).root
    path = root / SOURCE
    path.parent.mkdir(parents=True)
    path.write_bytes(original)
    assert stdlib_sources.verified_c_sources(tmp_path, "3.15.2") == root
    path.write_bytes(b"int y;\n")
    with pytest.raises(RuntimeError, match=r"pinned source changed for .*_probe\.c"):
        stdlib_sources.verified_c_sources(tmp_path, "3.15.2")
