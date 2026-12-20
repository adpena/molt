"""The host's store of Rust build products (design 56, section 2.8).

Every checkout used to select its runtime archives and compiler executables
inside its own Cargo target, so a new lane, the landing sandbox, a pinned
session and every agent worktree rebuilt products that another checkout had
already built from identical inputs (a fresh lane's first ``molt build
examples/hello.py`` took 330.8 s). Go keeps one build cache per user that every
checkout shares, and Bazel's disk cache serves every workspace of a project;
this store is that cache for Molt's Rust products. ``molt.dx.product_store_dir``
places it beside the checkout targets of one artifact root.

- An entry holds the products of one input identity: the product's existing
  identity digest, which names sources by content and logical root and never
  by checkout path. A store miss builds once and publishes; every checkout
  with the same identity then reuses the entry without running Cargo.
- Inside an entry, a variant holds what one observed Cargo environment
  (``CargoEnvironmentInputs``) produced, because a variable a build script
  reads can change the bytes without changing the declared identity. A
  reader admits the variant whose recorded environment matches its own.
- Entries are immutable once published. A reader sees an entry whole or not
  at all: publication completes a variant before its selection receipt
  appears, and eviction moves an entry aside before deleting it. So a
  receipt that exists but does not verify is corruption, and it fails loud.
  The only later writes are content-addressed derivations of a runtime
  archive (its callable-symbol projection and custody extraction), published
  exclusively beside its generation, and a host tool's probe evidence, a
  cached check rewritten under the entry's build lock; none recreates a
  removed generation.
- One builder per identity: ``single_flight`` holds the entry's lock across
  the build, so concurrent checkouts with the same inputs build once.
- Retention follows last use, as Go's trim does: each admission renews its
  entry in the store's ledger at most once per
  ``PRODUCT_STORE_RENEWAL_SECONDS``, and each publication evicts the entries
  no build used for ``PRODUCT_STORE_IDLE_SECONDS``, then the least recently
  used unheld entries across all kinds until the store fits
  ``PRODUCT_STORE_MAX_BYTES`` or only protected entries remain.
  Time alone bounded nothing. On 2026-12-13 one
  farm host's ``jit-runtime-image`` store held 1,220 entries and 31 GB, all
  used inside the five-day window. An admission of an absent
  entry is a miss and writes nothing. A renewal inside the
  interval reads the ledger without the lock and writes nothing, so a warm
  build takes no store lock and makes no write.
"""

from __future__ import annotations

from collections.abc import Callable, Generator, Mapping
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
import os
from pathlib import Path
import re
import stat
from typing import TypeVar

from molt.cli.cargo_environment_inputs import CargoEnvironmentInputs
from molt.cli.product_kinds import PRODUCT_KINDS, ProductKind, product_kind
from molt.cli.generation_store import (
    GenerationStore,
    GenerationStoreLayout,
    generation_store,
    used_within,
)
from molt.default_paths import run_workspace
from molt.dx import PRODUCT_STORE_DIRNAME, product_store_dir
from molt.file_deletion import delete_path
from molt.file_publication import is_link_like, metadata_is_link_like
from molt.file_locks import _release_file_lock, _try_acquire_file_lock
from molt.custody_layout import Regenerable, storage_rule

LAYOUT_VERSION = "v1"
# Go's build cache trims entries no build used for five days
# (cmd/go/internal/cache, trimLimit); a publication applies the same window.
_RETENTION = storage_rule("products").retention
assert isinstance(_RETENTION, Regenerable)
PRODUCT_STORE_IDLE_SECONDS = _RETENTION.max_idle_s
assert _RETENTION.max_bytes is not None
PRODUCT_STORE_MAX_BYTES = _RETENTION.max_bytes
# As in Go's cmd/go/internal/cache, a read inside the hour costs no lock
# and no write. A read at its very end must still get a full hour of use.
PRODUCT_STORE_RENEWAL_SECONDS = 60 * 60.0
_READER_WINDOW_SECONDS = 2 * PRODUCT_STORE_RENEWAL_SECONDS
_DIGEST = re.compile(r"[0-9a-f]{64}")
# The kind ledger serializes removals. A single slot lets any publisher
# find an interrupted move with one lookup, even in an otherwise idle kind.
_ASIDE = ".evicted-current"
# Identity locks live outside the entries they guard and are never deleted, as
# Cargo keeps its lock files: eviction moves an entry aside while a waiter may
# hold the lock's inode, and a lock inside the entry would move with it.
_LOCKS = ".locks"
_Product = TypeVar("_Product")


