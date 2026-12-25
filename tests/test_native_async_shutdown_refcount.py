from __future__ import annotations

import ast
import sys
from pathlib import Path

import pytest


# Compiled shutdown acceptance lives in the strict asyncio_task_basic fixture
# selected by runtime.public-consumers.native.
# The native drop call is the boundary under test; no runtime is loaded by these
# controls. Compile the actual finalizer and its defaults, then retire its module
# namespace exactly as module shutdown does. The table describes constructor
# handle ownership, independently of the finalizer implementation.
_HANDLE_FINALIZERS = [
    ("_sqlite3.py", "Cursor", "_handle", "_MOLT_SQLITE3_CURSOR_DROP"),
    ("_sqlite3.py", "Connection", "_handle", "_MOLT_SQLITE3_CLOSE"),
    ("_queue.py", "SimpleQueue", "_handle", "_MOLT_QUEUE_DROP"),
    ("_multiprocessing.py", "SemLock", "_handle", "_molt_semlock_drop"),
    ("_thread.py", "LockType", "_handle", "_lock_drop"),
    ("_thread.py", "RLock", "_handle", "_rlock_drop"),
    ("_thread.py", "_LocalData", "handle", "_local_drop"),
]


# These native payloads are managed fields. A Python finalizer no longer owns
# their storage; file facades retain their separate finish/close protocol.
_MANAGED_NATIVE_OWNERS = (
    ("zlib.py", "Compress"),
    ("zlib.py", "Decompress"),
)


@pytest.mark.parametrize("relative_path,class_name", _MANAGED_NATIVE_OWNERS)
def test_native_payload_field_owns_lifetime_after_module_retirement(
    relative_path, class_name
):
    import gc
    import weakref

    path = Path(__file__).resolve().parents[1] / "src/molt/stdlib" / relative_path
    source = next(
        n
        for n in ast.parse(path.read_text(encoding="utf-8")).body
        if isinstance(n, ast.ClassDef) and n.name == class_name
    )
    calls = []

    def forbidden_drop(*args, **kwargs):
        calls.append("raw-drop")
        raise AssertionError("managed native storage must retire through its field")

    namespace: dict[str, object] = {
        n.id: forbidden_drop
        for n in ast.walk(source)
        if isinstance(n, ast.Name) and n.id.startswith(("_MOLT_", "_molt_"))
    }
    # These public constants are evaluated by the actual class defaults;
    # no constructor/native operation is executed in this field-lifetime test.
    namespace.update(
        {
            "_ZLIB_ERROR": ValueError,
            "_ZDICT_OMITTED": object(),
            "_LZMA_ERROR": OSError,
            "Z_FINISH": 4,
            "DEF_BUF_SIZE": 16384,
            "FORMAT_XZ": 1,
            "FORMAT_AUTO": 0,
        }
    )
    unit = ast.parse("from __future__ import annotations\n")
    unit.body.append(source)
    exec(compile(ast.fix_missing_locations(unit), str(path), "exec"), namespace)
    owner = namespace[class_name]
    assert isinstance(owner, type)
    assert "__del__" not in owner.__dict__, "the field owns native storage retirement"
    instance = object.__new__(owner)

    class Payload:
        def __del__(self):
            calls.append("payload")

    payload = Payload()
    reference = weakref.ref(payload)
    object.__setattr__(instance, "_handle", payload)
    del payload
    borrowed = object.__getattribute__(instance, "_handle")
    namespace.clear()
    del instance
    gc.collect()
    assert reference() is borrowed and calls == []
    del borrowed
    gc.collect()
    assert reference() is None and calls == ["payload"]


# Preserve the existing __del__ error policy while making retirement exact-once.
_SUPPRESSED_FINALIZERS = {
    ("_sqlite3.py", "Cursor"),
    ("_sqlite3.py", "Connection"),
    ("_queue.py", "SimpleQueue"),
    ("_multiprocessing.py", "SemLock"),
}
_MIGRATED_FINALIZERS = {
    ("_sqlite3.py", "Cursor"),
    ("_sqlite3.py", "Connection"),
    ("_queue.py", "SimpleQueue"),
    ("_multiprocessing.py", "SemLock"),
    ("_thread.py", "LockType"),
    ("_thread.py", "RLock"),
    ("_thread.py", "_LocalData"),
}


