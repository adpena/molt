"""Exercise pinned tkinter with its C provider and Molt's _tkinter source.

The subject uses real Tcl for commands and events. Only the Rust intrinsic
boundary is supplied here. Native runtime and display tests live separately.
"""

from __future__ import annotations

from collections.abc import Callable
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
from types import ModuleType
from typing import TYPE_CHECKING, BinaryIO, Literal, Never, cast

if TYPE_CHECKING:
    from _tkinter import TkappType
    from tkinter import Tk
    from molt.stdlib._tkinter import TkappType as ProviderApp

type Traces = dict[str, tuple[TkappType, str, str, Callable[..., object]]]

ROOT = Path(__file__).resolve().parents[1]


def _install_provider(
    path: str, native: ModuleType, unavailable: bool, names: list[str]
) -> Traces:
    sys.path.append(str(ROOT))
    from tests.stdlib_intrinsic_registry import install_registry

    def unexpected(*args: object) -> Never:
        raise AssertionError(f"unexpected Tk intrinsic call with {args!r}")

    interpreter = None

    def new(options: dict[str, object]) -> TkappType:
        nonlocal interpreter
        if unavailable:
            raise RuntimeError("tk operation unavailable (molt_tk_app_new)")
        assert options["useTk"] is False
        interpreter = native.create(None, "probe", "Tk", False, True, False)
        return interpreter

    def getboolean(value: str | int) -> bool:
        assert interpreter is not None
        return interpreter.getboolean(value)

    def splitlist(value: str | tuple[object, ...]) -> tuple[object, ...]:
        assert interpreter is not None
        return interpreter.splitlist(value)

    def after(app: TkappType, delay: int, callback: Callable[[], object]) -> str:
        # The callback can fire before createtimerhandler publishes its token.
        callback()
        return f"after#{delay}"

    def register(
        app: TkappType,
        fd: int,
        mask: int,
        callback: Callable[[BinaryIO, int], None],
        file: BinaryIO,
    ) -> None:
        assert fd == file.fileno()
        app.createfilehandler(file, mask, callback)

    def trace_add(
        app: TkappType,
        name: str,
        mode: Literal["write"],
        callback: Callable[..., object],
    ) -> str:
        command = f"trace_{len(traces)}"
        traces[command] = (app, name, mode, callback)
        return command

    def trace_remove(
        app: TkappType, name: str, mode: Literal["write"], command: str
    ) -> None:
        assert traces.pop(command)[:3] == (app, name, mode)

    traces: Traces = {}
    capabilities = []
    install_registry(
        {
            **dict.fromkeys(names, unexpected),
            "molt_capabilities_has": lambda name: capabilities.append(name) or False,
            "molt_tk_available": lambda: not unavailable,
            "molt_tk_app_new": new,
            "molt_tk_call": lambda app, argv: app.call(*argv),
            "molt_tk_after": after,
            "molt_tk_splitlist": splitlist,
            "molt_tk_getboolean": getboolean,
            "molt_tk_trace_add": trace_add,
            "molt_tk_trace_remove": trace_remove,
            "molt_tk_bind_command": lambda app, name, callback: app.createcommand(
                name, callback
            ),
            "molt_tk_unbind_command": lambda app, name: app.deletecommand(name),
            "molt_tk_filehandler_create": register,
            "molt_tk_filehandler_delete": lambda app, fd: app.deletefilehandler(fd),
            "molt_tk_last_error": lambda app: app.getvar("last_error"),
            "molt_tk_errorinfo_append": lambda app, msg: app.call(
                "append", "errorInfo", msg
            ),
        },
        with_capabilities=False,
    )
    spec = importlib.util.spec_from_file_location("_tkinter", path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules["_tkinter"] = module
    spec.loader.exec_module(module)
    assert not any(name.startswith("molt_") for name in vars(module))
    assert module.tk_available() is not unavailable
    assert not module.has_gui_capability()
    assert not module.has_process_spawn_capability()
    assert capabilities == ["gui.window", "gui", "process.spawn", "process"]
    return traces


def _check_unavailable(tk: ModuleType) -> None:
    from tkinter import colorchooser, filedialog, font, messagebox, simpledialog
    from tkinter.scrolledtext import ScrolledText

    # CPython disables automatic root creation while building a temporary
    # dialog root. If construction fails, later dialogs fail before create().
    unavailable = "tk operation unavailable (molt_tk_app_new)"
    no_master = (
        "No master specified and tkinter is configured to not support default root"
    )
    for create, expected in (
        (tk.Tcl, unavailable),
        (tk.Tk, unavailable),
        (ScrolledText, unavailable),
        (font.families, "Too early to use font.families(): no default root window"),
        (colorchooser.askcolor, unavailable),
        (filedialog.askopenfilename, no_master),
        (messagebox.showinfo, no_master),
        (lambda: simpledialog.askstring("title", "prompt"), no_master),
    ):
        try:
            create()
        except RuntimeError as exc:
            assert str(exc) == expected, (create, exc)
        else:
            raise AssertionError(f"{create} succeeded without a Tk runtime")


def _check_provider(core: ModuleType, app: ProviderApp, traces: Traces) -> TkappType:
    assert isinstance(app, core.TkappType)
    for handle in (app, app._handle):
        callback = print
        command = core.trace_add(handle, "value", "write", callback)
        assert traces[command] == (app._handle, "value", "write", callback)
        core.trace_remove(handle, "value", "write", command)
        assert not traces
    core.setvar(app, "last_error", "headless runtime error")
    assert core.last_error(app) == "headless runtime error"
    assert core.getvar(app, "last_error") == "headless runtime error"
    calls = []
    assert core.after(app, 7, lambda: calls.append("after")) == "after#7"
    timer = app.createtimerhandler(11, lambda: calls.append("timer"))
    assert calls == ["after", "timer"]
    assert isinstance(timer, core.TkttType)
    assert "handler deleted" in repr(timer)
    timer.deletetimerhandler()
    timer.deletetimerhandler()
    marker = object()
    app.settrace(marker)
    assert app.gettrace() is marker
    assert app.willdispatch() is None
    app.adderrorinfo("phase0-extra")
    assert app.call("set", "errorInfo").endswith("phase0-extra")
    return app._handle


def _file_events(
    core: ModuleType, app: ProviderApp | TkappType, interpreter: TkappType
) -> list[tuple[bool, int]]:
    if sys.platform == "win32":
        if app is not interpreter:
            for operation, args in (
                (app.createfilehandler, (0, core.READABLE, print)),
                (app.deletefilehandler, (0,)),
            ):
                try:
                    operation(*args)
                except NotImplementedError as exc:
                    assert (
                        str(exc) == f"{operation.__name__} is not available on Windows"
                    )
                else:
                    raise AssertionError(operation)
        return []

    events = []
    read_fd, write_fd = os.pipe()
    with os.fdopen(read_fd, "rb") as reader, os.fdopen(write_fd, "wb") as writer:

        def record(file: BinaryIO, mask: int) -> None:
            assert file is reader or file is writer
            events.append((file is reader, mask))

        flags = core.FILE_EVENTS | core.DONT_WAIT
        for file, mask in ((writer, core.WRITABLE), (reader, core.READABLE)):
            if file is reader:
                writer.write(b"x")
                writer.flush()
            app.createfilehandler(file, mask, record)
            try:
                assert interpreter.dooneevent(core.FILE_EVENTS)
                assert events[-1] == (file is reader, mask)
            finally:
                app.deletefilehandler(file)
            app.deletefilehandler(file)
            assert not interpreter.dooneevent(flags)
        try:
            core.TkappType.createfilehandler(app, reader, core.READABLE, None)
        except TypeError as exc:
            assert str(exc) == "bad argument list"
        else:
            raise AssertionError("non-callable file handler accepted")
    return events


def _observe(tk: ModuleType, ttk: ModuleType, root: Tk) -> list[object]:
    # Tcl has no display. Record the actual command arguments reaching it from
    # widgets instead of starting a window manager or guessing their options.
    from functools import partial

    calls = []
    root.tk.call("namespace", "eval", "ttk", "")

    def record(*args: object) -> str:
        calls.append(args)
        return ""

    def widget(command: str, path: str, *args: str) -> str:
        record(command, path, *args)
        options = {}

        def invoke(*argv: str) -> str:
            record(path, *argv)
            if argv[0] == "configure":
                options.update(zip(argv[1::2], argv[2::2], strict=True))
            if argv[0] == "cget":
                return options[argv[1]]
            return ""

        root.tk.createcommand(path, invoke)
        return path

    for command in (
        "frame",
        "button",
        "ttk::notebook",
        "ttk::treeview",
        "ttk::panedwindow",
        "ttk::scale",
        "ttk::menubutton",
        "ttk::frame",
        "ttk::label",
        "menu",
    ):
        root.tk.createcommand(command, partial(widget, command))

    # Bind scripts contain interpreter-specific command IDs. Compare the
    # target, event and presence of the script at the Tcl boundary.
    def bind(path: str, event: str, script: str | None = None) -> str:
        return record("bind", path, event, bool(script))

    root.tk.createcommand("bind", bind)
    for command in (
        "ttk::style",
        "pack",
        "place",
        "lower",
        "destroy",
        "event",
        "tk_messageBox",
        "tk_getOpenFile",
        "tk_chooseColor",
        "tk_chooseDirectory",
    ):
        root.tk.createcommand(command, partial(record, command))
    parent = tk.Frame(root)
    button = tk.Button(parent, text="probe")
    book = ttk.Notebook(root)
    tree = ttk.Treeview(root)
    pane = ttk.Panedwindow(root)
    scale = ttk.Scale(root)
    book.add(parent, text="page")
    book.tab(0, text="new")
    pane.add(button, weight=2)
    pane.forget(button)
    tree.heading("#0", text="heading")
    tree.column("#0", width=120)
    tree.tag_configure("item", foreground="blue")
    ttk.Style(root).configure("Probe.TButton", padding=4)
    scale.set(3)
    scale.configure(from_=2, to=9)
    from tkinter import colorchooser, filedialog, messagebox

    dialogs = [
        filedialog.askopenfilename(parent=root),
        filedialog.askdirectory(parent=root),
        messagebox.showinfo("title", "message", parent=root),
        colorchooser.askcolor(parent=root),
    ]
    button.destroy()
    var = tk.StringVar(root, value="before", name="probe")
    option = ttk.OptionMenu(root, var, "one", "one", "two")
    option.set_menu("two", "two", "three")
    assert var.get() == "two"
    option.destroy()
    assert not hasattr(option, "_variable")
    labeled = ttk.LabeledScale(root, from_=1, to=4)
    assert labeled.value == 1
    labeled.destroy()
    assert labeled.label is labeled.scale is None
    var.set("after")
    assert var.get() == "after"
    callbacks = []
    root.after(0, lambda: callbacks.append("fired"))
    root.tk.call("update")
    assert callbacks == ["fired"]
    root.tk.createcommand("probe_cmd", lambda: "result")
    value = root.tk.call("probe_cmd")
    root.tk.deletecommand("probe_cmd")
    assert not root.tk.call("info", "commands", "probe_cmd")
    assert calls and ttk.setup_master(root) is root
    assert ttk.tkinter is tk and ttk.PanedWindow is ttk.Panedwindow
    assert {"LabeledScale", "OptionMenu", "setup_master", "tclobjs_to_py"} <= set(
        ttk.__all__
    )
    return [
        calls,
        dialogs,
        callbacks,
        value,
        var.get(),
        str(parent),
        str(button),
        ttk.tclobjs_to_py({"numbers": ("7", "2.5"), "empty": (), "plain": "ok"}),
    ]


def _probe() -> None:
    import _tkinter as native

    mode, subject, core_path, package, widgets, *names = sys.argv[1:]
    if subject == "provider":
        traces = _install_provider(core_path, native, mode == "unavailable", names)
    import _tkinter as core

    # Both probes must load the verified upstream package. The
    # managed interpreter can ship a different copy in its own Lib.
    sys.path.insert(0, str(Path(package).parent.parent))
    import tkinter as tk
    from tkinter import ttk

    assert Path(tk.__file__).resolve() == Path(package)
    assert Path(ttk.__file__).resolve() == Path(widgets)
    if mode == "unavailable":
        _check_unavailable(tk)
        return
    root = tk.Tcl()
    if mode == "headless":
        interpreter = (
            _check_provider(core, cast("ProviderApp", root.tk), traces)
            if subject == "provider"
            else root.tk
        )
        print(json.dumps(_file_events(core, root.tk, interpreter)))
    else:
        print(json.dumps(_observe(tk, ttk, root)))


def _run_probe(mode: Literal["unavailable", "headless", "ttk"]) -> None:
    from molt.python_environment_identity import PythonIdentityVerifier
    from molt.python_interpreter import resolve_target_python_command
    from molt.stdlib_intrinsic_policy import module_required_intrinsic_names
    from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
    from tests.process_guard_common import refuse_bare_interpreter
    from tools.check_stdlib_intrinsics import _load_manifest_intrinsics, provider_paths

    target = _DEFAULT_TARGET_PYTHON_VERSION
    sources = provider_paths(target)
    names = module_required_intrinsic_names(sources["_tkinter"])
    assert names <= _load_manifest_intrinsics()
    with PythonIdentityVerifier() as verifier:
        command = resolve_target_python_command(target, verifier=verifier, cwd=ROOT)
    refuse_bare_interpreter(command)
    results = []
    subjects = ("provider",) if mode == "unavailable" else ("oracle", "provider")
    for subject in subjects:
        result = subprocess.run(
            [
                *command,
                "-I",
                "-S",
                "-B",
                __file__,
                mode,
                subject,
                str(sources["_tkinter"]),
                str(sources["tkinter"]),
                str(sources["tkinter.ttk"]),
                *sorted(names),
            ],
            cwd=ROOT,
            timeout=30,
            capture_output=True,
            text=True,
            check=False,
            encoding="utf-8",
        )
        assert result.returncode == 0, f"{mode} {subject}: {result.stderr}"
        assert not result.stderr, result.stderr
        if mode != "unavailable":
            results.append(json.loads(result.stdout))
    if mode != "unavailable":
        oracle, provider = results
        assert provider == oracle


def test_tkinter_phase0_wrappers_keep_deterministic_error_contracts() -> None:
    _run_probe("unavailable")


def test_tkinter_phase0_wrappers_support_headless_intrinsic_stubs() -> None:
    _run_probe("headless")


def test_ttk_phase0_wrapper_parity_surface_and_methods() -> None:
    _run_probe("ttk")


if __name__ == "__main__":
    _probe()