def _run_products(env: Mapping[str, str]) -> Path | None:
    workspace = run_workspace(env)
    return workspace / PRODUCT_STORE_DIRNAME if workspace is not None else None


class ProductStoreError(ValueError):
    """A published product store entry exists but does not verify.

    The message names the tool that removes the entry (``molt cache evict``),
    which keeps the store's invariant that readers see an entry whole or not
    at all; removing it by hand under live readers does not.
    """

    def __init__(
        self,
        store: ProductStore,
        identity: str,
        reason: str,
        *,
        variant: Path | None = None,
    ) -> None:
        entry = store.entry(identity)
        super().__init__(
            f"product store entry {variant or entry} is corrupt: {reason}. It is "
            f"regenerable: `molt cache evict {store.kind} {identity}` removes it "
            "and the next build rebuilds it"
        )
        self.entry = entry
        self.kind = store.kind
        self.identity = identity


def _entry_bytes(path: Path) -> int:
    """Allocated bytes of one entry; its variants sit one directory down."""

    def allocated(metadata: os.stat_result) -> int:
        blocks = getattr(metadata, "st_blocks", None)
        return metadata.st_size if blocks is None else blocks * 512

    # A recovered name can be a directory link. Charge and retire the
    # owned leaf without enumerating its referent, including on Windows.
    metadata = path.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata_is_link_like(metadata):
        return allocated(metadata)
    total = 0
    with os.scandir(path) as children:
        for child in children:
            if child.is_dir(follow_symlinks=False):
                total += _entry_bytes(Path(child.path))
            else:
                total += allocated(child.stat(follow_symlinks=False))
    return total


def _remove_entry(path: Path) -> None:
    """Move one idle entry aside, then delete it; readers never see it partial."""
    aside = path.with_name(_ASIDE)
    os.replace(path, aside)
    removed, error = delete_path(aside)
    if not removed:
        raise OSError(error)


_LEDGER = GenerationStoreLayout(
    label="product",
    lock_name=".product-store.lock",
    ledger_name=".product-store.json",
    ledger_schema="molt.product-store.v1",
    entry=re.compile(r"^[0-9a-f]{64}$"),
    remove=_remove_entry,
)


