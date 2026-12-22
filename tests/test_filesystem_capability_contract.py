"""Molt's posix and _io must carry a runtime refusal through CPython's Lib whole.

This is a wiring check. It runs the pinned Lib of the interpreter that runs
pytest, on the host, over src/molt/stdlib/posix.py and _io.py with stub
intrinsics. It proves neither the runtime's refusal nor what a 3.15 program
sees: pathlib's exists, is_dir and is_file raise a denial on 3.12 and answer
False on 3.15. The compiled programs fs_capability_no_host_answer.py and
fs_capability_write_leaves_nothing.py in tests/differential/basic test the
runtime's refusals. No 3.15 program tests os and pathlib yet (HF-1357).
"""

from __future__ import annotations

import ast
import builtins
import errno
import importlib.machinery
import importlib.util
import os
import io
import logging
import platform
import threading
from collections.abc import Callable, Mapping, Sequence
from pathlib import Path
import sys
from types import ModuleType, SimpleNamespace
from typing import IO

import pytest
from molt.stdlib_sources import upstream_lib
from tests.module_isolation import forget_module
from tests.process_guard_common import ModuleView
from tests.stdlib_intrinsic_registry import (
    intrinsic_registry,
    bind_struct_sequence_module,
    struct_sequence_intrinsics,
)

ROOT = Path(__file__).resolve().parents[1]
STDLIB = ROOT / "src/molt/stdlib"
LIB = str(upstream_lib(ROOT, platform.python_version()))


def _unused(*args: object, **kwargs: object) -> None:
    pytest.fail(f"unexpected intrinsic call: {args!r}")


UPSTREAM = {
    "genericpath",
    "io",
    "logging",
    "ntpath",
    "os",
    "pathlib",
    "posixpath",
    "shutil",
    "urllib",
    "zipfile",
}


class _PrivateLib:
    """Pinned modules that import each other, and never enter sys.modules.

    The memory guard of the test session runs in a thread of this process and
    imports io whenever it opens its lock. It must keep the host's modules.
    """

    def __init__(self, provided: Mapping[str, ModuleType]) -> None:
        private_sys = ModuleType("sys")
        vars(private_sys).update(vars(sys))
        self.modules: dict[str, ModuleType] = {**provided, "sys": private_sys}
        # os publishes os.path through sys.modules.
        setattr(private_sys, "modules", self.modules)
        self.builtins = {**vars(builtins), "__import__": self.import_module}

    def load(self, name: str) -> ModuleType:
        if name in self.modules:
            return self.modules[name]
        parent, _, leaf = name.rpartition(".")
        path = list(self.load(parent).__path__) if parent else [LIB]
        spec = importlib.machinery.PathFinder.find_spec(name, path)
        if spec is None or spec.origin is None:
            raise ModuleNotFoundError(f"No module named {name!r}", name=name)
        module = importlib.util.module_from_spec(spec)
        vars(module)["__builtins__"] = self.builtins
        self.modules[name] = module
        source = Path(spec.origin).read_text(encoding="utf-8")
        exec(compile(source, spec.origin, "exec"), vars(module))
        if parent:
            setattr(self.modules[parent], leaf, module)
        return module

    def import_module(
        self,
        name: str,
        globals: Mapping[str, object] | None = None,
        locals: Mapping[str, object] | None = None,
        fromlist: Sequence[str] | None = (),
        level: int = 0,
    ) -> ModuleType:
        if level:
            package = str((globals or {})["__package__"])
            name = importlib.util.resolve_name("." * level + name, package)
        top = name.partition(".")[0]
        if name not in self.modules and top not in UPSTREAM:
            return builtins.__import__(name, globals, locals, fromlist or (), 0)
        module = self.load(name)
        if not fromlist:
            return self.load(top)
        for item in fromlist:
            if (
                item != "*"
                and hasattr(module, "__path__")
                and not hasattr(module, item)
            ):
                self.load(f"{name}.{item}")
        return module


class _Constants:
    """posix.py unpacks slices of one vector whose length is the target's."""

    def __getitem__(self, span: slice) -> tuple[int, ...]:
        return (0,) * (span.stop - span.start)


def _provider(
    name: str,
    behavior: Mapping[str, Callable[..., object]],
    version: tuple[int, int] | None = None,
) -> ModuleType:
    """Execute Molt's own native binding module over the given intrinsics."""
    source = STDLIB / f"{name}.py"
    required = {
        node.args[0].value
        for node in ast.walk(ast.parse(source.read_text(encoding="utf-8")))
        if isinstance(node, ast.Call)
        and isinstance(node.func, ast.Name)
        and node.func.id == "_require_intrinsic"
        and isinstance(node.args[0], ast.Constant)
    }
    selected = {**dict.fromkeys(required, _unused), **behavior}
    spec = importlib.util.spec_from_file_location(name, source)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    view = bind_struct_sequence_module(module, selected)
    if version is not None:
        # Only this module sees the version; the process keeps its own sys.
        assert view is not None
        view.version_info = version
    # The provider resolves some entries at each call, so they stay bound.
    with intrinsic_registry(selected):
        spec.loader.exec_module(module)
    bound = module.__dict__.get("_require_intrinsic")
    if bound is not None:
        module._require_intrinsic = selected.__getitem__
    return module