def _handle_finalizer_class(relative_path, class_name, drop_name, drop, forget=None):
    path = Path(__file__).resolve().parents[1] / "src/molt/stdlib" / relative_path
    tree = ast.parse(path.read_text(encoding="utf-8"))
    owner = next(
        node
        for node in tree.body
        if isinstance(node, ast.ClassDef) and node.name == class_name
    )
    finalizer = next(
        node
        for node in owner.body
        if isinstance(node, ast.FunctionDef) and node.name == "__del__"
    )
    unit = ast.parse("from __future__ import annotations\nclass FinalizerOwner: pass\n")
    wrapper = unit.body[1]
    assert isinstance(wrapper, ast.ClassDef)
    wrapper.body = [
        node
        for node in owner.body
        if isinstance(node, ast.FunctionDef) and node.name in {"_drop", "__del__"}
    ]
    assert finalizer in wrapper.body
    namespace = {
        drop_name: drop,
        "_PROCESS_WAIT_FUTURES": {},
        "_thread_registry_forget": forget
        if forget is not None
        else lambda handle: None,
    }
    exec(compile(ast.fix_missing_locations(unit), str(path), "exec"), namespace)
    return namespace["FinalizerOwner"], namespace


@pytest.mark.parametrize("relative_path,class_name,field,drop_name", _HANDLE_FINALIZERS)
def test_handle_finalizer_survives_retired_globals_exactly_once(
    relative_path, class_name, field, drop_name
):
    calls = []
    instance = None

    def drop(handle):
        calls.append(handle)
        # A native owner's retirement can release Python payloads and reenter.
        # The handle must have been detached before that callback.
        assert instance is not None
        instance.__del__()

    owner, namespace = _handle_finalizer_class(
        relative_path, class_name, drop_name, drop
    )
    instance = owner()
    setattr(instance, field, 73)
    if class_name == "CancellationToken":
        instance._owned = True
    if class_name == "ThreadPoolExecutor":
        instance._shutdown = False
    wait_futures = namespace["_PROCESS_WAIT_FUTURES"]
    wait_futures[id(instance)] = object()
    namespace.clear()
    instance.__del__()
    instance.__del__()
    assert calls == [73]
    if class_name == "Process":
        assert id(instance) not in wait_futures
    owner().__del__()  # constructor failed before publishing a handle
    assert calls == [73]


@pytest.mark.parametrize(
    "relative_path,class_name,field,drop_name",
    [
        row
        for row in _HANDLE_FINALIZERS
        if row[:2] in _MIGRATED_FINALIZERS or row[1] == "Queue"
    ],
)
def test_handle_finalizer_preserves_drop_failure_and_prevents_duplicate_retirement(
    relative_path, class_name, field, drop_name
):
    error = RuntimeError("native drop witness")
    calls = []

    def drop(handle):
        calls.append(handle)
        raise error

    owner, namespace = _handle_finalizer_class(
        relative_path, class_name, drop_name, drop
    )
    instance = owner()
    setattr(instance, field, 73)
    namespace.clear()
    if (relative_path, class_name) in _SUPPRESSED_FINALIZERS:
        instance.__del__()
    else:
        with pytest.raises(RuntimeError) as raised:
            instance.__del__()
        assert raised.value is error
    instance.__del__()
    assert calls == [73]


@pytest.mark.parametrize(
    "relative_path,class_name,field,drop_name",
    [row for row in _HANDLE_FINALIZERS if row[:2] in _MIGRATED_FINALIZERS],
)
def test_handle_finalizer_detach_bypasses_subclass_setter(
    relative_path, class_name, field, drop_name
):
    calls = []
    owner, namespace = _handle_finalizer_class(
        relative_path, class_name, drop_name, calls.append
    )

    class RejectWrites(owner):
        def __setattr__(self, name, value):
            raise AssertionError("cleanup routed through custom setter")

    instance = RejectWrites()
    object.__setattr__(instance, field, 0)
    namespace.clear()
    instance.__del__()
    instance.__del__()
    assert calls == [0]  # None, not falsiness, is the detached sentinel.
    assert object.__getattribute__(instance, field) is None


def _cleanup_owner(
    relative_path, class_name, bindings, *, include_close=True, additional_methods=()
):
    """Load cleanup methods and the helpers their captured defaults require."""
    path = Path(__file__).resolve().parents[1] / "src/molt/stdlib" / relative_path
    tree = ast.parse(path.read_text(encoding="utf-8"))
    source = next(
        n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == class_name
    )
    methods = {"__del__", "_release_handle", *additional_methods}
    if include_close:
        methods.add("close")
    unit = ast.parse("from __future__ import annotations\nclass Owner: pass\n")
    owner = unit.body[1]
    assert isinstance(owner, ast.ClassDef)

    def cleanup_body(cls: ast.ClassDef) -> list[ast.stmt]:
        return [
            n for n in cls.body if isinstance(n, ast.FunctionDef) and n.name in methods
        ] or [ast.Pass()]

    owner.body = cleanup_body(source)
    # Exercise the actual inheritance edge. A missing base or a shadowing
    # release method on either concrete adapter must fail its own cases.
    for base in source.bases:
        if isinstance(base, ast.Name) and base.id == "_SelectorHandle":
            parent = next(
                n
                for n in tree.body
                if isinstance(n, ast.ClassDef) and n.name == base.id
            )
            parent.body = cleanup_body(parent)
            unit.body.insert(1, parent)
            owner.bases.append(base)
    # Keep helper definition order: captured defaults may name an earlier
    # helper (gzip's header constructor), just as in the real module.
    helper_names = {
        "_require_socket_intrinsic",
        "_write32u",
    }
    unit.body[1:1] = [
        n
        for n in tree.body
        if isinstance(n, ast.FunctionDef) and n.name in helper_names
    ]
    if class_name == "GzipFile" and "__init__" in additional_methods:
        # The real weak raw adapter participates in this lifetime proof.
        raw = next(
            n
            for n in tree.body
            if isinstance(n, ast.ClassDef) and n.name == "_WriteBufferStream"
        )
        unit.body.insert(1, raw)
    namespace = dict(bindings)
    if class_name == "GzipFile":
        namespace["_TARGET_VERSION"] = sys.version_info[:2]
    exec(compile(ast.fix_missing_locations(unit), str(path), "exec"), namespace)
    return namespace["Owner"], namespace