@dataclass(frozen=True, slots=True)
class ProductStore:
    """The entries of one product kind under one store directory."""

    root: Path

    @classmethod
    def of(
        cls,
        kind: ProductKind,
        project_root: Path,
        env: Mapping[str, str] | None = None,
    ) -> ProductStore:
        kind = product_kind(kind)
        store = product_store_dir(project_root, os.environ if env is None else env)
        return cls(store / LAYOUT_VERSION / kind)

    def for_program(self) -> ProductStore:
        """A farm program and all its launch dependencies end with the run."""
        root = _run_products(os.environ)
        return self if root is None else ProductStore(root / LAYOUT_VERSION / self.kind)

    @classmethod
    def entry_of(cls, path: Path, store_dir: Path) -> tuple[ProductStore, str] | None:
        """The store and identity of the entry under ``store_dir`` (a
        ``product_store_dir``) that holds ``path``; None when no entry does.

        Both are resolved, so a store reached through a symbolic link maps
        the same entry as its target (review v3, A-m2).
        """
        try:
            parts = path.resolve().relative_to(store_dir.resolve()).parts
        except (OSError, ValueError):
            return None
        if (
            len(parts) < 3
            or parts[0] != LAYOUT_VERSION
            or parts[1] not in PRODUCT_KINDS
            or not _DIGEST.fullmatch(parts[2])
        ):
            return None
        return cls(store_dir.resolve() / parts[0] / parts[1]), parts[2]

    @property
    def kind(self) -> str:
        """The product kind this store holds (its directory's name)."""
        return self.root.name

    def entry(self, identity: str) -> Path:
        if not _DIGEST.fullmatch(identity):
            raise ValueError(f"product identity must be a SHA-256 digest: {identity!r}")
        return self.root / identity

    def build_lock(self, identity: str) -> Path:
        """The lock one builder of ``identity`` holds (``single_flight``)."""
        self.entry(identity)
        return self.root / _LOCKS / f"{identity}.lock"

    def variant(self, identity: str, environment: CargoEnvironmentInputs) -> Path:
        """The variant of ``identity`` built under ``environment``."""
        return self.entry(identity) / environment.digest

    def variants(self, identity: str) -> tuple[Path, ...]:
        """The published variants of ``identity``, in name order."""
        try:
            children = sorted(self.entry(identity).iterdir())
        except FileNotFoundError:
            return ()
        return tuple(
            child
            for child in children
            if _DIGEST.fullmatch(child.name)
            and child.is_dir()
            and not child.is_symlink()
        )

    def record_use(self, identity: str) -> bool:
        """Renew ``identity`` before reading it; False when the store lacks it.

        The check and the renewal hold the ledger lock, where eviction runs,
        so renewal and retirement cannot both win. An absent entry is a miss.
        A use within the renewal interval still has a full interval of
        protection left, even though it does not advance the stamp.
        """
        entry = self.entry(identity)
        if used_within(self.root, _LEDGER, identity, PRODUCT_STORE_RENEWAL_SECONDS):
            return entry.is_dir()
        if not entry.is_dir():
            return False
        try:
            with generation_store(self.root, _LEDGER) as ledger:
                if not entry.is_dir():
                    return False
                ledger.use(identity)
        except RuntimeError as exc:  # the ledger lock timed out
            raise OSError(str(exc)) from exc
        return True

    def _building(self, identity: str) -> bool:
        """Probe without waiting under the ledger lock.

        A publisher takes the build lock first, then the ledger. A new
        builder cannot start writing until we release this ledger, even
        when the lock file did not exist at the probe.
        """
        try:
            handle = _try_acquire_file_lock(self.build_lock(identity), create=False)
        except FileNotFoundError:
            return False
        if handle is None:
            return True
        _release_file_lock(handle)
        return False

    def _participants(self) -> tuple[ProductStore, ...]:
        """One budget per versioned store, never across run or volume roots."""
        stores = {self}
        if (
            self.root.parent.name == LAYOUT_VERSION
            and self.kind in PRODUCT_KINDS
            and not is_link_like(self.root)
        ):
            for kind in PRODUCT_KINDS:
                peer = self.root.with_name(kind)
                if peer != self.root and not is_link_like(peer) and peer.is_dir():
                    stores.add(ProductStore(peer))
        return tuple(sorted(stores, key=lambda store: store.kind))

    def retain(self, identity: str) -> tuple[str, ...]:
        """Charge a publication and retire the oldest eligible products.

        Acquire extant kinds in one order. A concurrent first publication
        either sees this store too or completes before this ledger is read.
        Only the published entry and interrupted charges need measurement.
        """
        entry = self.entry(identity)
        try:
            with ExitStack() as locks:
                ledgers = {
                    store: locks.enter_context(generation_store(store.root, _LEDGER))
                    for store in self._participants()
                }
                ledger = ledgers[self]
                ledger.use(identity)
                ledger.allocated[identity] = _entry_bytes(entry)
                evicted = self._fit_budget(ledgers)
                # Older publishers used a digest and PID for each move.
                for aside in self.root.glob(".evicted-*.*"):
                    delete_path(aside)
        except RuntimeError as exc:  # the ledger lock timed out
            raise OSError(str(exc)) from exc
        return evicted

    def _fit_budget(
        self, ledgers: Mapping[ProductStore, GenerationStore]
    ) -> tuple[str, ...]:
        total = 0
        candidates: list[tuple[float, str, ProductStore]] = []
        for store, ledger in ledgers.items():
            pending = store.root / _ASIDE
            if os.path.lexists(pending):
                removed, _ = delete_path(pending)
                if not removed:
                    # Preserve the charge and do not reuse an occupied slot.
                    total += sum(ledger.allocated.values())
                    continue
                ledger.recover_entries()
            for name, used in tuple(ledger.last_used.items()):
                # A builder invalidates the charge before writing. Only
                # measure an interrupted publication after it releases.
                if name not in ledger.allocated:
                    entry = store.entry(name)
                    if store._building(name):
                        continue
                    try:
                        ledger.allocated[name] = _entry_bytes(entry)
                    except FileNotFoundError:
                        del ledger.last_used[name]
                        continue
                total += ledger.allocated[name]
                if (
                    name not in ledger.selected
                    and ledger.now - used > _READER_WINDOW_SECONDS
                ):
                    candidates.append((used, name, store))

        evicted: list[str] = []
        # Stable order across simultaneous publications and identical
        # digests in different kinds. Participants are in kind order.
        candidates.sort(key=lambda row: (row[0], row[1]))
        for used, name, store in candidates:
            ledger = ledgers[store]
            if (
                total <= PRODUCT_STORE_MAX_BYTES
                and ledger.now - used <= PRODUCT_STORE_IDLE_SECONDS
            ):
                continue
            if store._building(name):
                continue
            try:
                ledger.layout.remove(store.entry(name))
            except FileNotFoundError:
                pass  # A crash after the rename can leave an old charge.
            except OSError:
                continue
            total -= ledger.allocated.pop(name)
            del ledger.last_used[name]
            if store == self:
                evicted.append(name)
        return tuple(evicted)

    def ensure(
        self,
        identity: str,
        read: Callable[[], _Product | None],
        build: Callable[[], _Product],
    ) -> _Product:
        """The stored product of ``identity``, or the one ``build`` publishes.

        ``read`` admits this caller's variant of a present entry and returns
        None for none. A hit renews the entry and takes no lock. A miss holds
        the identity's build lock (``single_flight``) and reads again, so of
        concurrent builders with the same inputs, in one checkout or many, one
        builds and the others admit what it published. ``build`` runs under
        that lock and publishes into the entry.
        """
        if self.record_use(identity) and (found := read()) is not None:
            return found
        with self.single_flight(identity):
            if self.record_use(identity) and (found := read()) is not None:
                return found
            return build()

    @contextmanager
    def single_flight(self, identity: str) -> Generator[None]:
        """Hold ``identity``'s build lock while building it.

        A second checkout with the same inputs waits here, then finds the
        entry the first one published. It waits by the one build-lock policy
        (``molt.file_locks.lock_wait_s``): while the holder builds, as Cargo's
        build-directory lock and Bazel's output-base lock wait, with one
        notice naming the holder. The lock is an OS file lock, so a dead
        holder never blocks a waiter.
        """
        from molt.cli.build_locks import BuildLockAcquisitionError

        entry = self.entry(identity)
        with self._held(identity):
            try:
                # Created and renewed under the build lock, in one step under
                # the ledger lock, where eviction runs: an entry a builder
                # holds is never idle, and `molt cache evict`, which takes the
                # build lock first, cannot remove it between this step and the
                # build (review v3, A-m1).
                self.root.mkdir(parents=True, exist_ok=True)
                with generation_store(self.root, _LEDGER) as ledger:
                    entry.mkdir(exist_ok=True)
                    ledger.use(identity)
                    # If the publisher dies, its next peer must measure
                    # this entry again before relying on the byte total.
                    ledger.allocated.pop(identity, None)
            except (OSError, RuntimeError) as exc:
                raise BuildLockAcquisitionError(str(exc)) from exc
            yield

    @contextmanager
    def _held(self, identity: str) -> Generator[None]:
        from molt.cli.build_locks import held_build_lock

        with held_build_lock(
            self.build_lock(identity),
            purpose=f"product store ({self.kind} {identity[:12]})",
        ):
            yield

    def evict(self, identity: str) -> bool:
        """Remove ``identity``'s entry now: the operator's tool for a corrupt one.

        It waits for the identity's builder, so no publication is in flight,
        then moves the entry aside and deletes it under the ledger lock, as an
        idle eviction does: a reader sees the entry whole or not at all, and
        the next build of those inputs rebuilds it. It returns False when the
        store holds no such entry, and creates nothing then.
        """
        entry = self.entry(identity)
        if not entry.exists():
            return False
        with self._held(identity):
            try:
                with generation_store(self.root, _LEDGER) as ledger:
                    if not entry.exists():
                        return False
                    _remove_entry(entry)
                    ledger.last_used.pop(identity, None)
                    ledger.allocated.pop(identity, None)
            except RuntimeError as exc:  # the ledger lock timed out
                raise OSError(str(exc)) from exc
        return True


def record_product_derivation(path: Path) -> None:
    """Charge a derivation beside a stored artifact to the same entry.

    Standalone outputs and installed runtime images have their own owners.
    """
    from molt.source_root import compiler_source_root

    located = ProductStore.entry_of(
        path, product_store_dir(compiler_source_root(), os.environ)
    )
    if located is not None:
        store, identity = located
        store.retain(identity)


def record_stored_file_use(
    path: Path, store_dir: Path, *, env: Mapping[str, str] | None = None
) -> bool:
    """Renew a host or current run entry holding ``path``. False is a miss.

    A cached launch runs files a build selected without admitting them again:
    renewing their entries under the ledger lock keeps eviction from removing
    them during the run. A file that eviction removed, or that lies in no
    entry of this store, is a miss, so the caller builds: renewing nothing
    would let the next publication evict what the launch runs.
    """
    located = ProductStore.entry_of(path, store_dir)
    if located is None and env is not None and (root := _run_products(env)) is not None:
        located = ProductStore.entry_of(path, root)
    if located is None:
        return False
    store, identity = located
    return store.record_use(identity) and path.is_file()
