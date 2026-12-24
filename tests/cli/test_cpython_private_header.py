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