# One lifetime owner, exercised both directly and through its public adapters.
_CLOSE_DROP_OWNERS = [
    (
        "select.py",
        "_SelectorHandle",
        "_handle",
        "_MOLT_SELECTOR_CLOSE",
        "_MOLT_SELECTOR_DROP",
    ),
]
_CLOSE_DROP_CASES = [
    (path, cls, field, close, drop)
    for path, owner, field, close, drop in _CLOSE_DROP_OWNERS
    for cls in (owner, "_SelectorBackend", "_PollObject")
]


@pytest.mark.parametrize(
    "relative_path,class_name,field,close_name,drop_name", _CLOSE_DROP_CASES
)
@pytest.mark.parametrize("failure_stage", [None, "close", "drop"])
def test_compound_cleanup_retires_owner_before_callbacks_and_preserves_errors(
    relative_path, class_name, field, close_name, drop_name, failure_stage
):
    calls = []
    error = OSError("finish or release witness")
    instance = None

    def callback(stage, handle):
        assert instance is not None
        assert getattr(instance, field) is None
        calls.append((stage, handle))
        instance.__del__()
        if stage == failure_stage:
            raise error

    owner, namespace = _cleanup_owner(
        relative_path,
        class_name,
        {
            close_name: lambda h: callback("close", h),
            drop_name: lambda h: callback("drop", h),
            "BadGzipFile": OSError,
        },
    )
    instance = owner()
    object.__setattr__(instance, field, 0)
    namespace.clear()
    if failure_stage:
        with pytest.raises(OSError) as raised:
            instance._release_handle()
        assert raised.value is error
    else:
        instance._release_handle()
    instance.__del__()
    instance.__del__()
    owner().__del__()  # a constructor which never published a native owner
    assert calls == [("close", 0), ("drop", 0)]


@pytest.mark.parametrize(
    "relative_path,class_name,field,close_name,drop_name", _CLOSE_DROP_CASES
)
def test_compound_finalizer_preserves_suppression_after_namespace_retirement(
    relative_path, class_name, field, close_name, drop_name
):
    calls = []

    def fail(handle):
        calls.append(("close", handle))
        raise OSError("close witness")

    owner, namespace = _cleanup_owner(
        relative_path,
        class_name,
        {
            close_name: fail,
            drop_name: lambda h: calls.append(("drop", h)),
            "BadGzipFile": OSError,
        },
    )
    instance = owner()
    setattr(instance, field, 73)
    namespace.clear()
    instance.__del__()
    instance.__del__()
    assert calls == [("close", 73), ("drop", 73)]


def test_sqlite_cursor_closed_owner_still_retires_registry_once():
    for already_closed in (False, True):
        calls = []
        owner, namespace = _cleanup_owner(
            "_sqlite3.py",
            "Cursor",
            {
                "_MOLT_SQLITE3_CURSOR_DROP": lambda h: calls.append(("drop", h)),
                "_MOLT_SQLITE3_CURSOR_CLOSE": lambda h: calls.append(("close", h)),
                "_call_intrinsic": lambda fn, *args: fn(*args),
            },
        )
        instance = owner()
        instance._handle = 73
        instance._closed = False
        if already_closed:
            instance.close()
        namespace.clear()
        instance.__del__()
        instance.__del__()
        owner().__del__()
        assert calls == ([("close", 73)] if already_closed else []) + [("drop", 73)]