def _upstream(
    behavior: Mapping[str, Callable[..., object]],
    *names: str,
    opened: Callable[..., object] | None = None,
    version: tuple[int, int] | None = None,
) -> list[ModuleType]:
    """Pinned CPython modules over Molt's posix and _io, private to one test.

    Every intrinsic a test does not name fails when it is called, so a denial
    can only come from the entry the test denies.
    """
    host_io = importlib.import_module("_io")
    host_posix = importlib.import_module("posix")
    defaults = {
        **struct_sequence_intrinsics(),
        "molt_function_set_builtin": lambda function: None,
        "molt_os_posix_constants": _Constants,
        "molt_os_sysconf_names": lambda: {},
        "molt_os_create_environ": lambda: {},
        "molt_os_fspath": os.fspath,
        "molt_path_normpath": os.path.normpath,
        "molt_io_class": lambda name: getattr(host_io, name),
        "molt_builtin_class_lookup": lambda name: getattr(host_io, name),
        "molt_io_default_buffer_size": lambda: host_io.DEFAULT_BUFFER_SIZE,
        "molt_io_text_encoding": host_io.text_encoding,
    }
    posix = _provider("posix", {**defaults, **behavior}, version)
    for name in filter(str.isupper, dir(posix)):
        setattr(posix, name, getattr(host_posix, name, 0))
    native_io = _provider("_io", {**defaults, **behavior})
    for name in vars(host_io).keys() - vars(native_io).keys():
        setattr(native_io, name, getattr(host_io, name))
    if opened is not None:
        setattr(native_io, "open", opened)
    library = _PrivateLib({"posix": posix, "_io": native_io})
    return [library.load(name) for name in names]


def _denying(
    denial: BaseException, calls: list[tuple[tuple[object, ...], dict[str, object]]]
) -> Callable[..., object]:
    def denied(*args: object, **kwargs: object) -> object:
        calls.append((args, kwargs))
        raise denial

    return denied


# The host's own metadata and rename calls, for cases that touch real files.
HOST_FILES = {
    "molt_os_stat": os.stat,
    "molt_os_lstat": os.lstat,
    "molt_os_getcwd": os.getcwd,
    "molt_os_getpid": os.getpid,
    "molt_os_rename": os.rename,
    "molt_path_unlink": os.unlink,
}


ZIPFILE_HOOKS = (
    "molt_capabilities_require",
    "molt_deflate_raw",
    "molt_inflate_raw",
    "molt_zipfile_build_zip64_extra",
    "molt_zipfile_crc32",
    "molt_zipfile_normalize_member_path",
    "molt_zipfile_parse_central_directory",
    "molt_zipfile_path_implied_dirs",
    "molt_zipfile_path_is_child",
    "molt_zipfile_path_resolve_dir",
    "molt_zipfile_path_translate_glob",
)

LOGGING_HOOKS = (
    "molt_capabilities_require",
    "molt_logging_add_level_name",
    "molt_logging_filter_check",
    "molt_logging_get_level_name",
    "molt_logging_handler_close",
    "molt_logging_handler_drop",
    "molt_logging_handler_flush",
    "molt_logging_handler_new",
    "molt_logging_handler_set_level",
    "molt_logging_level_to_int",
    "molt_logging_logger_add_handler",
    "molt_logging_logger_drop",
    "molt_logging_logger_get_effective_level",
    "molt_logging_logger_is_enabled_for",
    "molt_logging_logger_new",
    "molt_logging_logger_remove_handler",
    "molt_logging_logger_set_level",
    "molt_logging_shutdown",
    "molt_rlock_acquire",
    "molt_rlock_drop",
    "molt_rlock_locked",
    "molt_rlock_new",
    "molt_rlock_release",
    "molt_thread_current_ident",
)


@pytest.mark.parametrize("parents", [False, True])
def test_pathlib_mkdir_preserves_selected_operation_denial(parents: bool) -> None:
    calls = []
    denial = PermissionError("missing [fs.write] capabilities")

    def absent(*args: object) -> object:
        raise FileNotFoundError(errno.ENOENT, "absent")

    (pathlib,) = _upstream(
        {"molt_os_mkdir": _denying(denial, calls), "molt_os_stat": absent}, "pathlib"
    )
    path = pathlib.Path("/tmp/selected")
    with pytest.raises(PermissionError) as caught:
        path.mkdir(parents=parents, mode=0o700, exist_ok=True)
    assert caught.value is denial
    # pathlib creates parents itself, after a missing parent alone.
    assert calls == [((path, 0o700), {})]


@pytest.mark.parametrize("mode,attempts", [("r", ["rb"]), ("w", ["w+b", "wb"])])
def test_zipfile_preserves_complete_selected_open_denial(
    mode: str, attempts: list[str]
) -> None:
    denial = PermissionError(
        "missing [fs.read, fs.tmp.read] capabilities"
        if mode == "r"
        else "missing [fs.write, fs.tmp.write] capabilities"
    )
    calls = []
    (zipfile,) = _upstream({}, "zipfile", opened=_denying(denial, calls))
    with pytest.raises(PermissionError) as caught:
        zipfile.ZipFile("/tmp/selected.zip", mode)
    assert caught.value is denial
    # zipfile retries a refused read-write open as a plain write.
    assert calls == [(("/tmp/selected.zip", attempt), {}) for attempt in attempts]


def _logging_modules(*names: str) -> tuple[ModuleType, ...]:
    logging_module, *rest = _upstream(HOST_FILES, "logging", *names)
    # The import registers a shutdown for the process; a test's copy has none.
    logging_module.atexit.unregister(logging_module.shutdown)
    return logging_module, *rest


def _logging_module(monkeypatch: pytest.MonkeyPatch) -> ModuleType:
    return _logging_modules()[0]


@pytest.mark.parametrize("mode", ["r", "a", "r+"])
def test_filehandler_preserves_complete_selected_open_denial(monkeypatch, mode):
    module = _logging_module(monkeypatch)
    handler = module.FileHandler("/tmp/selected.log", mode=mode, delay=True)
    previous_stream = handler.stream
    denial = PermissionError("complete selected operation refusal")
    calls = []

    def reject(*args, **kwargs):
        calls.append((args, kwargs))
        raise denial

    monkeypatch.setattr(handler, "_builtin_open", reject)
    with pytest.raises(PermissionError) as caught:
        handler._open()
    assert caught.value is denial
    assert calls == [
        (
            ("/tmp/selected.log", mode),
            {"encoding": io.text_encoding(None), "errors": None},
        )
    ]
    assert handler.stream is previous_stream


