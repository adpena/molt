"""Atomic frontend record replacement and removal of superseded v1 files."""

from __future__ import annotations

import json
import os
from contextlib import closing
from pathlib import Path

import pytest

from molt import cache_eviction, default_paths
from molt.cli import source_record_store as records
from molt.cli.cache_fingerprints import _source_tree_fingerprint_transaction


@pytest.mark.parametrize("kind", ["intrinsic-facts", "module-lowering"])
@pytest.mark.parametrize("previous", [None, "current", "retired"])
@pytest.mark.parametrize(
    "generation,limit,hit",
    [
        ("retired", None, False),
        ("current", 2, False),
        ("current", 3, True),
        ("current", None, True),
    ],
)
def test_frontend_publication_shadows_only_its_own_address(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
    kind: records.RecordKind,
    previous: str | None,
    generation: str,
    limit: int | None,
    hit: bool,
) -> None:
    """Read the publisher and a long-lived peer across the commit boundary."""
    monkeypatch.setattr(records, "_default_molt_cache", lambda: tmp_path)
    key, neighbor = "a" * 64, "a" * 63 + "b"

    def read(store: records.SourceRecordStore, address: str = key) -> bytes | None:
        row = store.get(kind, address, generation=generation, max_bytes=limit)
        return None if row is None else row.payload

    with closing(records.SourceRecordStore(tmp_path)) as peer:
        assert peer.put(kind, neighbor, b"s", generation=generation)
        if previous is not None:
            assert peer.put(kind, key, b"v1", generation=previous)
        before = b"v1" if previous == generation else None
        after = b"new" if hit else None
        assert read(peer) == before
        with _source_tree_fingerprint_transaction():
            writer = records.shared_source_records()
            assert writer.put(kind, key, b"new", generation="current")
            assert read(writer) == after
            assert read(peer) == before
            assert read(writer, neighbor) == b"s"
        assert read(peer) == after
        assert read(peer, neighbor) == b"s"
        # A miss above must not be the consequence of a failed write.
        committed = peer.get(kind, key, generation="current", max_bytes=None)
        assert committed is not None and committed.payload == b"new"


def test_cache_eviction_sees_each_blob_and_index_file(tmp_path: Path) -> None:
    cache = tmp_path / "artifact" / ".molt_cache"
    cache.mkdir(parents=True)
    hot = tmp_path / "hot"
    hot.mkdir()
    (cache.parent / default_paths.HOT_STATE_RECORD).write_text(
        json.dumps(
            {
                "schema": default_paths.HOT_STATE_SCHEMA,
                "root": str(hot),
                "budget_bytes": 1 << 20,
            }
        ),
        encoding="utf-8",
    )
    digest = "a" * 64
    expected: set[Path] = set()
    retained: set[Path] = set()
    for root in (cache, hot / cache.name):
        layout = root / "frontend_records" / "v1"
        shard = layout / "blobs" / "aa"
        index = layout / "index"
        expected.update(
            (shard / digest, index / f"{digest}.idx", index / f"{digest}.idx2")
        )
        retained.update(
            (
                shard / ("b" * 64),
                shard / f"{digest}.stage",
                index / f"{digest}.idx3",
                index / f"{digest}.idx.stage",
                index / "unknown.idx",
                layout.parent / "v2" / "index" / f"{digest}.idx",
            )
        )
    for path in expected | retained:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"record")
    assert {entry.path for entry in cache_eviction._collect_entries(cache)} == expected
    cache_eviction._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
    assert all(not path.exists() for path in expected)
    assert all(path.read_bytes() == b"record" for path in retained)


@pytest.mark.skipif(os.name == "nt", reason="symlink creation needs privileges")
@pytest.mark.parametrize("component", ["frontend_records", "v1", "index", "leaf"])
def test_eviction_ignores_linked_legacy_records(tmp_path: Path, component: str) -> None:
    cache = tmp_path / "cache"
    leaf = cache / "frontend_records" / "v1" / "index" / ("a" * 64 + ".idx")
    leaf.parent.mkdir(parents=True)
    leaf.write_bytes(b"foreign")
    link = (
        leaf
        if component == "leaf"
        else next(parent for parent in leaf.parents if parent.name == component)
    )
    target = link.rename(tmp_path / "foreign")
    link.symlink_to(target, target_is_directory=target.is_dir())
    cache_eviction._prune(cache, max_bytes=0, max_age_days=None, dry_run=False)
    assert link.is_symlink() and leaf.read_bytes() == b"foreign"
