from __future__ import annotations

from collections import Counter
import hashlib
import json
import os
from pathlib import Path
from typing import Never

import pytest

from molt.cli import cache_fingerprints as fingerprints
from molt.cli import compiler_metadata
from molt.cli import python_source_closure as graph
from molt.cli.module_source import PythonSourceSnapshot
from molt.cli.python_import_resolution import LocalPythonModuleResolver
from tests.process_guard_common import current_thread_only


pytestmark = pytest.mark.usefixtures("isolated_molt_cache", "host_syntax_facts")


def _write(path: Path, text: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    return path.resolve()


def test_receipt_uses_captured_python_and_manifest_bytes(tmp_path, monkeypatch):
    seed = _write(tmp_path / "entry.py", "VALUE = 1\n")
    manifest = _write(
        tmp_path / graph._DYNAMIC_IMPORT_MANIFEST,
        "schema_version = 1\nsource = []\n",
    )
    original = {seed: seed.read_bytes(), manifest: manifest.read_bytes()}
    capture = PythonSourceSnapshot.capture
    loads = graph.tomllib.loads

    def capture_then_edit(path):
        snapshot = capture(path)
        path.write_text("VALUE = 2\n", encoding="utf-8")
        return snapshot

    def parse_then_edit(text):
        payload = loads(text)
        manifest.write_text("not valid toml !!!", encoding="utf-8")
        return payload

    monkeypatch.setattr(PythonSourceSnapshot, "capture", capture_then_edit)
    monkeypatch.setattr(graph.tomllib, "loads", parse_then_edit)
    receipt = graph.local_python_import_closure(tmp_path, (seed,))
    expected = hashlib.sha256(b"molt.local-python-source-closure.v2\0\0")
    for path in sorted(original):
        expected.update(path.relative_to(tmp_path).as_posix().encode())
        expected.update(b"\0")
        expected.update(hashlib.sha256(original[path]).digest())
    assert receipt.content_digest == expected.hexdigest()
    assert dict(receipt.source_sha256) == {
        path: hashlib.sha256(content).hexdigest() for path, content in original.items()
    }
    assert receipt.source_bytes == sum(map(len, original.values()))
    with pytest.raises(TypeError):
        receipt.source_sha256[seed] = "changed"


def test_unchanged_request_cache_is_not_republished(tmp_path, monkeypatch):
    seed = _write(tmp_path / "entry.py", "import helper\n")
    helper = _write(tmp_path / "helper.py", "VALUE = 1\n")
    publications = []
    write = graph._atomic_write_text

    def record(path, text, *, durability):
        assert durability is graph.PublicationDurability.RECONSTRUCTIBLE
        publications.append(path)
        write(path, text, durability=durability)

    monkeypatch.setattr(graph, "_atomic_write_text", record)
    first = graph.local_python_import_closure(tmp_path, (seed,))
    assert graph.local_python_import_closure(tmp_path, (seed,)) == first
    assert len(publications) == 1
    helper.write_text("VALUE = 2\n", encoding="utf-8")
    assert graph.local_python_import_closure(tmp_path, (seed,)) != first
    assert len(publications) == 2
    helper.unlink()
    graph.local_python_import_closure(tmp_path, (seed,))
    assert len(publications) == 3
    payload = json.loads(
        (graph.python_source_closure_cache_path(tmp_path)).read_text(encoding="utf-8")
    )
    assert set(payload["entries"]) == {"entry.py"}


def test_resolved_query_replays_only_while_source_and_import_facts_match(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    seed = _write(tmp_path / "src/entry.py", "import helper\nimport late\n")
    helper = _write(tmp_path / "src/helper.py", "VALUE = 1\n")
    _write(
        tmp_path / graph._DYNAMIC_IMPORT_MANIFEST,
        'schema_version = 1\nsearch_roots = ["src"]\n'
        'source_roots = ["src"]\nsource = []\n',
    )

    def closure() -> graph.LocalPythonSourceClosure:
        return graph.local_python_import_closure(
            tmp_path, (seed,), reuse_resolved_queries=True
        )

    before = closure()
    with monkeypatch.context() as patch:

        def unexpected_analysis(
            _resolver: LocalPythonModuleResolver, _source: Path
        ) -> Never:
            pytest.fail("a current resolved query must bypass source analysis")

        patch.setattr(LocalPythonModuleResolver, "capture_source", unexpected_analysis)
        assert closure() == before
    original = helper.stat()
    helper.write_text("VALUE = 2\n", encoding="utf-8")
    os.utime(helper, ns=(original.st_atime_ns, original.st_mtime_ns))
    after_edit = closure()
    assert after_edit.content_digest != before.content_digest
    late = _write(tmp_path / "src/late.py", "VALUE = 3\n")
    after_import = closure()
    assert after_import.content_digest != after_edit.content_digest
    assert late in after_import.paths


def test_cache_keys_do_not_resolve_or_grant_source_authority(tmp_path, monkeypatch):
    source = _write(tmp_path / "source.py", "VALUE = 1\n")
    cache = graph.python_source_closure_cache_path(tmp_path)
    _write(
        cache,
        json.dumps(
            {
                "schema_version": graph._GRAPH_CACHE_SCHEMA_VERSION,
                "entries": {
                    "source.py": [],
                    "../outside.py": [],
                    "/outside.py": [],
                    "C:/outside.py": [],
                    "nested/../source.py": [],
                    "./source.py": [],
                    "nested\\source.py": [],
                    "vanished.py": [],
                },
            }
        ),
    )

    def forbidden(*args, **kwargs):
        raise AssertionError("persisted cache keys must not resolve filesystem paths")

    with monkeypatch.context() as patch:
        patch.setattr(Path, "resolve", current_thread_only(forbidden, Path.resolve))
        entries, pruned = graph._read_graph_cache(tmp_path)
    assert entries == {source.name: {}}
    assert pruned


def test_resolver_does_not_canonicalize_missing_candidates(tmp_path, monkeypatch):
    resolver = LocalPythonModuleResolver((tmp_path,))
    resolve = Path.resolve

    def checked(path, *args, **kwargs):
        # The topology owns the existing search directory. Absent child
        # candidates must still stop before canonicalizing their paths.
        assert path == tmp_path, "missing import candidate must stop at stat"
        return resolve(path, *args, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(Path, "resolve", current_thread_only(checked, resolve))
        result = resolver.source_for_module("missing.child")
    assert result is None


def test_inaccessible_cache_hint_is_pruned_without_source_admission(
    tmp_path, monkeypatch
):
    source = _write(tmp_path / "denied.py", "VALUE = 1\n")
    _write(
        graph.python_source_closure_cache_path(tmp_path),
        json.dumps(
            {
                "schema_version": graph._GRAPH_CACHE_SCHEMA_VERSION,
                "entries": {source.name: []},
            }
        ),
    )
    is_file = Path.is_file

    def denied(path):
        if path == source:
            raise PermissionError("inaccessible stale cache hint")
        return is_file(path)

    with monkeypatch.context() as patch:
        patch.setattr(Path, "is_file", denied)
        entries, pruned = graph._read_graph_cache(tmp_path)
    assert entries == {} and pruned


def test_resolver_rejects_escaping_and_broken_symlinks(tmp_path):
    root = tmp_path / "root"
    root.mkdir()
    outside = _write(tmp_path / "outside.py", "VALUE = 1\n")
    try:
        (root / "escape.py").symlink_to(outside)
        (root / "broken.py").symlink_to(tmp_path / "missing.py")
    except OSError as exc:
        pytest.skip(f"symlink creation unavailable: {exc}")
    resolver = LocalPythonModuleResolver((root,))
    assert resolver.source_for_module("escape") is None
    assert resolver.source_for_module("broken") is None


def test_semantic_fingerprint_reads_each_keyed_file_once_without_git(
    tmp_path, monkeypatch
):
    frontend = tmp_path / "src/molt/frontend"
    seed = _write(frontend / "entry.py", "from molt import shared\n")
    producer = _write(tmp_path / "src/molt/target_python.py", "VALUE = 1\n")
    asset = _write(frontend / "layout.json", '{"value": 1}\n')
    # Not a declared frontend input: never read, never keyed.
    undeclared = _write(tmp_path / "src/molt/shared.py", "VALUE = 1\n")
    reads = Counter()
    hash_file = fingerprints._sha256_file

    def counted(path):
        reads[path] += 1
        return hash_file(path)

    def redundant_git_query(*args):
        raise AssertionError("captured semantic identity must not query Git")

    monkeypatch.setattr(fingerprints, "_sha256_file", counted)
    monkeypatch.setattr(fingerprints, "_compiler_root", lambda: tmp_path)
    monkeypatch.setattr(
        fingerprints, "_compiler_clean_pathspec_source_state", redundant_git_query
    )
    before = fingerprints._frontend_semantic_tooling_fingerprint()
    assert reads[seed] == reads[producer] == reads[asset] == 1
    asset.write_text('{"value": 2}\n', encoding="utf-8")
    after = fingerprints._frontend_semantic_tooling_fingerprint()
    assert after != before
    assert reads[seed] == reads[producer] == reads[asset] == 2
    undeclared.write_text("VALUE = 2\n", encoding="utf-8")
    assert fingerprints._frontend_semantic_tooling_fingerprint() == after
    assert reads[undeclared] == 0


def test_captured_hashes_survive_changed_disk_bytes_through_fingerprint(
    tmp_path, monkeypatch
):
    source = _write(tmp_path / "source.py", "VALUE = 1\n")
    receipt = graph.local_python_import_closure(tmp_path, (source,))
    inputs = fingerprints._SourceFingerprintInputs(receipt.paths, receipt.source_sha256)
    monkeypatch.setattr(
        fingerprints, "_compiler_clean_pathspec_source_state", lambda *args: None
    )
    options = dict(
        root=tmp_path, inputs=inputs, scope="test", extra_fingerprint_inputs=""
    )
    before = fingerprints._source_tree_cache_fingerprint(**options)
    source.write_text("VALUE = 2\n", encoding="utf-8")
    assert fingerprints._source_tree_cache_fingerprint(**options) == before
    changed = graph.local_python_import_closure(tmp_path, (source,))
    options["inputs"] = fingerprints._SourceFingerprintInputs(
        changed.paths, changed.source_sha256
    )
    assert fingerprints._source_tree_cache_fingerprint(**options) != before


def test_canonical_fingerprint_paths_are_projected_without_resolving(
    tmp_path, monkeypatch
):
    source = _write(tmp_path / "source.py", "VALUE = 1\n")
    inputs = fingerprints._SourceFingerprintInputs.from_paths((source,))

    def forbidden(*args, **kwargs):
        raise AssertionError("canonical paths must not be admitted again")

    with monkeypatch.context() as patch:
        patch.setattr(Path, "resolve", current_thread_only(forbidden, Path.resolve))
        pathspecs = compiler_metadata._clean_pathspecs_for_root(
            tmp_path,
            tuple(map(str, inputs.paths)),
        )
    assert pathspecs == ("source.py",)


def test_inventory_receipt_fences_covered_owners_without_parsing(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    from molt.toolchain_identity import StableRegularFileVersion

    seed = _write(tmp_path / "entry.py", "__package__ = unknown\nfrom . import child\n")
    owner = _write(tmp_path / "owner.py", "future syntax not parsed by host !!!\n")
    original = owner.read_bytes()
    capture = LocalPythonModuleResolver.capture_source
    verify = graph.verify_stable_regular_file_identity
    captured: Counter[Path] = Counter()
    fenced: Counter[Path] = Counter()

    def observe_source(
        resolver: LocalPythonModuleResolver, path: Path
    ) -> PythonSourceSnapshot:
        captured[path] += 1
        return capture(resolver, path)

    def verify_then_change(identity: StableRegularFileVersion, *, label: str) -> None:
        verify(identity, label=label)
        fenced[identity.path] += 1
        if identity.path == owner:
            owner.write_text("a different source generation\n", encoding="utf-8")

    with monkeypatch.context() as patch:
        patch.setattr(LocalPythonModuleResolver, "capture_source", observe_source)
        patch.setattr(graph, "verify_stable_regular_file_identity", verify_then_change)
        receipt = graph.local_python_import_closure(tmp_path, (seed,))
    assert set(receipt.paths) == {seed, owner}
    assert captured == {seed: 1}
    assert fenced == {owner: 1}
    assert receipt.source_sha256[owner] == hashlib.sha256(original).hexdigest()
    changed = graph.local_python_import_closure(tmp_path, (seed,))
    assert changed.content_digest != receipt.content_digest
    # Real graph reachability still owns parse errors despite complete coverage.
    seed.write_text(
        seed.read_text(encoding="utf-8") + "import owner\n", encoding="utf-8"
    )
    with pytest.raises(ValueError, match="cannot parse local Python source"):
        graph.local_python_import_closure(tmp_path, (seed,))
