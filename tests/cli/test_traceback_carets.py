"""End-to-end regression tests for traceback caret annotation pipeline.

Each test compiles a Python snippet with ``python3 -m molt build --target native``,
runs the resulting binary, captures stderr, and verifies that the caret annotation
line (the line consisting solely of ``^``, ``~``, and whitespace) matches CPython's
output exactly.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
import json
from pathlib import Path

import pytest

from molt.cargo_execution_policy import default_nested_process_timeout_seconds
from tests.cli.process_guard import run_cli_test_process


ROOT = Path(__file__).resolve().parents[2]
# Every program of this file links one runtime product. A program with an import
# carries the import machinery, whose closure (`zipimport`, `zlib`) needs
# features that the smallest tier lacks. `auto` would choose a second product
# for it, and that product would build cold inside the bound of a later build.
_STDLIB_PROFILE = "full"
# Later builds reuse the runtime and backend the first build made current.
_TOOLCHAIN_BUILT = False
_BUILD_TIMEOUT_SECONDS = 120

# ---------------------------------------------------------------------------
# Helpers (mirrors test_cli_smoke.py conventions)
# ---------------------------------------------------------------------------


def _base_env() -> dict[str, str]:
    env = os.environ.copy()
    env["PYTHONPATH"] = str(ROOT / "src")
    env["MOLT_BACKEND_DAEMON"] = "0"
    return env


# Caret line: a line that, after stripping, consists entirely of ^, ~, and spaces.
_CARET_RE = re.compile(r"^[\s\^~]+$")


def _resolve_macos_tmp(p: str) -> str:
    """Resolve /private/tmp vs /tmp symlink difference on macOS."""
    return str(Path(p).resolve())


def _extract_caret_line(stderr: str) -> str | None:
    """Return the first caret annotation line from traceback stderr output.

    The caret line is the line immediately following a source-code line in a
    Python traceback.  It contains only ``^``, ``~``, and whitespace.
    """
    for line in stderr.splitlines():
        if _CARET_RE.match(line) and ("^" in line or "~" in line):
            return line
    return None


def _extract_caret_pattern(stderr: str) -> str | None:
    """Return the stripped caret pattern (e.g. ``~~^~~``) from stderr."""
    caret_line = _extract_caret_line(stderr)
    if caret_line is None:
        return None
    return caret_line.strip()


def _compile(source: str | bytes, directory: Path, *options: str) -> tuple[Path, str]:
    """Compile *source* with molt; return its source file and its binary.

    Fails the test if the build fails. The build uses the shared build cache:
    these tests check what the binary prints, not rebuilds.
    """
    global _TOOLCHAIN_BUILT

    tmpdir = _resolve_macos_tmp(str(directory))
    src_file = os.path.join(tmpdir, "test_input.py")
    out_dir = os.path.join(tmpdir, "out")

    Path(src_file).write_bytes(source.encode() if isinstance(source, str) else source)

    # Build
    build_result = run_cli_test_process(
        [
            sys.executable,
            "-m",
            "molt",
            "build",
            "--target",
            "native",
            "--stdlib-profile",
            _STDLIB_PROFILE,
            "--output",
            out_dir,
            src_file,
            "--json",
            *options,
        ],
        capture_output=True,
        text=True,
        # The first build in this process may build the runtime and the
        # backend from source; the rest must finish within the bound.
        timeout=(
            _BUILD_TIMEOUT_SECONDS
            if _TOOLCHAIN_BUILT
            else default_nested_process_timeout_seconds("build")
        ),
        cwd=ROOT,
        env=_base_env(),
    )

    if build_result.returncode != 0:
        pytest.fail(
            f"molt build failed (exit {build_result.returncode}): "
            f"{build_result.stderr[-2000:]}"
        )
    _TOOLCHAIN_BUILT = True

    try:
        payload = json.loads(build_result.stdout)
    except json.JSONDecodeError:
        payload = {}

    binary = (
        payload.get("data", {}).get("consumer_output")
        or payload.get("data", {}).get("output")
        or out_dir
    )
    binary = str(binary)
    if not os.path.isfile(binary):
        for ext in ("", ".exe"):
            candidate = binary + ext
            if os.path.isfile(candidate):
                binary = candidate
                break
        else:
            pytest.fail(
                f"Compiled binary not found at {binary}. "
                f"Build stdout: {build_result.stdout}\n"
                f"Build stderr: {build_result.stderr}"
            )

    return Path(src_file), binary


def _run(binary: str, *arguments: str) -> subprocess.CompletedProcess[str]:
    # The first launch of a new image: macOS holds its exec until the
    # Gatekeeper assessment ends, which took the whole former 30 s bound under
    # a loaded suite (HF-304). The first launch shares the build's budget
    # (docs/spec/areas/testing/0007-testing.md).
    return run_cli_test_process(
        [binary, *arguments],
        capture_output=True,
        text=True,
        timeout=_BUILD_TIMEOUT_SECONDS,
        env=_base_env(),
    )


def _compile_and_run(source: str) -> subprocess.CompletedProcess[str]:
    """Compile *source* with molt and run the resulting binary."""
    with tempfile.TemporaryDirectory() as directory:
        return _run(_compile(source, Path(directory))[1])


# ---------------------------------------------------------------------------
# Test cases
# ---------------------------------------------------------------------------


@pytest.mark.long_pole
class TestTracebackCarets:
    """Verify that traceback caret annotations match CPython output."""

    def test_binary_op_zero_division(self) -> None:
        """ZeroDivisionError from ``1 / 0`` should produce ``~~^~~`` carets."""
        result = _compile_and_run(
            'import atexit\natexit.register(print, "atexit-fired")\na = 1 / 0\n'
        )

        assert result.returncode == 1, result.stderr
        assert result.stdout == "atexit-fired\n"
        assert "ZeroDivisionError" in result.stderr, (
            f"Expected ZeroDivisionError in stderr, got: {result.stderr}"
        )
        assert (
            "runtime thread exit crossed an attached PyThreadState" not in result.stderr
        )
        assert "panicked at" not in result.stderr

        pattern = _extract_caret_pattern(result.stderr)
        assert pattern is not None, (
            f"No caret annotation line found in stderr:\n{result.stderr}"
        )
        assert pattern == "~~^~~", (
            f"Expected caret pattern '~~^~~', got '{pattern}'\n"
            f"Full stderr:\n{result.stderr}"
        )

    def test_system_exit_bigint_overflow_uses_cpython_status_boundary(self) -> None:
        result = _compile_and_run("raise SystemExit(2 ** 100)\n")

        assert result.returncode == (0xFFFFFFFF if os.name == "nt" else 255)
        assert result.stdout == ""
        assert result.stderr == ""

    def test_system_exit_empty_string_preserves_presentation_newline(self) -> None:
        result = _compile_and_run("raise SystemExit('')\n")

        assert result.returncode == 1
        assert result.stdout == ""
        assert result.stderr == "\n"

    def test_attribute_error(self) -> None:
        """AttributeError from ``None.upper()`` should produce ``^^^^^^^`` carets."""
        source = "x = None\ny = x.upper()\n"
        result = _compile_and_run(source)

        assert result.returncode != 0, "Expected non-zero exit for AttributeError"
        assert "AttributeError" in result.stderr, (
            f"Expected AttributeError in stderr, got: {result.stderr}"
        )

        pattern = _extract_caret_pattern(result.stderr)
        assert pattern is not None, (
            f"No caret annotation line found in stderr:\n{result.stderr}"
        )
        assert pattern == "^^^^^^^", (
            f"Expected caret pattern '^^^^^^^', got '{pattern}'\n"
            f"Full stderr:\n{result.stderr}"
        )

    def test_type_error_addition(self) -> None:
        """TypeError from ``\"hello\" + 42`` should produce ``~~~~~~~~^~~~`` carets."""
        source = 'x = "hello" + 42\n'
        result = _compile_and_run(source)

        assert result.returncode != 0, "Expected non-zero exit for TypeError"
        assert "TypeError" in result.stderr, (
            f"Expected TypeError in stderr, got: {result.stderr}"
        )

        pattern = _extract_caret_pattern(result.stderr)
        assert pattern is not None, (
            f"No caret annotation line found in stderr:\n{result.stderr}"
        )
        assert pattern == "~~~~~~~~^~~~", (
            f"Expected caret pattern '~~~~~~~~^~~~', got '{pattern}'\n"
            f"Full stderr:\n{result.stderr}"
        )

    def test_name_error(self) -> None:
        """NameError from ``print(undefined_var)`` should produce ``^^^^^^^^^^^^^`` carets."""
        source = "print(undefined_var)\n"
        result = _compile_and_run(source)

        assert result.returncode != 0, "Expected non-zero exit for NameError"
        assert "NameError" in result.stderr, (
            f"Expected NameError in stderr, got: {result.stderr}"
        )

        pattern = _extract_caret_pattern(result.stderr)
        assert pattern is not None, (
            f"No caret annotation line found in stderr:\n{result.stderr}"
        )
        assert pattern == "^^^^^^^^^^^^^", (
            f"Expected caret pattern '^^^^^^^^^^^^^', got '{pattern}'\n"
            f"Full stderr:\n{result.stderr}"
        )