# Control flow oracle: pinned CPython 3.12 logging.StreamHandler/FileHandler.
# The file and StringIO operations below are real host I/O; only unrelated
# record/handler allocation and synchronization intrinsics are supplied.
@pytest.mark.parametrize("delay", [False, True])
def test_filehandler_readonly_emission_cannot_mutate(monkeypatch, tmp_path, delay):
    module = _logging_module(monkeypatch)
    path = tmp_path / "readonly.log"
    path.write_bytes(b"original\n")
    handler = module.FileHandler(path, mode="r", delay=delay)
    errors = []
    handler.format = lambda record: "forbidden"
    handler.handleError = lambda record: errors.append(sys.exc_info()[1])
    assert (handler.stream is None) is delay
    try:
        handler.emit(SimpleNamespace())
        assert len(errors) == 1
        assert isinstance(errors[0], io.UnsupportedOperation)
        assert path.read_bytes() == b"original\n"
    finally:
        handler.close()


@pytest.mark.parametrize("delay", [False, True])
def test_filehandler_persistent_stream_and_closed_write_mode(
    monkeypatch, tmp_path, delay
):
    module = _logging_module(monkeypatch)
    path = tmp_path / "output.log"
    handler = module.FileHandler(path, mode="w", delay=delay)
    assert path.exists() is (not delay)
    seen = []

    def format_record(record):
        seen.append(record.msg)
        return "custom:" + record.msg

    handler.format = format_record
    handler.terminator = "|"
    handler.emit(SimpleNamespace(msg="one"))
    stream = handler.stream
    handler.emit(SimpleNamespace(msg="two"))
    assert handler.stream is stream
    assert path.read_bytes() == b"custom:one|custom:two|"
    handler.close()
    assert stream.closed and handler.stream is None and handler._closed
    handler.emit(SimpleNamespace(msg="after close"))
    assert seen == ["one", "two"]
    assert path.read_bytes() == b"custom:one|custom:two|"


def test_delayed_filehandler_emit_preserves_open_denial_without_mutation(
    monkeypatch, tmp_path
):
    module = _logging_module(monkeypatch)
    path = tmp_path / "denied.log"
    path.write_bytes(b"keep")
    handler = module.FileHandler(path, mode="w", delay=True)
    denial = PermissionError("missing fs.write, mount.write")
    calls = []

    def reject(*args, **kwargs):
        calls.append((args, kwargs))
        raise denial

    handler.format = lambda record: pytest.fail("formatted before denied open")
    handler.handleError = lambda record: pytest.fail("open denial was swallowed")
    monkeypatch.setattr(handler, "_builtin_open", reject)
    with pytest.raises(PermissionError) as caught:
        handler.emit(SimpleNamespace())
    assert caught.value is denial
    assert calls == [
        ((str(path), "w"), {"encoding": io.text_encoding(None), "errors": None})
    ]
    assert handler.stream is None
    assert path.read_bytes() == b"keep"
    handler.close()


def test_streamhandler_uses_selected_stream_formatter_terminator_and_filter(
    monkeypatch,
):
    module = _logging_module(monkeypatch)
    stream = io.StringIO()
    handler = module.StreamHandler(stream)
    formatted = []

    def format_record(record):
        formatted.append(record.msg)
        return record.msg.upper()

    handler.formatter = SimpleNamespace(format=format_record)
    handler.terminator = "!"
    handler.addFilter(SimpleNamespace(filter=lambda record: record.msg != "blocked"))
    assert not handler.handle(SimpleNamespace(msg="blocked"))
    assert handler.handle(SimpleNamespace(msg="allowed"))
    assert formatted == ["allowed"]
    assert stream.getvalue() == "ALLOWED!"
    handler.close()
    assert not stream.closed


@pytest.mark.parametrize("stage", ["format", "write", "flush"])
@pytest.mark.parametrize("error_type", [ValueError, RecursionError])
def test_streamhandler_emission_error_protocol(monkeypatch, stage, error_type):
    module = _logging_module(monkeypatch)
    error = error_type(stage)
    seen = []

    def fail(*args):
        raise error

    class Stream(io.StringIO):
        def write(self, text):
            if stage == "write":
                fail()
            return super().write(text)

        def flush(self):
            if stage == "flush":
                fail()
            return super().flush()

    stream = Stream()
    handler = module.StreamHandler(stream)
    handler.format = fail if stage == "format" else lambda record: "message"
    handler.handleError = lambda record: seen.append(sys.exc_info()[1])
    record = SimpleNamespace()
    if error_type is RecursionError:
        with pytest.raises(RecursionError) as caught:
            handler.handle(record)
        assert caught.value is error
        assert seen == []
    else:
        assert handler.handle(record)
        assert seen == [error]
    # A different thread can acquire the actual reentrant lock after failure.
    acquired = []

    def acquire_from_thread():
        acquired.append(handler.lock.acquire(False))
        if acquired[-1]:
            handler.lock.release()

    thread = threading.Thread(target=acquire_from_thread)
    thread.start()
    thread.join()
    assert acquired == [True]
    handler.close()


def test_filehandler_close_failure_still_retires_handler(monkeypatch, tmp_path):
    module = _logging_module(monkeypatch)
    handler = module.FileHandler(tmp_path / "unused", delay=True)
    handler.set_name("selected")
    error = OSError("flush failed")

    class Stream(io.StringIO):
        def flush(self):
            raise error

    stream = Stream()
    handler.stream = stream
    with pytest.raises(OSError) as caught:
        handler.close()
    assert caught.value is error
    assert stream.closed and handler.stream is None and handler._closed
    assert "selected" not in module._handlers
    handler.close()