@pytest.mark.parametrize(
    "relative_path,class_name,drop_name",
    [
        ("_sqlite3.py", "Connection", "_MOLT_SQLITE3_CLOSE"),
    ],
)
@pytest.mark.parametrize("closed", [False, True])
def test_closed_connection_has_already_transferred_native_owner(
    relative_path, class_name, drop_name, closed
):
    calls = []
    owner, namespace = _cleanup_owner(
        relative_path, class_name, {drop_name: calls.append}, include_close=False
    )
    instance = owner()
    instance._handle = 0
    instance._closed = closed
    namespace.clear()
    instance.__del__()
    instance.__del__()
    owner().__del__()
    assert calls == ([] if closed else [0])
    assert instance._handle is None


# Prior source placed these attribute reads inside its suppression boundary.
_SUPPRESSED_ATTRIBUTE_READS = {
    ("_queue.py", "SimpleQueue"),
}


@pytest.mark.parametrize(
    "relative_path,class_name,field,drop_name",
    [row for row in _HANDLE_FINALIZERS if row[:2] in _SUPPRESSED_ATTRIBUTE_READS],
)
def test_finalizer_preserves_attribute_read_failure_policy(
    relative_path, class_name, field, drop_name
):
    calls = []
    error = RuntimeError("attribute read witness")
    owner, namespace = _handle_finalizer_class(
        relative_path, class_name, drop_name, calls.append
    )

    class RejectReads(owner):
        reject = True

        def __getattribute__(self, name):
            if name == field and object.__getattribute__(self, "reject"):
                raise error
            return object.__getattribute__(self, name)

    instance = RejectReads()
    object.__setattr__(instance, field, 73)
    namespace.clear()
    if (relative_path, class_name) in _SUPPRESSED_ATTRIBUTE_READS:
        instance.__del__()
    else:
        with pytest.raises(RuntimeError) as raised:
            instance.__del__()
        assert raised.value is error
    assert calls == []
    instance.reject = False
    instance.__del__()
    assert calls == [73]


def test_native_cleanup_family_has_behavioral_coverage_and_no_live_global_intrinsic_reads():
    root = Path(__file__).resolve().parents[1] / "src/molt/stdlib"
    rows = []
    violations = []
    for p in root.rglob("*.py"):
        tree = ast.parse(p.read_text(encoding="utf-8"))
        nodes = list(ast.walk(tree))
        bindings = set()
        aliases = {}
        for node in nodes:
            if isinstance(node, ast.Assign):
                targets = [
                    target.id for target in node.targets if isinstance(target, ast.Name)
                ]
                value = node.value
                if (
                    isinstance(value, ast.Call)
                    and value.args
                    and isinstance(value.args[0], ast.Constant)
                    and isinstance(value.args[0].value, str)
                    and value.args[0].value.startswith("molt_")
                ):
                    bindings.update(targets)
                elif isinstance(value, ast.Name):
                    aliases.setdefault(value.id, []).extend(targets)
            elif isinstance(node, ast.ImportFrom):
                bindings.update(
                    name.asname or name.name
                    for name in node.names
                    if name.name.startswith(("_molt_", "_MOLT_"))
                )
        pending = list(bindings)
        while pending:
            source = pending.pop()
            for target in aliases.get(source, ()):
                if target not in bindings:
                    bindings.add(target)
                    pending.append(target)
        for cl in nodes:
            if not isinstance(cl, ast.ClassDef):
                continue
            methods = {n.name: n for n in cl.body if isinstance(n, ast.FunctionDef)}
            if "__del__" not in methods:
                continue
            todo = ["__del__"]
            seen = set()
            native = False
            while todo:
                name = todo.pop()
                if name in seen:
                    continue
                seen.add(name)
                f = methods[name]
                native |= any(
                    isinstance(n, ast.Name) and n.id in bindings for n in ast.walk(f)
                )
                for stmt in f.body:
                    for n in ast.walk(stmt):
                        if (
                            isinstance(n, ast.Name)
                            and isinstance(n.ctx, ast.Load)
                            and n.id in bindings
                        ):
                            violations.append(
                                (
                                    str(p.relative_to(root)),
                                    cl.name,
                                    name,
                                    n.id,
                                    n.lineno,
                                )
                            )
                        if (
                            isinstance(n, ast.Call)
                            and isinstance(n.func, ast.Attribute)
                            and isinstance(n.func.value, ast.Name)
                            and n.func.value.id == "self"
                            and n.func.attr in methods
                        ):
                            todo.append(n.func.attr)
            if native:
                rows.append((str(p.relative_to(root)), cl.name))
    # File/fd/flush protocols without intrinsic drops are outside this
    # census; their absence is not a claim of conformance.
    behavioral_owners = {row[:2] for row in _HANDLE_FINALIZERS}
    behavioral_owners.update(row[:2] for row in _CLOSE_DROP_OWNERS)
    managed_owners = set(_MANAGED_NATIVE_OWNERS)
    assert managed_owners.isdisjoint(behavioral_owners)
    assert managed_owners.isdisjoint(rows)
    assert set(rows) == behavioral_owners
    assert not violations
