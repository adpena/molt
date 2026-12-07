"""The artifact index (HF-1047, storage_authority.md).

Every fixture lives under ``tmp_path``: no test reads or deletes a real root.
"""

from __future__ import annotations

import subprocess
import sys
import textwrap
import time
from pathlib import Path

import pytest

from molt import artifact_index as ai

MIB = 1 << 20


def _target(
    root: Path, *parts: str, size: int = MIB, marker: str = "CACHEDIR.TAG"
) -> Path:
    target = root.joinpath("target", *parts)
    (target / "debug").mkdir(parents=True)
    (target / marker).write_text(
        "Signature: 8a477f597d28d172789f06886806bc55\n", encoding="utf-8"
    )
    (target / "debug" / "blob").write_bytes(b"\0" * size)
    return target


def _record(
    target: Path, root: Path, *, lease: Path | None, used_at: float
) -> ai.ArtifactRecord:
    record = ai.record_artifact(target, root=root, lease=lease, used_at=used_at)
    assert record is not None
    return record


def test_record_publish_is_exclusive_and_keeps_the_first_record(tmp_path: Path) -> None:
    from molt.exact_json import write_exact

    root = tmp_path / "root"
    target = _target(root, "checkouts", "one")
    first = _record(target, root, lease=tmp_path / "a", used_at=1000.0)
    second = _record(target, root, lease=tmp_path / "b", used_at=2000.0)
    assert second == first and second.lease == tmp_path / "a"
    assert ai._last_use(first) == 1000.0
    assert ai.recorded_lease(target, root) == tmp_path / "a"
    index = ai.index_for(root)
    assert index is not None
    record_file = index.record_path(first.key)
    assert record_file.is_relative_to(root / "target" / ai.INDEX_DIRNAME)
    assert ai.read_records(index) == (first,)
    with pytest.raises(FileExistsError):
        write_exact(record_file, {}, exclusive=True)


def test_a_record_names_its_target_relative_to_the_anchor(tmp_path: Path) -> None:
    root = tmp_path / "root"
    target = _target(root, "checkouts", "moved")
    record = _record(target, root, lease=None, used_at=1.0)
    assert record.relative.as_posix() == "target/checkouts/moved"
    assert (
        ai.record_artifact(tmp_path / "elsewhere", root=root, lease=None, used_at=1.0)
        is None
    )
    index = ai.index_for(root)
    assert index is not None
    tampered = index.record_path(record.key)
    tampered.write_text(
        '{"schema":"molt.artifact-record.v1","kind":"cargo-target",'
        '"path":"../escape","lease":null}',
        encoding="utf-8",
    )
    assert ai.read_records(index) == ()


def test_cargo_targets_finds_records_and_cargo_markers_never_names(
    tmp_path: Path,
) -> None:
    root = tmp_path / "root"
    managed = _target(root, "checkouts", "lane-one")
    hand_named = _target(root, "my-target", marker=".rustc_info.json")
    (root / "target" / "lane-not-a-target" / "debug").mkdir(parents=True)
    recorded = _target(root, "checkouts", "recorded")
    _record(recorded, root, lease=None, used_at=1.0)
    (recorded / "CACHEDIR.TAG").unlink()
    found = set(ai.cargo_targets(root))
    assert found == {managed, hand_named, recorded}
    assert ai.is_cargo_target(recorded, root)
    assert not ai.is_cargo_target(root / "target" / "lane-not-a-target", root)


def test_index_is_inside_its_root_and_absent_in_a_checkout(tmp_path: Path) -> None:
    root = tmp_path / "root"
    root.mkdir()
    index = ai.index_for(root)
    assert index is not None and index.anchor == root.resolve()
    (tmp_path / "checkout" / ".git").mkdir(parents=True)
    assert ai.index_for(tmp_path / "checkout") is None
    assert ai.indexed_target(
        root / "target" / "checkouts" / "a" / "sessions" / "s"
    ) == (
        root / "target" / "checkouts" / "a",
        root,
    )
    assert ai.indexed_target(root / "target" / "checkouts") is None


def _exclusive_free(record: ai.ArtifactRecord) -> bool:
    from molt.file_locks import _release_file_lock, _try_acquire_file_lock

    handle = _try_acquire_file_lock(record.index.lock_path(record.key))
    if handle is None:
        return False
    _release_file_lock(handle)
    return True


def test_a_use_holds_the_record_and_touches_last_use(tmp_path: Path) -> None:
    root = tmp_path / "root"
    target = _target(root, "checkouts", "used")
    record = _record(target, root, lease=None, used_at=1000.0)
    session = target / "sessions" / "s1"
    with ai.artifact_use((session,)):
        assert not _exclusive_free(record)
        assert ai._last_use(record) > 1000.0
        ai.touch_artifact(target, root=root, at=2000.0)
    assert _exclusive_free(record)
    assert ai._last_use(record) > 2000.0


_HOLDER = textwrap.dedent(
    """
    import sys
    from pathlib import Path
    from molt.artifact_index import hold_artifact_use
    hold_artifact_use(Path(sys.argv[1]), lease=Path(sys.argv[2]))
    print("held", flush=True)
    sys.stdin.read()
    """
)


def test_a_launch_holds_its_target_until_exit_and_records_its_lease(
    tmp_path: Path,
) -> None:
    from tests.process_guard_common import start_owned_test_process

    root = tmp_path / "root"
    target = _target(root, "checkouts", "held")
    lease = tmp_path / "checkout"
    with start_owned_test_process(
        [sys.executable, "-c", _HOLDER, str(target), str(lease)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as child:
        try:
            assert child.stdout is not None and child.stdout.readline() == "held\n"
            index = ai.index_for(root)
            assert index is not None
            (record,) = ai.read_records(index)
            assert record.lease == lease and not _exclusive_free(record)
            ai.touch_artifact(target, root=root, at=time.time() - 9 * 86400)
        finally:
            child.communicate("")
    assert _exclusive_free(record)
    assert time.time() - ai._last_use(record) < 600  # Touched at exit.


def test_a_checkout_stamp_records_its_target_leased_to_the_checkout(
    tmp_path: Path,
) -> None:
    from molt.checkout_state import record_checkout_target_use
    from molt.dx import checkout_component

    root = tmp_path / "root"
    checkout = tmp_path / "checkout"
    checkout.mkdir()
    own = _target(root, "checkouts", checkout_component(checkout))
    other = _target(root, "hand-named")
    record_checkout_target_use(own / "sessions" / "s1", checkout=checkout)
    record_checkout_target_use(other, checkout=checkout)
    index = ai.index_for(root)
    assert index is not None
    leases = {r.path: r.lease for r in ai.read_records(index)}
    assert leases == {own: checkout.resolve(), other: None}