def test_streamhandler_handleerror_respects_raiseexceptions(monkeypatch):
    module = _logging_module(monkeypatch)
    stream = io.StringIO()
    stream.close()
    handler = module.StreamHandler(stream)
    handler.format = lambda record: "message"
    monkeypatch.setattr(module, "raiseExceptions", False)
    monkeypatch.setattr(module, "traceback", SimpleNamespace(print_exception=_unused))
    handler.emit(SimpleNamespace())
    handler.close()


def _logging_handlers_module(monkeypatch):
    return _logging_modules("logging.handlers")


def test_loading_molt_logging_handlers_leaves_sys_modules_as_found(
    monkeypatch,
) -> None:
    """Whether or not the host had imported logging's submodules, a test that
    loads Molt's leaves none of its modules behind."""
    for key in ("logging.handlers", "logging.config"):
        forget_module(monkeypatch, key)
    real_logging = sys.modules["logging"]
    with pytest.MonkeyPatch.context() as patch:
        _logging_handlers_module(patch)
    assert sys.modules["logging"] is real_logging
    assert "logging.handlers" not in sys.modules
    assert "logging.config" not in sys.modules


def test_logging_handlers_use_normal_package_identity(monkeypatch):
    module = _logging_module(monkeypatch)
    assert "handlers" not in vars(module)
    assert "handlers" not in module.__all__
    assert not any(
        name in vars(module)
        for name in (
            "BaseRotatingHandler",
            "TimedRotatingFileHandler",
            "QueueHandler",
            "QueueListener",
        )
    )
    module, handlers, config = _logging_modules("logging.handlers", "logging.config")
    assert handlers is module.handlers
    assert handlers.__file__ == str(Path(LIB, "logging/handlers.py"))
    assert config.logging is module
    assert handlers.RotatingFileHandler.__module__ == "logging.handlers"


def test_filehandler_retains_path_open_and_encoding_errors(monkeypatch, tmp_path):
    module = _logging_module(monkeypatch)
    monkeypatch.chdir(tmp_path)
    handler = module.FileHandler(
        Path("relative.log"), encoding="ascii", errors="backslashreplace", delay=True
    )
    assert handler.baseFilename == str(tmp_path / "relative.log")
    assert handler.errors == "backslashreplace"
    captured_open = handler._builtin_open
    monkeypatch.setattr(
        module,
        "open",
        lambda *args, **kwargs: pytest.fail("replaced open used"),
        raising=False,
    )
    (tmp_path / "elsewhere").mkdir()
    monkeypatch.chdir(tmp_path / "elsewhere")
    handler.format = lambda record: "caf\N{LATIN SMALL LETTER E WITH ACUTE}"
    try:
        handler.emit(SimpleNamespace())
        assert handler._builtin_open is captured_open
        assert (tmp_path / "relative.log").read_bytes() == b"caf\\xe9\n"
    finally:
        handler.close()


def test_rotating_uses_position_without_seeking_and_skips_empty_format(
    monkeypatch, tmp_path
):
    _, handlers = _logging_handlers_module(monkeypatch)
    handler = handlers.RotatingFileHandler(
        tmp_path / "position", maxBytes=5, delay=True
    )
    events = []

    class Stream:
        position = 0

        def tell(self):
            events.append("tell")
            return self.position

        def seek(self, *args):
            pytest.fail("rollover must not seek to end")

        def flush(self):
            pass

        def close(self):
            pass

    stream = Stream()
    handler.stream = stream
    handler.format = lambda record: events.append("format") or "abcd"
    assert not handler.shouldRollover(SimpleNamespace())
    assert events == ["tell"]
    stream.position = 1
    assert handler.shouldRollover(SimpleNamespace())
    assert events == ["tell", "tell", "format"]
    handler.maxBytes = 0
    assert not handler.shouldRollover(SimpleNamespace())
    assert events == ["tell", "tell", "format"]
    handler.close()


@pytest.mark.parametrize("stage", ["open", "format", "namer", "rotator"])
def test_rotating_forwards_original_failure_once(monkeypatch, tmp_path, stage):
    _, handlers = _logging_handlers_module(monkeypatch)
    path = tmp_path / "failure.log"
    path.write_text("prior\n", encoding="utf-8")
    handler = handlers.RotatingFileHandler(path, maxBytes=1, backupCount=1, delay=True)
    error = OSError("rotation refusal")
    seen = []

    def reject(*args, **kwargs):
        raise error

    handler.format = lambda record: "next"
    handler.handleError = lambda record: seen.append(sys.exc_info()[1])
    if stage == "open":
        handler._builtin_open = reject
    elif stage == "format":
        handler.format = reject
    else:
        setattr(handler, stage, reject)
    handler.emit(SimpleNamespace())
    assert seen == [error]
    assert path.read_text(encoding="utf-8") == "prior\n"
    assert not (tmp_path / "failure.log.1").exists()
    handler.close()


def test_timed_constructor_uses_same_path_errors_and_delay_owner(monkeypatch, tmp_path):
    _, handlers = _logging_handlers_module(monkeypatch)

    class PathLike:
        def __fspath__(self):
            return str(tmp_path / "timed.log")

        def __str__(self):
            raise AssertionError("PathLike must use fspath")

    handler = handlers.TimedRotatingFileHandler(
        PathLike(), when="S", encoding="ascii", errors="backslashreplace", delay=True
    )
    assert handler.errors == "backslashreplace"
    assert handler.encoding == "ascii"
    assert handler.stream is None
    handler.doRollover()
    assert handler.stream is None
    assert not (tmp_path / "timed.log").exists()
    handler.close()


def test_rotating_refuses_nonregular_rollover_after_format(monkeypatch, tmp_path):
    _, handlers = _logging_handlers_module(monkeypatch)
    handler = handlers.RotatingFileHandler(tmp_path, maxBytes=1, delay=True)
    events = []
    handler.stream = SimpleNamespace(tell=lambda: 1)
    handler.format = lambda record: events.append("format") or "message"
    try:
        assert handler.shouldRollover(SimpleNamespace()) is False
        assert events == ["format"]
    finally:
        handler.stream = None
        handler.close()


