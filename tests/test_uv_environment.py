"""One shared uv environment per key and lock (``molt.uv_environment``).

The oracle is ``tests/uv_environment_test_support.py``'s fake ``uv``.
"""

from __future__ import annotations

import hashlib
import platform
from pathlib import Path

import pytest

from molt import uv_environment
from molt.uv_environment import EnvironmentKey, UvEnvironmentError
from tests.uv_environment_test_support import fake_uv_environ, make_checkout, uv_calls


@pytest.fixture
def fake_uv(tmp_path: Path) -> tuple[dict[str, str], Path]:
    return fake_uv_environ(tmp_path)


_checkout = make_checkout
_calls = uv_calls


KEY = EnvironmentKey(platform.python_version(), ("dev",))


def test_checkouts_with_one_lock_share_one_environment_and_one_sync(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    environ, log = fake_uv
    first = _checkout(tmp_path / "first")
    second = _checkout(tmp_path / "second")

    root = uv_environment.environment(first, KEY, environ=environ)
    assert uv_environment.environment(second, KEY, environ=environ) == root
    assert len(_calls(log)) == 1
    assert uv_environment.interpreter_identity(root)["version"] == KEY.python
    assert uv_environment.selected(second, environ, KEY) == root


def test_the_sync_installs_the_key_groups_without_the_project(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    environ, log = fake_uv
    uv_environment.environment(_checkout(tmp_path / "c"), KEY, environ=environ)
    (call,) = _calls(log)
    for token in (
        '"sync"',
        '"--locked"',
        '"--no-install-project"',
        '"--no-default-groups"',
    ):
        assert token in call
    assert f'"--python", "{KEY.python}"' in call
    assert '"--group", "dev"' in call


def test_a_lock_change_selects_another_environment_and_keeps_the_old_one(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    environ, log = fake_uv
    checkout = _checkout(tmp_path / "c")
    old = uv_environment.environment(checkout, KEY, environ=environ)
    (checkout / "uv.lock").write_text("version = 2\n", encoding="utf-8")
    new = uv_environment.environment(checkout, KEY, environ=environ)
    assert new != old and new.parent == old.parent
    assert (old / uv_environment.RECORD).is_file()
    assert len(_calls(log)) == 2


@pytest.mark.parametrize(
    ("edit", "same"),
    [
        (('description = "first"', 'description = "second"'), True),
        (("line-length = 88", "line-length = 100"), True),
        (('dev = ["pytest"]', 'dev = ["pytest", "ruff"]'), False),
        (("dependencies = []", 'dependencies = ["packaging"]'), False),
        # cache-keys decide only when uv rebuilds the project, which the
        # environment never installs; other uv settings decide its contents.
        (('{ file = "pyproject.toml" }', '{ file = "setup.py" }'), True),
        (("managed = true", "managed = false"), False),
    ],
    ids=[
        "description",
        "tool-setting",
        "group",
        "dependency",
        "uv-cache-keys",
        "uv-setting",
    ],
)
def test_only_pyproject_entries_that_decide_contents_change_the_directory(
    tmp_path: Path, edit: tuple[str, str], same: bool
) -> None:
    checkout = _checkout(tmp_path / "c")
    environ = {"MOLT_EXT_ROOT": str(tmp_path / "artifacts")}
    before = uv_environment.environment_root(checkout, KEY, environ)
    text = (checkout / "pyproject.toml").read_text(encoding="utf-8")
    (checkout / "pyproject.toml").write_text(text.replace(*edit), encoding="utf-8")
    after = uv_environment.environment_root(checkout, KEY, environ)
    assert (before == after) is same


def test_a_failed_sync_publishes_no_record_and_the_next_use_syncs_again(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    environ, log = fake_uv
    checkout = _checkout(tmp_path / "c")
    with pytest.raises(UvEnvironmentError, match="uv sync failed"):
        uv_environment.environment(
            checkout, KEY, environ={**environ, "FAKE_UV_FAIL": "1"}
        )
    assert uv_environment.selected(checkout, environ, KEY) is None
    root = uv_environment.environment(checkout, KEY, environ=environ)
    assert (root / uv_environment.RECORD).is_file()
    assert len(_calls(log)) == 2


def test_an_interpreter_other_than_the_key_release_is_refused(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    environ, _log = fake_uv
    major, minor, micro = platform.python_version_tuple()
    other = EnvironmentKey(f"{major}.{minor}.{int(micro) + 1}", ("dev",))
    checkout = _checkout(tmp_path / "c")
    with pytest.raises(UvEnvironmentError, match="uv selected CPython"):
        uv_environment.environment(checkout, other, environ=environ)
    assert uv_environment.selected(checkout, environ, other) is None


def test_an_explicit_project_environment_wins_over_the_key(tmp_path: Path) -> None:
    checkout = _checkout(tmp_path / "c")
    explicit = tmp_path / "elsewhere"
    assert (
        uv_environment.selected(
            checkout, {"UV_PROJECT_ENVIRONMENT": str(explicit)}, KEY
        )
        == explicit
    )


@pytest.mark.parametrize(
    ("python", "groups"),
    [("3.12", ()), ("3.12.x", ()), ("3.12.16", ("dev", "bench")), ("3.12.16", ("A",))],
    ids=["minor", "malformed", "unsorted", "uppercase"],
)
def test_a_key_names_an_exact_release_and_sorted_group_names(
    python: str, groups: tuple[str, ...]
) -> None:
    with pytest.raises(UvEnvironmentError):
        EnvironmentKey(python, groups)


def test_an_exact_release_resolves_to_itself_without_uv(tmp_path: Path) -> None:
    assert (
        uv_environment.resolve_release("3.13.18", tmp_path, {"PATH": ""}) == "3.13.18"
    )
    with pytest.raises(UvEnvironmentError, match="release or minor"):
        uv_environment.resolve_release("latest", tmp_path, {"PATH": ""})


def test_the_installed_tree_refuses_new_files_and_a_retry_reopens_it(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    # Every worktree imports this tree: a -I child's __pycache__ or a pip
    # install must not land in it. Files keep uv's modes (they are links
    # into uv's cache); the directories refuse new entries.
    import os

    if os.geteuid() == 0:
        pytest.skip("root ignores directory write bits")
    environ, log = fake_uv
    checkout = _checkout(tmp_path / "c")
    root = uv_environment.environment(checkout, KEY, environ=environ)
    package = root / "lib" / "site-packages" / "dependency"
    with pytest.raises(PermissionError):
        (package / "__pycache__").mkdir()
    with pytest.raises(PermissionError):
        (root / "lib" / "site-packages" / "installed.py").write_text(
            "", encoding="utf-8"
        )
    # A crash after the seal and before the record: the next use reopens the
    # tree for uv, then seals it again.
    (root / uv_environment.RECORD).unlink()
    assert uv_environment.environment(checkout, KEY, environ=environ) == root
    assert len(_calls(log)) == 2
    with pytest.raises(PermissionError):
        (package / "__pycache__").mkdir()


DAY = 86400.0


def _age(path: Path, seconds: float) -> None:
    import os
    import time

    moment = time.time() - seconds
    os.utime(path, (moment, moment))


def test_a_use_refreshes_the_record_at_most_once_a_day(
    tmp_path: Path, fake_uv: tuple[dict[str, str], Path]
) -> None:
    environ, _log = fake_uv
    checkout = _checkout(tmp_path / "c")
    root = uv_environment.environment(checkout, KEY, environ=environ)
    record = root / uv_environment.RECORD
    _age(record, 2 * DAY)
    uv_environment.environment(checkout, KEY, environ=environ)
    refreshed = record.stat().st_mtime
    assert refreshed > _now() - DAY / 2
    _age(record, DAY / 2)
    before = record.stat().st_mtime
    uv_environment.environment(checkout, KEY, environ=environ)
    assert record.stat().st_mtime == before, "a fresh record is not rewritten"


def _now() -> float:
    import time

    return time.time()


def test_retirement_keeps_what_live_checkouts_use_and_retires_the_rest(
    tmp_path: Path,
) -> None:
    from molt.dx import checkout_component

    artifacts = tmp_path / "artifacts"
    shared = artifacts / "python-environments"
    idle, recent, locked = (shared / name for name in ("idle", "recent", "locked"))
    for root in (idle, recent, locked):
        root.mkdir(parents=True)
        (root / uv_environment.RECORD).write_text("{}", encoding="utf-8")
    _age(idle / uv_environment.RECORD, 31 * DAY)
    _age(locked / uv_environment.RECORD, 31 * DAY)
    # Bytecode mirrors absolute source paths: one source exists, one is gone.
    present = tmp_path / "present-src"
    present.mkdir()
    cache = shared / ".bytecode"
    live_cache = cache.joinpath(*present.parts[1:])
    gone_cache = cache.joinpath(*(tmp_path / "gone-src").parts[1:])
    for directory in (live_cache, gone_cache):
        directory.mkdir(parents=True)
        (directory / "m.cpython-312.pyc").write_bytes(b"pyc")
    # Legacy images, one directory per checkout.
    old_code, adopted, adopted_today = (
        tmp_path / name for name in ("old-code", "adopted", "adopted-today")
    )
    for checkout in (old_code, adopted, adopted_today):
        (checkout / "src" / "molt").mkdir(parents=True)
    for checkout in (adopted, adopted_today):
        (checkout / "src" / "molt" / "uv_environment.py").write_text(
            "", encoding="utf-8"
        )
    _age(adopted / "src" / "molt" / "uv_environment.py", 2 * DAY)
    legacy = artifacts / "build-environments" / "development"
    images = {
        name: legacy / component / ("a" * 64)
        for name, component in (
            ("removed", "removed-checkout-0123456789ab"),
            ("old-code", checkout_component(old_code)),
            ("adopted", checkout_component(adopted)),
            ("adopted-today", checkout_component(adopted_today)),
        )
    }
    for image in images.values():
        image.mkdir(parents=True)
    quiet = artifacts / "uv-project-envs" / "dx__py3.12__src-x"
    quiet.mkdir(parents=True)
    _age(quiet, 2 * DAY)

    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    handle = _try_acquire_file_lock(locked.with_name("locked.lock"))
    assert handle is not None
    try:
        retired = uv_environment.retire_unused(
            artifacts, checkouts=(old_code, adopted, adopted_today)
        )
    finally:
        _release_file_lock(handle)
    gone = {Path(row["path"]) for row in retired}
    assert gone == {
        idle,
        gone_cache,
        images["removed"].parent,
        images["adopted"].parent,
        quiet,
    }
    assert recent.is_dir() and locked.is_dir() and live_cache.is_dir()
    assert images["old-code"].is_dir() and images["adopted-today"].is_dir()
    assert not idle.exists() and not images["removed"].exists()


def test_with_no_live_checkout_found_no_legacy_image_retires(tmp_path: Path) -> None:
    artifacts = tmp_path / "artifacts"
    image = artifacts / "build-environments" / "development" / "x-0123456789ab" / "i"
    image.mkdir(parents=True)
    assert uv_environment.retire_unused(artifacts, checkouts=()) == []
    assert image.is_dir()


def test_doctor_requires_both_the_build_and_the_pinned_lib_bytes(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt._stdlib_members_generated import Member, ReleaseIndex, StandaloneBuild

    source = tmp_path / "Lib" / "ensurepip" / "__init__.py"
    source.parent.mkdir(parents=True)
    data = b"_PIP_VERSION = '26.2.2'"
    build = StandaloneBuild(
        "20261026", (), {"ensurepip/__init__.py": hashlib.sha256(data).hexdigest()}
    )
    member = Member("ensurepip/__init__.py", "0" * 64, (), "0" * 40)
    index = ReleaseIndex(
        "3.12.16", frozenset(), {"ensurepip": member}, frozenset(), build, "0" * 40, {}
    )
    monkeypatch.setattr(uv_environment, "_checkout_build", lambda _: (index, build))
    monkeypatch.setattr(
        uv_environment,
        "_managed_python",
        lambda *_: uv_environment._ManagedPython(tmp_path, tmp_path / "Lib"),
    )
    marker = tmp_path / "BUILD"
    marker.write_text(build.build, encoding="utf-8")
    source.write_bytes(data)
    assert "1 pinned Lib" in uv_environment.verify_pinned_python(tmp_path)
    source.write_bytes(data.replace(b"26.2.2", b"26.3"))
    with pytest.raises(UvEnvironmentError, match="pinned source changed for ensurepip"):
        uv_environment.verify_pinned_python(tmp_path)
    source.write_bytes(data)
    marker.write_text("20261110", encoding="utf-8")
    with pytest.raises(UvEnvironmentError, match="expected build 20261026"):
        uv_environment.verify_pinned_python(tmp_path)


def test_upstream_source_custody_rejects_distribution_bytes_and_links(
    tmp_path: Path,
) -> None:
    from molt._stdlib_members_generated import Member, ReleaseIndex
    from molt.stdlib_sources import verified_stdlib_sources

    original = b"x = 1\n"
    # git hash-object --stdin over the upstream fixture, independent of setup.
    member = Member(
        "x.py",
        hashlib.sha256(original).hexdigest(),
        (),
        "7d4290a117a4ddcc11daae7ea675841033830c8f",
    )
    index = ReleaseIndex(
        "3.12.16", frozenset(), {"x": member}, frozenset(), None, "0" * 40, {}
    )
    lib = tmp_path / "Lib"
    lib.mkdir()
    source = lib / member.relative
    source.write_bytes(original)
    assert list(verified_stdlib_sources(index, lib)) == [source]
    for invalid in (
        member._replace(sha256="0" * 64),
        member._replace(git_object="0" * 40),
    ):
        with pytest.raises(ValueError, match="pinned source changed"):
            list(verified_stdlib_sources(index._replace(upstream={"x": invalid}), lib))
    source.write_bytes(b"x = 2\n")
    with pytest.raises(ValueError, match="pinned source changed"):
        list(verified_stdlib_sources(index, lib))
    external = tmp_path / "distributed.py"
    external.write_bytes(original)
    source.unlink()
    source.symlink_to(external)
    with pytest.raises(ValueError, match="invalid pinned CPython source"):
        list(verified_stdlib_sources(index, lib))