def _notice(source: Path) -> str:
    return f"molt: {source} is not the file that this program was built from\n"


@pytest.mark.long_pole
class TestChangedProgramFile:
    """What the runtime prints when a program file is not the one of the build."""

    def test_lines_are_those_of_the_file_and_one_notice_stands_in_front(
        self, tmp_path: Path
    ) -> None:
        source, binary = _compile(
            "flag = True\nprint(~flag)\nvalue = 1 / 0\n",
            tmp_path,
            "--capabilities",
            "fs.read",
        )
        times = source.stat()

        source.write_text(
            'flag = True\nprint(~flag, "later")\nvalue = 22 / 0\n', encoding="utf-8"
        )
        longer = _run(binary)
        # Equal size and the old time: only the bytes tell the difference.
        source.write_text(
            "flag = True\nwrite(~flag)\nother = 2 / 0\n", encoding="utf-8"
        )
        os.utime(source, ns=(times.st_atime_ns, times.st_mtime_ns))
        assert source.stat().st_size == times.st_size
        equal = _run(binary)
        source.unlink()
        absent = _run(binary)

        for result, warned, failed in (
            (longer, 'print(~flag, "later")', "value = 22 / 0"),
            (equal, "write(~flag)", "other = 2 / 0"),
        ):
            assert result.returncode == 1
            assert result.stderr.startswith(
                f"{_notice(source)}{source}:2: DeprecationWarning: "
            ), result.stderr
            assert result.stderr.count("is not the file that") == 1, result.stderr
            assert f"\n  {warned}\n" in result.stderr
            assert f"line 3, in <module>\n    {failed}\n" in result.stderr
        assert absent.stderr.startswith(f"{source}:2: DeprecationWarning: ")
        assert "is not the file that" not in absent.stderr
        assert (
            f'File "{source}", line 3, in <module>\nZeroDivisionError' in absent.stderr
        )

    def test_the_notice_goes_where_the_traceback_goes(self, tmp_path: Path) -> None:
        source, binary = _compile(
            "import atexit, io, sys\n"
            'if "memory" in sys.argv:\n'
            "    held = sys.stderr = io.StringIO()\n"
            "    atexit.register(lambda: print(held.getvalue()))\n"
            "else:\n"
            '    sys.stderr.write("partial")\n'
            "value = 1 / 0\n",
            tmp_path,
            "--capabilities",
            "fs.read",
        )
        source.write_bytes(source.read_bytes() + b"# edited\n")
        expected = f"{_notice(source)}Traceback (most recent call last):\n"

        partial = _run(binary)
        assert partial.stderr.startswith("partial" + expected), partial.stderr
        memory = _run(binary, "memory")
        assert memory.stdout.startswith(expected), memory.stdout
        assert memory.stderr == ""

    def test_a_line_without_the_grant_needs_the_bytes_of_the_build(
        self, tmp_path: Path
    ) -> None:
        text = "value = 1 / 0\n"
        source, binary = _compile(text, tmp_path)
        same = _run(binary)
        assert same.stderr.startswith("Traceback"), same.stderr
        assert "\n    value = 1 / 0\n" in same.stderr
        source.write_text("other = 2 / 0\n", encoding="utf-8")
        changed = _run(binary)
        assert changed.stderr.startswith(f"{_notice(source)}Traceback"), changed.stderr
        assert "2 / 0" not in changed.stderr

        policy = tmp_path / "capabilities.json"
        policy.write_text(
            json.dumps(
                {
                    "manifest": {"version": "2.0"},
                    "capabilities": {"deny": ["fs.read"]},
                }
            ),
            encoding="utf-8",
        )
        denied = tmp_path / "denied"
        denied.mkdir()
        _, binary = _compile(text, denied, "--capability-manifest", str(policy))
        result = _run(binary)
        assert "ZeroDivisionError" in result.stderr
        assert "1 / 0" not in result.stderr

    def test_line_ends_and_the_file_encoding_are_those_of_cpython(
        self, tmp_path: Path
    ) -> None:
        # A form feed ends no line and a lone CR ends one. No tracked file can
        # hold these bytes: the tree is UTF-8 text with LF ends.
        source, binary = _compile(
            b"# coding: latin-1\r"
            b"text = 'a\x0cb'  # \x0c one line\n"
            b"def fail():\r"
            b"    raise ValueError(text)  # caf\xe9\r\n"
            b"fail()\n",
            tmp_path,
            "--python-version",
            f"{sys.version_info.major}.{sys.version_info.minor}",
        )
        expected = _run(sys.executable, str(source))
        assert "line 4, in fail" in expected.stderr, expected.stderr
        assert "caf\u00e9" in expected.stderr, expected.stderr
        assert _run(binary).stderr == expected.stderr

    @pytest.mark.parametrize(
        ("source", "line"),
        [
            # Molt has no engine for this codec (HF-1542): the build knows that
            # the text is the bytes.
            (b"# coding: shift_jis\nvalue = 1 / 0\n", "value = 1 / 0"),
            # The source decoder has no table for this one; the program has it.
            (
                b"# coding: utf-7\nimport encodings.utf_7\nvalue = 1 / 0  # +AOk-\n",
                "value = 1 / 0  # \u00e9",
            ),
        ],
        ids=["the_build_read_the_bytes", "the_codec_registry"],
    )
    def test_a_codec_outside_the_source_decoder_shows_the_line_of_cpython(
        self, tmp_path: Path, source: bytes, line: str
    ) -> None:
        path, binary = _compile(
            source,
            tmp_path,
            "--python-version",
            f"{sys.version_info.major}.{sys.version_info.minor}",
        )
        expected = _run(sys.executable, str(path))
        assert f"\n    {line}\n" in expected.stderr, expected.stderr
        assert _run(binary).stderr == expected.stderr