def test_handler_default_formatter_is_shared_without_record_allocations(monkeypatch):
    module = _logging_module(monkeypatch)
    first, second = module.Handler(), module.Handler()
    record = SimpleNamespace(
        getMessage=lambda: "selected", exc_info=None, exc_text=None, stack_info=None
    )
    default = module._defaultFormatter
    monkeypatch.setattr(module.Formatter, "__init__", _unused)
    try:
        assert first.format(record) == second.format(record) == "selected"
        assert module._defaultFormatter is default
        first.formatter = SimpleNamespace(format=lambda record: "explicit")
        assert first.format(record) == "explicit"
        assert second.format(record) == "selected"
    finally:
        first.close()
        second.close()


def test_logging_record_and_formatter_share_live_python_fields(monkeypatch):
    module = _logging_module(monkeypatch)
    for owner in (logging, module):
        record = owner.LogRecord("live", owner.INFO, "fixture", 1, "old", (), None)
        record.msg, record.args = "updated %s", ("value",)
        record.custom = "extra"
        for style, fmt in (
            ("%", "%(custom)s:%(message)s"),
            ("{", "{custom}:{message}"),
            ("$", "$custom:$message"),
        ):
            formatter = owner.Formatter(fmt, style=style)
            assert formatter.format(record) == "extra:updated value"
            assert record.message == "updated value"
        record.msg, record.args = "%(value)s", ({"value": "mapping"},)
        # A mapping passed as the sole constructor argument is unwrapped.
        mapped = owner.LogRecord(
            "live", owner.INFO, "fixture", 1, "%(value)s", ({"value": "mapping"},), None
        )
        assert mapped.getMessage() == "mapping"
        record.args = {"value": "edited mapping"}
        assert record.getMessage() == "edited mapping"
        record.msg, record.args = None, ()
        assert record.getMessage() == "None"
        with pytest.raises(ValueError, match="Formatting field not found in record"):
            owner.Formatter("%(missing)s").format(record)


def test_logging_record_defers_message_callbacks_and_preserves_failure(monkeypatch):
    module = _logging_module(monkeypatch)
    for owner in (logging, module):
        calls = []
        failure = ValueError("message callback")

        class Message:
            def __str__(self):
                calls.append("str")
                raise failure

        record = owner.LogRecord("live", owner.INFO, "fixture", 1, Message(), (), None)
        assert calls == []
        with pytest.raises(ValueError) as caught:
            owner.Formatter().format(record)
        assert caught.value is failure
        assert calls == ["str"]


def test_logging_record_owns_supplied_process_metadata_without_native_snapshot(
    monkeypatch,
):
    module = _logging_module(monkeypatch)
    calls = []

    def getpid():
        calls.append("getpid")
        return 73

    monkeypatch.setattr(module, "os", ModuleView(os, getpid=getpid))
    for enabled, expected, count in ((True, 73, 1), (False, None, 1)):
        module.logProcesses = enabled
        record = module.LogRecord(
            "metadata", module.INFO, "fixture", 1, "msg", (), None
        )
        assert record.process == expected
        assert module.Formatter("%(process)s").format(record) == str(expected)
        assert len(calls) == count
        assert not hasattr(record, "_handle")


def test_logging_formatter_time_uses_current_fields_and_selected_converter(monkeypatch):
    module = _logging_module(monkeypatch)
    for owner in (logging, module):
        record = owner.LogRecord("time", owner.INFO, "fixture", 1, "msg", (), None)
        record.created, record.msecs = 0, 7
        formatter = owner.Formatter("%(asctime)s:%(message)s")
        calls = []

        def converter(value):
            calls.append(value)
            return (2001, 2, 3, 4, 5, 6, 5, 34, 0)

        formatter.converter = converter
        assert formatter.format(record) == "2001-02-03 04:05:06,007:msg"
        record.created = 91
        formatter.default_time_format = "%H:%M"
        formatter.default_msec_format = None
        assert formatter.format(record) == "04:05:msg"
        assert formatter.formatTime(record, "%Y") == "2001"
        assert calls == [0, 91, 91]


def test_pathlib_text_methods_use_selected_open_and_preserve_failure_order(
    tmp_path: Path,
) -> None:
    calls = []

    def selected_open(
        path: str,
        mode: str = "r",
        buffering: int = -1,
        encoding: str | None = None,
        errors: str | None = None,
        newline: str | None = None,
    ) -> IO[str] | IO[bytes]:
        calls.append((mode, encoding, errors, newline))
        return open(path, mode, buffering, encoding, errors, newline)

    (pathlib,) = _upstream(HOST_FILES, "pathlib", opened=selected_open)
    target = tmp_path / "text.txt"
    path = pathlib.Path(str(target))
    assert path.write_text("caf\xe9\n", encoding="latin-1", newline="\r\n") == 5
    assert target.read_bytes() == b"caf\xe9\r\n"
    assert path.read_text(encoding="latin-1") == "caf\xe9\n"
    assert calls == [("w", "latin-1", None, "\r\n"), ("r", "latin-1", None, None)]
    with pytest.raises(TypeError, match="data must be str"):
        path.write_text(42, encoding="utf-8")
    assert len(calls) == 2
    assert target.read_bytes() == b"caf\xe9\r\n"
    with pytest.raises(LookupError):
        path.write_text("replacement", encoding="molt-invalid-codec")
    assert target.read_bytes() == b""
    missing = pathlib.Path(str(tmp_path / "missing"))
    with pytest.raises(FileNotFoundError):
        missing.read_text(encoding="molt-invalid-codec")


def _os_module(monkeypatch, behavior):
    return _upstream(behavior, "os")[0]


