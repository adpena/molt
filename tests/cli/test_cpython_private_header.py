from __future__ import annotations

from pathlib import Path

import pytest

from molt.cpython_private_header import PrivateHeaderError, write_private_headers

_FINAL = """#define PY_RELEASE_LEVEL_FINAL 0xF
#define PY_MAJOR_VERSION 3
#define PY_MINOR_VERSION {minor}
#define PY_RELEASE_LEVEL {level}
"""


@pytest.mark.parametrize(
    "patchlevel,failure",
    [
        (_FINAL.format(minor=12, level="PY_RELEASE_LEVEL_FINAL"), PrivateHeaderError),
        (
            _FINAL.format(minor=12, level="PY_RELEASE_LEVEL_FINAL")
            + "/*\n#define PY_MINOR_VERSION 15\n*/\n",
            PrivateHeaderError,
        ),
        (
            _FINAL.format(minor=12, level="PY_RELEASE_LEVEL_FINAL")
            + "#define PY_MINOR_VERSION 15\n",
            PrivateHeaderError,
        ),
        (_FINAL.format(minor=15, level="PY_RELEASE_LEVEL_BETA"), PrivateHeaderError),
        (None, FileNotFoundError),
    ],
    ids=["other-minor", "commented", "second-definition", "prerelease", "no-file"],
)
def test_private_entries_refuse_headers_of_another_version(
    tmp_path: Path, patchlevel: str | None, failure: type[Exception]
) -> None:
    include = tmp_path / "Include"
    include.mkdir()
    (include / "Python.h").write_text("", encoding="utf-8")
    if patchlevel is not None:
        (include / "patchlevel.h").write_text(patchlevel, encoding="utf-8")
    out = tmp_path / "out"
    with pytest.raises(failure):
        write_private_headers(out, include=include, sources=(), sdk_headers=())
    assert not out.exists()


def test_a_layout_that_the_sdk_does_not_declare_stays_with_the_bridge(
    tmp_path: Path,
) -> None:
    include = tmp_path / "Include"
    (include / "internal").mkdir(parents=True)
    (include / "internal/pycore_global_strings.h").touch()
    (include / "patchlevel.h").write_text(
        _FINAL.format(minor=15, level="PY_RELEASE_LEVEL_FINAL"), encoding="utf-8"
    )
    (include / "Python.h").write_text(
        "typedef struct {\n    PyObject_HEAD\n    void *state;\n} PyThing;\n"
        "static inline void *_PyThing_State(PyObject *o) {\n"
        "    return ((PyThing *)o)->state;\n}\n"
        "typedef struct { int size; } _PyPlain;\n"
        "static inline int _PyPlain_Size(_PyPlain *p) { return p->size; }\n",
        encoding="utf-8",
    )
    source = tmp_path / "thing.c"
    source.write_text(
        "void *f(PyObject *o, PyThing *t) { return _PyThing_State(o); }\n"
        "int g(_PyPlain *p) { return _PyPlain_Size(p); }\n",
        encoding="utf-8",
    )
    out = tmp_path / "out"
    write_private_headers(out, include=include, sources=(source,), sdk_headers=())
    text = (out / "_molt_private.h").read_text(encoding="utf-8")
    assert "extern void *_PyThing_State(PyObject *o);" in text
    assert "->state" not in text and "PyObject_HEAD" not in text
    assert "typedef struct _molt_opaque_PyThing PyThing;" in text
    assert "return p->size;" in text
