"""What the build of the standard library's C modules must refuse."""

from __future__ import annotations

import hashlib
from pathlib import Path
from types import SimpleNamespace

import pytest

from molt import stdlib_sources
from molt._stdlib_members_generated import CModule, ReleaseIndex, SourcePin
from molt.cli import build_toolchain, stdlib_c_archive
from molt.cli.build_toolchain import _c_modules
from molt.native_target import resolve_native_target_spec
from molt.target_python import TargetPythonVersion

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


@pytest.mark.parametrize("triple", ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin"])
def test_a_receipt_of_an_unproven_cell_has_no_archive(triple: str) -> None:
    """The Rust compiler has no list of cells. It links what the receipt has."""
    row = _c_modules(
        TargetPythonVersion(3, 15, 2),
        resolve_native_target_spec(triple),
        codegen_backend="llvm",
        cargo_profile="dev",
        cargo_timeout=None,
        published={},
    )
    assert row is None


def test_a_receipt_has_no_archive_that_changed_after_its_build(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    path = tmp_path / "c.a"
    path.write_bytes(b"another build")
    built = SimpleNamespace(
        path=str(path), sha256=hashlib.sha256(b"this build").hexdigest()
    )
    monkeypatch.setattr(
        build_toolchain,
        "ensure_stdlib_c_archive",
        lambda *args, **kwargs: SimpleNamespace(
            requirements=SimpleNamespace(inputs=(built,))
        ),
    )
    with pytest.raises(RuntimeError, match="changed during the step"):
        _c_modules(
            TargetPythonVersion(3, 15, 2),
            resolve_native_target_spec("aarch64-unknown-linux-gnu"),
            codegen_backend="llvm",
            cargo_profile="dev",
            cargo_timeout=None,
            published={},
        )