@pytest.mark.parametrize(
    "operation,intrinsic,kwargs,arguments,answer",
    [
        ("path.exists", "molt_os_stat", {}, (), False),
        ("path.isdir", "molt_os_stat", {}, (), False),
        ("path.isfile", "molt_os_stat", {}, (), False),
        ("path.islink", "molt_os_lstat_at", {}, (None,), False),
        ("readlink", "molt_os_readlink_at", {}, (), None),
        ("readlink", "molt_os_readlink_at", {"dir_fd": 7}, (), None),
        ("stat", "molt_os_stat", {}, (), None),
        ("stat", "molt_os_lstat", {"follow_symlinks": False}, (), None),
        ("stat", "molt_os_stat_at", {"dir_fd": 7}, (7, True), None),
        ("lstat", "molt_os_lstat_at", {}, (None,), None),
        ("lstat", "molt_os_lstat_at", {"dir_fd": 7}, (7,), None),
        ("fstat", "molt_os_fstat", {}, (), None),
    ],
)
def test_os_metadata_uses_one_selected_runtime_admission(
    monkeypatch: pytest.MonkeyPatch,
    operation: str,
    intrinsic: str,
    kwargs: dict[str, object],
    arguments: tuple[object, ...],
    answer: bool | None,
) -> None:
    # The runtime selects the mount after fspath and reports the complete grant
    # set, once, for the path as given.
    refusal = PermissionError(
        "missing [fs.read] capabilities"
        if operation == "fstat"
        else "missing [fs.read, fs.tmp.read] capabilities"
    )
    path = 7 if operation == "fstat" else b"/tmp/raw/\xff"
    seen = []
    module = _os_module(monkeypatch, {intrinsic: _denying(refusal, seen)})
    owner = module.path if operation.startswith("path.") else module
    query = getattr(owner, operation.split(".")[-1])
    if answer is None:
        with pytest.raises(PermissionError) as caught:
            query(path, **kwargs)
        assert caught.value is refusal
    else:
        # genericpath answers False for every OSError, a refusal included.
        assert query(path, **kwargs) is answer
    native = kwargs if operation == "readlink" else {}
    assert seen == [((path, *arguments), native)]


@pytest.mark.parametrize(
    "method,intrinsic",
    [
        ("exists", "molt_os_stat"),
        ("is_dir", "molt_os_stat"),
        ("is_file", "molt_os_stat"),
        ("is_symlink", "molt_os_lstat"),
        ("readlink", "molt_os_readlink_at"),
        ("stat", "molt_os_stat"),
        ("lstat", "molt_os_lstat"),
    ],
)
def test_pathlib_metadata_preserves_selected_mount_denial(
    method: str, intrinsic: str
) -> None:
    refusal = PermissionError("missing [fs.read, fs.bundle.read] capabilities")
    seen = []
    (pathlib,) = _upstream({intrinsic: _denying(refusal, seen)}, "pathlib")
    path = pathlib.Path("/bundle/selected")
    with pytest.raises(PermissionError) as caught:
        getattr(path, method)()
    assert caught.value is refusal
    assert seen == [((path,), {})]


@pytest.mark.parametrize(
    "operation,intrinsic,result",
    [
        ("chdir", "molt_os_chdir", None),
        ("readlink", "molt_os_readlink_at", b"../\xff"),
    ],
)
def test_os_path_facades_preserve_the_runtime_path_protocol(
    monkeypatch, operation, intrinsic, result
):
    class PathLike:
        calls = 0

        def __fspath__(self):
            self.calls += 1
            return b"/raw/\xff"

        def __str__(self):
            pytest.fail("path protocol was replaced by str")

    path = PathLike()
    seen = []

    def runtime(value):
        seen.append(value)
        assert os.fspath(value) == b"/raw/\xff"
        return result

    module = _os_module(monkeypatch, {intrinsic: runtime})
    assert getattr(module, operation)(path) == result
    assert seen == [path]
    assert path.calls == 1


@pytest.mark.parametrize(
    "operation,intrinsic,extra",
    [
        ("access", "molt_os_access", (4,)),
        ("truncate", "molt_os_truncate", (2,)),
        ("link", "molt_os_link_at", (b"/other/\xfe",)),
        ("readlink", "molt_os_readlink_at", ()),
        ("utime", "molt_os_utime_at", ()),
    ],
)
def test_os_path_facades_preserve_bytes_and_keyword_branch_arguments(
    monkeypatch, operation, intrinsic, extra
):
    seen = []
    path = b"/raw/\xff"
    result = b"../\xfe" if operation == "readlink" else True

    def runtime(*args: object, **kwargs: object) -> object:
        seen.append((*args, *kwargs.values()))
        return result

    module = _os_module(monkeypatch, {intrinsic: runtime})
    kwargs = {"dir_fd": 7} if operation == "readlink" else {}
    value = getattr(module, operation)(path, *extra, **kwargs)
    expected = (path, *extra)
    if operation == "readlink":
        expected = (path, 7)
        assert value is result
    elif operation == "utime":
        # Seconds 0 with nanoseconds -1 is the runtime's request for "now".
        expected = (path, None, 0, -1, 0, -1, True)
    elif operation == "link":
        expected = (path, None, *extra, None, True)
    assert seen == [expected]


def test_os_owned_results_preserve_flavor_without_scans_or_copies(monkeypatch):
    class UnscannableList(list):
        def __iter__(self):
            pytest.fail("listdir must return its owned runtime list directly")

    path = b"/raw/\xff"
    names = UnscannableList([b"\xfe"])
    native_stat = os.stat_result(
        tuple(range(10)), {"st_atime": 70.25, "st_atime_ns": 70_250_000_001}
    )
    stat_calls = []

    def metadata(*args):
        stat_calls.append(args)
        return native_stat

    module = _os_module(
        monkeypatch,
        {
            **dict.fromkeys(
                (
                    "molt_os_stat",
                    "molt_os_lstat",
                    "molt_os_fstat",
                    "molt_os_stat_at",
                    "molt_os_lstat_at",
                ),
                metadata,
            ),
            "molt_os_listdir": lambda value: names,
            "molt_os_create_environ": lambda: {b"SELECTED": b"value"},
            "molt_env_unsetenv": lambda key: None,
        },
    )
    assert module.listdir(path) is names
    assert module.environ.copy() == {"SELECTED": "value"}
    assert module.environ.popitem() == ("SELECTED", "value")
    # One acquisition returns the native record itself, including fields beyond
    # its visible tuple. A DirEntry that is not a symlink acquires once and
    # serves stat() and lstat() from that record (posixmodule.c
    # DirEntry_get_stat).
    entry = module.DirEntry(b"entry", path, False, True, False)
    for query, expected in (
        (lambda: module.stat(path), [(path,)]),
        (lambda: module.stat(path, follow_symlinks=False), [(path,)]),
        (lambda: module.stat(path, dir_fd=7), [(path, 7, True)]),
        (
            lambda: module.stat(path, dir_fd=7, follow_symlinks=False),
            [(path, 7, False)],
        ),
        (lambda: module.lstat(path), [(path, None)]),
        (lambda: module.lstat(path, dir_fd=7), [(path, 7)]),
        (lambda: module.fstat(7), [(7,)]),
        (entry.stat, [(path, None)]),
        (lambda: entry.stat(follow_symlinks=False), []),
        (entry.stat, []),
    ):
        before = len(stat_calls)
        assert query() is native_stat
        assert stat_calls[before:] == expected
    assert native_stat[7] == 7 and native_stat.st_atime == 70.25
    assert native_stat.st_atime_ns == 70_250_000_001


@pytest.mark.parametrize("path", [b"/raw/\xff", "/raw/\udcff"])
def test_os_directory_entries_and_walk_keep_runtime_path_flavor(monkeypatch, path):
    name = b"\xfe" if isinstance(path, bytes) else "\udcfe"
    child = os.path.join(path, name)
    calls = []

    def scandir(value):
        calls.append(value)
        return [(name, child, False, True, False)]

    module = _os_module(monkeypatch, {"molt_os_scandir": scandir})
    (entry,) = module.scandir(path)
    assert entry.name is name
    assert entry.path is child
    assert os.fspath(entry) is child
    assert entry.is_file() and not entry.is_dir() and not entry.is_symlink()
    ((top, directories, files),) = module.walk(path, topdown=False, followlinks=True)
    assert top is path and directories == [] and files == [name]
    assert calls == [path, path]


@pytest.mark.parametrize(
    "operation,intrinsic",
    [
        ("listdir", "molt_os_listdir"),
        ("scandir", "molt_os_scandir"),
        ("walk", "molt_os_scandir"),
        ("snapshot", "molt_os_create_environ"),
    ],
)
def test_os_facades_preserve_runtime_capability_refusals(
    monkeypatch, operation, intrinsic
):
    refusal = PermissionError("selected runtime capability denied")
    module = _os_module(monkeypatch, {intrinsic: _denying(refusal, [])})
    if operation == "walk":
        # os.walk hands an error to `onerror` and yields nothing for the path.
        errors = []
        assert list(module.walk(b"/raw/\xff", onerror=errors.append)) == []
        assert len(errors) == 1 and errors[0] is refusal
        assert list(module.walk(b"/raw/\xff")) == []
        return
    with pytest.raises(PermissionError) as caught:
        if operation == "snapshot":
            module.environ.copy()
        else:
            getattr(module, operation)(b"/raw/\xff")
    assert caught.value is refusal


@pytest.mark.parametrize(
    "grants", [(), ("env.read",), ("env.write",), ("env.read", "env.write")]
)
@pytest.mark.parametrize("operation", ["pop", "popitem", "setdefault", "clear"])
def test_environ_compound_operations_refuse_at_the_first_missing_primitive(
    monkeypatch: pytest.MonkeyPatch, grants: tuple[str, ...], operation: str
) -> None:
    from molt._host_capabilities_generated import OperationId, OPERATION_CAPABILITIES

    storage = {b"A": b"one", b"Z": b"two", b"B": b"three"}
    before = dict(storage)
    process = []

    def require(name):
        required = OPERATION_CAPABILITIES[OperationId(name)]
        missing = [str(cap) for cap in required if str(cap) not in grants]
        if missing:
            raise PermissionError(f"missing [{', '.join(missing)}] for '{name}'")

    def create() -> dict[bytes, bytes]:
        require("env.snapshot")
        return storage

    def put(key, value):
        require("env.putenv")
        process.append(("set", key))

    def unset(key: bytes) -> None:
        require("env.unsetenv")
        process.append(("delete", key))

    module = _os_module(
        monkeypatch,
        {
            "molt_os_create_environ": create,
            "molt_env_putenv": put,
            "molt_env_unsetenv": unset,
        },
    )
    invoke = {
        "pop": lambda: module.environ.pop("A"),
        "popitem": module.environ.popitem,
        "setdefault": lambda: module.environ.setdefault("A", None),
        "clear": module.environ.clear,
    }[operation]
    # setdefault writes only an absent key, so a present one needs no env.write.
    writes = operation != "setdefault"
    refused = (
        "missing [env.read] for 'env.snapshot'"
        if "env.read" not in grants
        else "missing [env.write] for 'env.unsetenv'"
        if writes and "env.write" not in grants
        else None
    )
    if refused is not None:
        with pytest.raises(PermissionError) as error:
            invoke()
        assert str(error.value) == refused
        assert process == [] and storage == before
        return
    assert (
        invoke()
        == {
            "pop": "one",
            "popitem": ("A", "one"),
            "setdefault": "one",
            "clear": None,
        }[operation]
    )
    if not writes and "env.write" not in grants:
        with pytest.raises(PermissionError) as error:
            module.environ.setdefault("NEW", "value")
        assert str(error.value) == "missing [env.write] for 'env.putenv'"
        assert process == [] and storage == before


@pytest.mark.parametrize(
    "proxies", [None, {}, {"http": "http://explicit.invalid:3128"}]
)
def test_urllib_proxy_constructor_captures_route_and_empty_handler_never_reads_environment(
    proxies: dict[str, str] | None,
) -> None:
    denial = PermissionError("missing [env.read] capabilities")
    reads = []
    (request,) = _upstream(
        {"molt_os_create_environ": _denying(denial, reads)}, "urllib.request"
    )
    # Importing os asked once and kept the refusal for the first real read.
    assert len(reads) == 1
    if proxies is None:
        with pytest.raises(PermissionError) as caught:
            request.ProxyHandler(proxies)
        assert caught.value is denial
        environment = {
            b"http_proxy": b"http://captured.invalid:3128",
            b"no_proxy": b"initial.invalid",
        }
        (request,) = _upstream(
            {
                "molt_os_create_environ": lambda: environment,
                "molt_env_putenv": lambda key, value: None,
            },
            "urllib.request",
        )
        handler = request.ProxyHandler(proxies)
        environ = request.os.environ
        environ["http_proxy"] = "http://changed.invalid:3128"
        environ["no_proxy"] = "dynamic.invalid"
        # The route is fixed at construction; the bypass list is read live.
        assert handler.proxies["http"] == "http://captured.invalid:3128"
        assert request.proxy_bypass_environment("dynamic.invalid") is True
        assert request.proxy_bypass_environment("initial.invalid") is False
    else:
        handler = request.ProxyHandler(proxies)
        assert len(reads) == 1
        assert handler.proxies == proxies
        assert hasattr(handler, "http_open") is bool(proxies)


@pytest.mark.parametrize("command", ["selected", b"selected"])
@pytest.mark.parametrize("mode", [os.F_OK, os.F_OK | os.X_OK])
def test_shutil_which_refuses_the_environment_and_finds_nothing_unreadable(
    command: str | bytes, mode: int
) -> None:
    env_denial = PermissionError("missing [env.read] capabilities")
    fs_denial = PermissionError("missing [fs.read] capabilities")
    probes = []
    (shutil,) = _upstream(
        {
            "molt_os_create_environ": _denying(env_denial, []),
            "molt_os_stat": _denying(fs_denial, probes),
        },
        "shutil",
    )
    with pytest.raises(PermissionError) as error:
        shutil.which(command, mode)
    assert error.value is env_denial
    assert probes == []
    # An explicit path needs no environment. os.path.exists answers False for a
    # refused candidate, so which finds nothing and never reaches os.access.
    assert shutil.which(command, mode, path="/first:/second:/first") is None
    expected = ["/first/selected", "/second/selected"]
    if isinstance(command, bytes):
        expected = [os.fsencode(candidate) for candidate in expected]
    assert probes == [((candidate,), {}) for candidate in expected]


def test_os_path_expansion_admission() -> None:
    denial = PermissionError("missing [env.read] capability")
    posixpath, ntpath = _upstream(
        {"molt_os_create_environ": _denying(denial, [])}, "posixpath", "ntpath"
    )
    for function, value in [
        (posixpath.expandvars, "$A"),
        (ntpath.expandvars, "%A%"),
        (posixpath.expandvars, b"$A"),
        (ntpath.expandvars, b"%A%"),
        (posixpath.expanduser, "~"),
        (ntpath.expanduser, "~"),
    ]:
        with pytest.raises(PermissionError) as raised:
            function(value)
        assert raised.value is denial
    for module in (posixpath, ntpath):
        for function in (module.expandvars, module.expanduser):
            for value in ("plain", b"plain"):
                assert function(value) is value


@pytest.mark.parametrize("method", ["glob", "rglob"])
@pytest.mark.parametrize("denied", [False, True])
@pytest.mark.parametrize("pathlike", [False, True])
def test_pathlib_glob_pattern_and_denial(
    tmp_path: Path, method: str, denied: bool, pathlike: bool
) -> None:
    (tmp_path / "leaf.txt").touch()
    denial = PermissionError("fs.read denied")
    seen = []

    class PathPattern(str):
        def __fspath__(self):
            return str(self)

    def rows(path: str) -> list[tuple[object, ...]]:
        seen.append(("scandir", path))
        with os.scandir(path) as entries:
            return [
                (e.name, e.path, e.is_dir(), e.is_file(), e.is_symlink())
                for e in entries
            ]

    (pathlib,) = _upstream(
        {
            "molt_os_stat": _denying(denial, seen) if denied else os.stat,
            "molt_os_scandir": rows,
        },
        "pathlib",
    )
    path = pathlib.Path(str(tmp_path))
    matches = getattr(path, method)(PathPattern("leaf*") if pathlike else "leaf*")
    if denied:
        # The first query is the root's; the refusal ends the walk there.
        with pytest.raises(PermissionError) as caught:
            list(matches)
        assert caught.value is denial
        assert seen == [((path,), {})]
    else:
        assert list(matches) == [path / "leaf.txt"]
        assert {entry[0] for entry in seen} == {"scandir"}


def test_posix_splitroot_is_the_runtime_kernel() -> None:
    projected = (b"canonical:", b"\\", b"tail")
    seen = []

    def splitroot(
        value: object, posix: bool, wide: bool, pathlib: bool
    ) -> tuple[bytes, bytes, bytes]:
        seen.append((value, posix, wide, pathlib))
        return projected

    class PathLike:
        def __fspath__(self) -> bytes:
            pytest.fail("the binding must leave the path protocol to the runtime")

    # posixpath takes this name as its splitroot from 3.13 on.
    (posix,) = _upstream({"molt_path_splitroot": splitroot}, "posix", version=(3, 13))
    path = PathLike()
    assert posix._path_splitroot_ex(path) is projected
    assert seen == [(path, True, False, False)]
