from __future__ import annotations

from molt.process_environment import ProcessEnvironmentBuilder

import os
import shutil
import sys
import tempfile
import textwrap
from pathlib import Path

import pytest

from molt.dx import development_artifact_env, scratch_root
from tests.native_process_guard import run_native_test_process


ROOT = Path(__file__).resolve().parents[1]


def _python_executable() -> str:
    exe = sys.executable
    if exe and os.path.exists(exe) and os.access(exe, os.X_OK):
        return exe
    fallback = shutil.which("python3") or shutil.which("python")
    if fallback:
        return fallback
    return exe


def _live_smoke_enabled() -> bool:
    raw = os.environ.get("MOLT_TK_LIVE_SMOKE", "")
    return raw.strip().lower() in {"1", "true", "yes", "on"}


def _require_live_smoke_prereqs(expected_platform: str) -> None:
    if not _live_smoke_enabled():
        pytest.skip("set MOLT_TK_LIVE_SMOKE=1 to run live tkinter smoke tests")
    if expected_platform == "linux":
        if not (os.environ.get("DISPLAY") or os.environ.get("WAYLAND_DISPLAY")):
            pytest.skip("linux live tkinter smoke requires DISPLAY or WAYLAND_DISPLAY")


def _build_env() -> ProcessEnvironmentBuilder:
    env = ProcessEnvironmentBuilder(
        development_artifact_env(
            ROOT,
            {**os.environ, "MOLT_RUST_COMPILER_CACHE": "off"},
            session_prefix="tk-live-smoke",
            session_id="tk-live-smoke",
        )
    )
    env["PYTHONPATH"] = str(ROOT / "src")
    env["MOLT_BACKEND_DAEMON"] = "0"
    env["MOLT_RUNTIME_TK_NATIVE"] = "1"
    return env


def _platform_gate_source(expected_platform: str) -> str:
    if expected_platform == "linux":
        return 'sys.platform.startswith("linux")'
    if expected_platform == "darwin":
        return 'sys.platform == "darwin"'
    if expected_platform == "win32":
        return 'sys.platform == "win32"'
    raise RuntimeError(f"unsupported platform gate: {expected_platform}")


def _live_smoke_script(expected_platform: str) -> str:
    platform_gate = _platform_gate_source(expected_platform)
    return textwrap.dedent(
        f"""
        import _tkinter
        import os
        import sys
        import tkinter as tk
        from tkinter import simpledialog, ttk

        if not ({platform_gate}):
            print("SKIP:platform-mismatch")
            raise SystemExit(0)

        try:
            root = tk.Tk()
        except Exception as exc:  # noqa: BLE001
            print(f"SKIP:tk-root:{{type(exc).__name__}}:{{exc}}")
            raise SystemExit(0)

        root.withdraw()
        widget = tk.Frame(root, width=120, height=80)
        widget.pack()
        tree = ttk.Treeview(root)
        tree.pack()

        state = {{
            "timer_fired": False,
            "widget_payload_primary": [],
            "widget_payload_secondary": [],
            "tree_payload_primary": [],
            "tree_payload_secondary": [],
        }}

        def _event_payload(expected_widget, event):
            return (
                getattr(event, "widget", None) is expected_widget,
                getattr(event, "x", None),
                getattr(event, "y", None),
                getattr(event, "delta", None),
                getattr(event, "keysym", None),
                getattr(event, "char", None),
                getattr(event, "serial", None),
                getattr(event, "type", None),
                getattr(event, "x_root", None),
                getattr(event, "y_root", None),
            )

        def _on_bind_primary(event):
            state["widget_payload_primary"].append(_event_payload(widget, event))

        def _on_bind_secondary(event):
            state["widget_payload_secondary"].append(_event_payload(widget, event))

        def _on_tree_primary(event):
            state["tree_payload_primary"].append(_event_payload(tree, event))

        def _on_tree_secondary(event):
            state["tree_payload_secondary"].append(_event_payload(tree, event))

        bind_id_primary = widget.bind("<KeyPress>", _on_bind_primary)
        bind_id_secondary = widget.bind("<KeyPress>", _on_bind_secondary, add="+")
        bind_query_before = widget.bind("<KeyPress>")
        tree_tag = "phase0_tag"
        tree_bind_id_primary = tree.tag_bind(
            tree_tag, "<<TreeviewOpen>>", _on_tree_primary
        )
        tree_query_primary = tree.tag_bind(tree_tag, "<<TreeviewOpen>>")
        tree_bind_id_secondary = tree.tag_bind(
            tree_tag, "<<TreeviewOpen>>", _on_tree_secondary
        )
        tree_query_secondary = tree.tag_bind(tree_tag, "<<TreeviewOpen>>")
        tree_combined_script = (
            f"{{tree_query_primary}}\\n{{tree_query_secondary}}".strip()
        )
        tree.tag_bind(
            tree_tag,
            "<<TreeviewOpen>>",
            tree_combined_script,
        )
        tree_query_before = tree.tag_bind(tree_tag, "<<TreeviewOpen>>")

        dooneevent_ticks = []

        def dooneevent_tick():
            dooneevent_ticks.append("fired")

        root.after(1, dooneevent_tick)
        for _ in range(400):
            if dooneevent_ticks:
                break
            root.dooneevent(tk.DONT_WAIT)

        def _normalize_trace_rows(rows):
            normalized = []
            for row in rows:
                if not isinstance(row, (tuple, list)) or len(row) != 2:
                    return None
                mode_value = row[0]
                if isinstance(mode_value, (tuple, list)):
                    if len(mode_value) != 1:
                        return None
                    mode_value = mode_value[0]
                mode_name = str(mode_value)
                if mode_name == "w":
                    mode_name = "write"
                normalized.append((mode_name, str(row[1])))
            return tuple(normalized)

        trace_events = []
        trace_var = tk.StringVar(root, value="seed")
        trace_id_primary = trace_var.trace_add(
            "write",
            lambda name, index, mode: trace_events.append(
                ("primary", name, index, mode)
            ),
        )
        trace_id_secondary = trace_var.trace_add(
            "write",
            lambda name, index, mode: trace_events.append(
                ("secondary", name, index, mode)
            ),
        )
        trace_info_before = tuple(trace_var.trace_info())
        trace_var.set("seed-updated")
        trace_var.trace_remove("write", trace_id_primary)
        trace_info_after_primary_remove = tuple(trace_var.trace_info())
        trace_var.set("seed-final")
        trace_var.trace_remove("write", trace_id_secondary)
        trace_info_after = tuple(trace_var.trace_info())
        trace_info_before_rows = _normalize_trace_rows(trace_info_before)
        trace_info_after_primary_rows = _normalize_trace_rows(
            trace_info_after_primary_remove
        )
        trace_info_after_rows = _normalize_trace_rows(trace_info_after)
        trace_event_labels = tuple(label for label, _name, _index, _mode in trace_events)
        trace_event_names = tuple(name for _label, name, _index, _mode in trace_events)
        trace_event_indexes = tuple(index for _label, _name, index, _mode in trace_events)
        trace_event_modes = tuple(
            "write" if str(mode) == "w" else str(mode)
            for _label, _name, _index, mode in trace_events
        )

        wait_var = tk.StringVar(root, value="pending")
        root.after(5, lambda: wait_var.set("ready"))
        root.wait_variable(wait_var)
        wait_var_value = wait_var.get()

        wait_window_events = []
        wait_window_target = tk.Frame(root)
        wait_window_target.pack()
        root.after(
            5,
            lambda: (
                wait_window_events.append("destroyed"),
                wait_window_target.destroy(),
            ),
        )
        root.wait_window(wait_window_target)
        wait_window_missing_result = root.wait_window(".__molt_missing_window__")

        wait_visibility_events = []
        root.after(5, lambda: (wait_visibility_events.append("visible"), root.deiconify()))
        root.wait_visibility(root)
        root.withdraw()
        wait_visibility_error_type = ""
        wait_visibility_error_text = ""
        try:
            root.wait_visibility(".__molt_missing_window__")
        except Exception as exc:  # noqa: BLE001
            wait_visibility_error_type = type(exc).__name__
            wait_visibility_error_text = str(exc)

        after_cancel_hits = []
        cancel_token = root.after(50, lambda: after_cancel_hits.append("fired"))
        root.after_cancel(cancel_token)
        for _ in range(200):
            root.dooneevent(tk.DONT_WAIT)
        after_cancel_ok = after_cancel_hits == []

        filehandler_events = []
        filehandler_contract_ok = False
        read_fd = None
        write_fd = None
        try:
            if sys.platform == "win32":
                try:
                    root.createfilehandler(0, _tkinter.READABLE, lambda *_args: None)
                except NotImplementedError:
                    filehandler_contract_ok = True
                except Exception:
                    filehandler_contract_ok = False
                else:
                    filehandler_contract_ok = False
            else:
                read_fd, write_fd = os.pipe()

                def _on_file_ready(fileobj, mask):
                    try:
                        fd_value = int(fileobj)
                    except Exception:  # noqa: BLE001
                        try:
                            fd_value = int(fileobj.fileno())
                        except Exception:  # noqa: BLE001
                            fd_value = -1
                    filehandler_events.append((fd_value, int(mask)))
                    try:
                        os.read(read_fd, 1)
                    except Exception:  # noqa: BLE001
                        pass
                    try:
                        root.deletefilehandler(read_fd)
                    except Exception:  # noqa: BLE001
                        pass

                root.createfilehandler(read_fd, _tkinter.READABLE, _on_file_ready)
                os.write(write_fd, b"x")
                for _ in range(1000):
                    if filehandler_events:
                        break
                    root.dooneevent(tk.DONT_WAIT)
                expected_event = (read_fd, int(_tkinter.READABLE))
                filehandler_contract_ok = filehandler_events == [expected_event]
        finally:
            if read_fd is not None:
                try:
                    root.deletefilehandler(read_fd)
                except Exception:  # noqa: BLE001
                    pass
                try:
                    os.close(read_fd)
                except Exception:  # noqa: BLE001
                    pass
            if write_fd is not None:
                try:
                    os.close(write_fd)
                except Exception:  # noqa: BLE001
                    pass

        def trigger():
            state["timer_fired"] = True
            root.tk.call(
                bind_id_primary,
                "55",
                "1",
                "1",
                "10",
                "11",
                "12",
                "13",
                "14",
                "15",
                "16",
                "A",
                "1",
                "K",
                "65",
                widget._w,
                "KeyPress",
                "115",
                "116",
                "120",
            )
            root.tk.call(
                bind_id_secondary,
                "56",
                "1",
                "1",
                "10",
                "11",
                "12",
                "13",
                "14",
                "25",
                "26",
                "B",
                "1",
                "L",
                "66",
                widget._w,
                "KeyPress",
                "215",
                "216",
                "80",
            )
            root.tk.call(
                tree_bind_id_primary,
                "7",
                "1",
                "1",
                "10",
                "11",
                "12",
                "13",
                "14",
                "45",
                "46",
                "T",
                "1",
                "T",
                "84",
                tree._w,
                "VirtualEvent",
                "315",
                "316",
                "60",
            )
            root.tk.call(
                tree_bind_id_secondary,
                "8",
                "1",
                "1",
                "10",
                "11",
                "12",
                "13",
                "14",
                "55",
                "56",
                "U",
                "1",
                "U",
                "85",
                tree._w,
                "VirtualEvent",
                "415",
                "416",
                "20",
            )
            root.after(10, root.quit)

        root.after(15, trigger)
        root.mainloop()

        bind_after = widget.bind("<KeyPress>")
        widget.unbind("<KeyPress>", bind_id_primary)
        bind_after_primary_unbind = widget.bind("<KeyPress>")
        registered_after_bind_primary_unbind = set(
            getattr(root, "_registered_commands", ())
        )
        root.tk.call(
            bind_id_secondary,
            "57",
            "1",
            "1",
            "10",
            "11",
            "12",
            "13",
            "14",
            "35",
            "36",
            "C",
            "1",
            "M",
            "67",
            widget._w,
            "KeyPress",
            "515",
            "516",
            "40",
        )
        widget.unbind("<KeyPress>", bind_id_secondary)
        bind_after_unbind = widget.bind("<KeyPress>")
        registered_after_bind_unbind = set(getattr(root, "_registered_commands", ()))
        tree_query_after = tree.tag_bind(tree_tag, "<<TreeviewOpen>>")
        tree.tag_unbind(tree_tag, "<<TreeviewOpen>>", tree_bind_id_primary)
        tree_query_after_primary_unbind = tree.tag_bind(tree_tag, "<<TreeviewOpen>>")
        registered_after_tag_primary_unbind = set(
            getattr(root, "_registered_commands", ())
        )
        root.tk.call(
            tree_bind_id_secondary,
            "9",
            "1",
            "1",
            "10",
            "11",
            "12",
            "13",
            "14",
            "65",
            "66",
            "V",
            "1",
            "V",
            "86",
            tree._w,
            "VirtualEvent",
            "515",
            "516",
            "10",
        )
        tree.tag_unbind(tree_tag, "<<TreeviewOpen>>", tree_bind_id_secondary)
        tree_query_after_unbind = tree.tag_bind(tree_tag, "<<TreeviewOpen>>")
        registered_after_tag_unbind = set(getattr(root, "_registered_commands", ()))
        children = tuple(root.winfo_children())

        def _drive_simpledialog_input(next_value):
            attempts = {{"count": 0}}

            def _tick():
                attempts["count"] += 1
                children_now = root.tk.splitlist(root.tk.call("winfo", "children", "."))
                target = None
                for child in children_now:
                    child_name = str(child)
                    if child_name.startswith(".__molt_simpledialog_"):
                        target = child_name
                        break
                if target is None:
                    if attempts["count"] < 2000:
                        root.after(5, _tick)
                    return
                root.tk.call(f"{{target}}.body.entry", "delete", 0, "end")
                root.tk.call(f"{{target}}.body.entry", "insert", 0, str(next_value))
                root.tk.call(f"{{target}}.buttons.ok", "invoke")

            root.after(5, _tick)

        _drive_simpledialog_input("live-string")
        simpledialog_string = simpledialog.askstring(
            "SimpleDialog",
            "Enter string",
            parent=root,
            initialvalue="seed",
        )
        _drive_simpledialog_input("42")
        simpledialog_int = simpledialog.askinteger(
            "SimpleDialog",
            "Enter int",
            parent=root,
            initialvalue="7",
            minvalue=1,
            maxvalue=100,
        )
        _drive_simpledialog_input("2.25")
        simpledialog_float = simpledialog.askfloat(
            "SimpleDialog",
            "Enter float",
            parent=root,
            initialvalue="1.0",
            minvalue=1.0,
            maxvalue=3.0,
        )

        ok = (
            isinstance(bind_id_primary, str)
            and isinstance(bind_id_secondary, str)
            and isinstance(bind_query_before, str)
            and bind_id_primary in bind_query_before
            and bind_id_secondary in bind_query_before
            and bind_after == bind_query_before
            and bind_id_primary not in bind_after_primary_unbind
            and bind_id_secondary in bind_after_primary_unbind
            and bind_after_unbind == ""
            and bind_id_primary not in registered_after_bind_primary_unbind
            and bind_id_secondary in registered_after_bind_primary_unbind
            and bind_id_primary not in registered_after_bind_unbind
            and bind_id_secondary not in registered_after_bind_unbind
            and isinstance(tree_bind_id_primary, str)
            and isinstance(tree_bind_id_secondary, str)
            and isinstance(tree_query_before, str)
            and tree_bind_id_primary in tree_query_before
            and tree_bind_id_secondary in tree_query_before
            and tree_query_after == tree_query_before
            and tree_bind_id_primary not in tree_query_after_primary_unbind
            and tree_bind_id_secondary in tree_query_after_primary_unbind
            and tree_query_after_unbind == ""
            and tree_bind_id_primary not in registered_after_tag_primary_unbind
            and tree_bind_id_secondary in registered_after_tag_primary_unbind
            and tree_bind_id_primary not in registered_after_tag_unbind
            and tree_bind_id_secondary not in registered_after_tag_unbind
            and state["timer_fired"] is True
            and dooneevent_ticks == ["fired"]
            and trace_event_labels == ("primary", "secondary", "secondary")
            and trace_event_names == (trace_var._name, trace_var._name, trace_var._name)
            and trace_event_indexes == ("", "", "")
            and trace_event_modes == ("write", "write", "write")
            and trace_info_before_rows
            == (("write", trace_id_primary), ("write", trace_id_secondary))
            and trace_info_after_primary_rows == (("write", trace_id_secondary),)
            and trace_info_after_rows == ()
            and wait_var_value == "ready"
            and wait_window_events == ["destroyed"]
            and wait_window_missing_result is None
            and wait_visibility_events == ["visible"]
            and wait_visibility_error_type in ("TclError", "RuntimeError")
            and "bad window path name" in wait_visibility_error_text
            and after_cancel_ok is True
            and filehandler_contract_ok is True
            and state["widget_payload_primary"]
            == [(True, 15, 16, 120, "K", "A", 55, "KeyPress", 115, 116)]
            and state["widget_payload_secondary"]
            == [
                (True, 25, 26, 80, "L", "B", 56, "KeyPress", 215, 216),
                (True, 35, 36, 40, "M", "C", 57, "KeyPress", 515, 516),
            ]
            and state["tree_payload_primary"]
            == [(True, 45, 46, 60, "T", "T", 7, "VirtualEvent", 315, 316)]
            and state["tree_payload_secondary"]
            == [
                (True, 55, 56, 20, "U", "U", 8, "VirtualEvent", 415, 416),
                (True, 65, 66, 10, "V", "V", 9, "VirtualEvent", 515, 516),
            ]
            and str(widget) in tuple(str(x) for x in children)
            and str(tree) in tuple(str(x) for x in children)
            and simpledialog_string == "live-string"
            and simpledialog_int == 42
            and simpledialog_float == 2.25
        )
        root.destroy()

        print("OK" if ok else "FAIL")
        print(
            "DETAIL:",
            f"platform={{sys.platform}}",
            f"bind_id_primary={{bind_id_primary!r}}",
            f"bind_id_secondary={{bind_id_secondary!r}}",
            f"bind_query_before={{bind_query_before!r}}",
            f"widget_payload_primary={{state['widget_payload_primary']!r}}",
            f"widget_payload_secondary={{state['widget_payload_secondary']!r}}",
            f"bind_after={{bind_after!r}}",
            f"bind_after_primary_unbind={{bind_after_primary_unbind!r}}",
            f"bind_after_unbind={{bind_after_unbind!r}}",
            f"registered_after_bind_primary_unbind={{registered_after_bind_primary_unbind!r}}",
            f"registered_after_bind_unbind={{registered_after_bind_unbind!r}}",
            f"tree_bind_id_primary={{tree_bind_id_primary!r}}",
            f"tree_bind_id_secondary={{tree_bind_id_secondary!r}}",
            f"tree_query_before={{tree_query_before!r}}",
            f"tree_payload_primary={{state['tree_payload_primary']!r}}",
            f"tree_payload_secondary={{state['tree_payload_secondary']!r}}",
            f"tree_query_after={{tree_query_after!r}}",
            f"tree_query_after_primary_unbind={{tree_query_after_primary_unbind!r}}",
            f"tree_query_after_unbind={{tree_query_after_unbind!r}}",
            f"registered_after_tag_primary_unbind={{registered_after_tag_primary_unbind!r}}",
            f"registered_after_tag_unbind={{registered_after_tag_unbind!r}}",
            f"dooneevent_ticks={{dooneevent_ticks!r}}",
            f"trace_events={{trace_events!r}}",
            f"trace_info_before={{trace_info_before!r}}",
            f"trace_info_after_primary_remove={{trace_info_after_primary_remove!r}}",
            f"trace_info_after={{trace_info_after!r}}",
            f"wait_var_value={{wait_var_value!r}}",
            f"wait_window_events={{wait_window_events!r}}",
            f"wait_window_missing_result={{wait_window_missing_result!r}}",
            f"wait_visibility_events={{wait_visibility_events!r}}",
            f"wait_visibility_error_type={{wait_visibility_error_type!r}}",
            f"wait_visibility_error_text={{wait_visibility_error_text!r}}",
            f"after_cancel_ok={{after_cancel_ok!r}}",
            f"filehandler_events={{filehandler_events!r}}",
            f"filehandler_contract_ok={{filehandler_contract_ok!r}}",
            f"children={{children!r}}",
            f"simpledialog_string={{simpledialog_string!r}}",
            f"simpledialog_int={{simpledialog_int!r}}",
            f"simpledialog_float={{simpledialog_float!r}}",
        )
        if not ok:
            raise SystemExit(3)
        """
    )


def test_tcl_headless_value_conversion_matches_cpython() -> None:
    if not _live_smoke_enabled():
        pytest.skip("set MOLT_TK_LIVE_SMOKE=1 to run native Tcl conformance")

    from tests.process_guard_common import guarded_temporary_directory
    from molt.python_interpreter import (
        PythonInterpreterRequest,
        resolve_python_interpreter,
    )
    from molt.python_environment_identity import PythonIdentityVerifier

    script = textwrap.dedent(
        r"""
        import tkinter

        class TextValue:
            def __str__(self):
                return "custom text"

        class BrokenText:
            def __str__(self):
                raise ValueError("conversion failed")

        class MutatingText:
            def __init__(self, source, calls, fail=False):
                self.source = source
                self.calls = calls
                self.fail = fail

            def __str__(self):
                self.calls[0] += 1
                self.source.clear()
                if self.fail:
                    raise ValueError("mutating conversion failed")
                return "first"

        app = tkinter.Tcl()
        for value in (b"", b"\x00\x80\xff", bytearray(),
                      bytearray(b"\x00\x80\xff"), TextValue()):
            result = app.call("set", "value", value)
            print(type(result).__name__, repr(result))
        try:
            app.call("set", "value", BrokenText())
        except Exception as error:
            print(type(error).__name__, str(error))
        else:
            print("missing conversion error")
        print(app.call("set", "value"))
        for nested in (False, True):
            calls = [0]
            values = []
            values.append(MutatingText(values, calls))
            # Only the source list owns this dynamic tail before conversion.
            values.append("tail-" + str(app.call("expr", "271828")))
            if nested:
                values[1] = [values[1]]
            result = app.call("set", "mutation", values)
            print(type(result).__name__, repr(result), len(values), calls[0])
        calls = [0]
        values = [None, "tail-" + str(app.call("expr", "314159"))]
        values[0] = MutatingText(values, calls, True)
        try:
            app.call("set", "mutation", values)
        except Exception as error:
            print(type(error).__name__, str(error), len(values), calls[0])
        else:
            print("missing mutating conversion error")
        print(app.call("set", "mutation"))
        """
    )
    env = _build_env()
    env.update({"MOLT_CAPABILITY_TIER": "none", "MOLT_CAPABILITIES": ""})
    # CPython 3.15 AsObj snapshots mutable lists with PyList_AsTuple. Earlier
    # minors traverse the mutable list directly; destructive reentry is not a
    # safe oracle there. Reuse the existing exact interpreter custody owner.
    with PythonIdentityVerifier() as verifier:
        reference_python = resolve_python_interpreter(
            PythonInterpreterRequest(3, 15),
            verifier=verifier,
            override=os.environ.get("MOLT_DIFF_PYTHON"),
            env=env,
            cwd=ROOT,
            prefer_current=True,
        ).command
    reference = run_native_test_process(
        [*reference_python, "-c", script],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert reference.returncode == 0, reference.stderr

    with guarded_temporary_directory(prefix="tcl-value-conversion-") as workdir:
        source = workdir / "tcl_value_conversion.py"
        output = workdir / "tcl_value_conversion_molt"
        source.write_text(script, encoding="utf-8")
        build = run_native_test_process(
            [
                _python_executable(),
                "-m",
                "molt.cli",
                "build",
                "--profile",
                "dev",
                "--no-trusted",
                "--capabilities",
                "gui.window",
                "--output",
                str(output),
                str(source),
            ],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=900,
        )
        assert build.returncode == 0, (
            f"native Tcl conformance build failed\n{build.stdout}\n{build.stderr}"
        )
        binary = output if output.is_file() else output.with_suffix(".exe")
        assert binary.is_file(), "native Tcl conformance build produced no executable"
        actual = run_native_test_process(
            [str(binary)],
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=30,
        )
        assert actual.returncode == 0, actual.stderr
        assert actual.stdout == reference.stdout


def _run_live_smoke(expected_platform: str) -> None:
    _require_live_smoke_prereqs(expected_platform)
    base_tmp = scratch_root(ROOT)
    base_tmp.mkdir(parents=True, exist_ok=True)
    run_dir = Path(
        tempfile.mkdtemp(prefix=f"tk_live_{expected_platform}_", dir=str(base_tmp))
    )
    script_path = run_dir / "live_smoke.py"
    out_dir = run_dir / "out"
    output = out_dir / f"tk_live_{expected_platform}_molt"
    script_path.write_text(_live_smoke_script(expected_platform), encoding="utf-8")

    env = _build_env()
    build_cmd = [
        _python_executable(),
        "-m",
        "molt.cli",
        "build",
        "--profile",
        "dev",
        str(script_path),
        "--out-dir",
        str(out_dir),
        "--output",
        str(output),
    ]
    build = run_native_test_process(
        build_cmd,
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=900,
    )
    assert build.returncode == 0, (
        f"live tkinter smoke build failed for {expected_platform}\n"
        f"stdout:\n{build.stdout}\n\nstderr:\n{build.stderr}"
    )

    run = run_native_test_process(
        [str(output)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    first_line = next((line for line in run.stdout.splitlines() if line), "")
    if first_line.startswith("SKIP:"):
        pytest.skip(first_line)
    assert run.returncode == 0, (
        f"live tkinter smoke run failed for {expected_platform}\n"
        f"stdout:\n{run.stdout}\n\nstderr:\n{run.stderr}"
    )
    assert any(line == "OK" for line in run.stdout.splitlines()), (
        f"live tkinter smoke did not report success for {expected_platform}\n"
        f"stdout:\n{run.stdout}\n\nstderr:\n{run.stderr}"
    )


def _live_filehandler_smoke_script(expected_platform: str) -> str:
    platform_gate = _platform_gate_source(expected_platform)
    return textwrap.dedent(
        f"""
        import _tkinter
        import os
        import sys
        import tkinter as tk

        if not ({platform_gate}):
            print("SKIP:platform-mismatch")
            raise SystemExit(0)

        try:
            root = tk.Tk()
        except Exception as exc:  # noqa: BLE001
            print(f"SKIP:tk-root:{{type(exc).__name__}}:{{exc}}")
            raise SystemExit(0)

        root.withdraw()
        status = {{
            "timer_tick_count": 0,
            "not_implemented": False,
            "timeout": False,
            "callback_count": 0,
            "callback_mask": None,
            "callback_fd": None,
            "callback_identity_ok": False,
            "post_delete_quiescent": False,
        }}
        ok = False
        read_fd = None
        write_fd = None
        read_file = None

        def _drain_events(limit):
            for _ in range(limit):
                root.dooneevent(tk.DONT_WAIT)

        try:
            if sys.platform == "win32":

                def _timer_tick():
                    status["timer_tick_count"] += 1

                root.after(1, _timer_tick)
                for _ in range(300):
                    if status["timer_tick_count"] == 1:
                        break
                    root.dooneevent(tk.DONT_WAIT)
                try:
                    root.createfilehandler(0, _tkinter.READABLE, lambda *_args: None)
                except NotImplementedError:
                    status["not_implemented"] = True
                except Exception:  # noqa: BLE001
                    status["not_implemented"] = False
                else:
                    status["not_implemented"] = False
                ok = (
                    status["timer_tick_count"] == 1
                    and status["not_implemented"] is True
                )
            else:
                read_fd, write_fd = os.pipe()
                read_file = os.fdopen(read_fd, "rb", buffering=0, closefd=False)

                def _timeout():
                    status["timeout"] = True
                    root.quit()

                def _on_ready(fileobj, mask):
                    status["callback_count"] += 1
                    try:
                        fd = int(fileobj.fileno())
                    except Exception:  # noqa: BLE001
                        try:
                            fd = int(fileobj)
                        except Exception:  # noqa: BLE001
                            fd = -1
                    status["callback_fd"] = fd
                    status["callback_mask"] = int(mask)
                    status["callback_identity_ok"] = fileobj is read_file
                    try:
                        os.read(read_fd, 1)
                    except Exception:  # noqa: BLE001
                        pass
                    root.deletefilehandler(read_file)
                    try:
                        os.write(write_fd, b"2")
                    except Exception:  # noqa: BLE001
                        pass
                    root.after(5, root.quit)

                root.createfilehandler(read_file, _tkinter.READABLE, _on_ready)
                root.after(5, lambda: os.write(write_fd, b"1"))
                root.after(1200, _timeout)
                root.mainloop()
                _drain_events(150)
                status["post_delete_quiescent"] = status["callback_count"] == 1
                ok = (
                    status["timeout"] is False
                    and status["callback_count"] == 1
                    and status["callback_mask"] == int(_tkinter.READABLE)
                    and status["callback_fd"] == read_fd
                    and status["callback_identity_ok"] is True
                    and status["post_delete_quiescent"] is True
                )
        finally:
            if read_file is not None:
                try:
                    root.deletefilehandler(read_file)
                except Exception:  # noqa: BLE001
                    pass
                try:
                    read_file.close()
                except Exception:  # noqa: BLE001
                    pass
            if read_fd is not None:
                try:
                    os.close(read_fd)
                except Exception:  # noqa: BLE001
                    pass
            if write_fd is not None:
                try:
                    os.close(write_fd)
                except Exception:  # noqa: BLE001
                    pass
            root.destroy()

        print("OK" if ok else "FAIL")
        print(f"DETAIL:platform={{sys.platform}} status={{status!r}}")
        if not ok:
            raise SystemExit(3)
        """
    )


def _run_live_filehandler_smoke(expected_platform: str) -> None:
    _require_live_smoke_prereqs(expected_platform)
    base_tmp = scratch_root(ROOT)
    base_tmp.mkdir(parents=True, exist_ok=True)
    run_dir = Path(
        tempfile.mkdtemp(
            prefix=f"tk_filehandler_{expected_platform}_", dir=str(base_tmp)
        )
    )
    script_path = run_dir / "live_filehandler_smoke.py"
    out_dir = run_dir / "out"
    output = out_dir / f"tk_filehandler_{expected_platform}_molt"
    script_path.write_text(
        _live_filehandler_smoke_script(expected_platform), encoding="utf-8"
    )

    env = _build_env()
    build_cmd = [
        _python_executable(),
        "-m",
        "molt.cli",
        "build",
        "--profile",
        "dev",
        str(script_path),
        "--out-dir",
        str(out_dir),
        "--output",
        str(output),
    ]
    build = run_native_test_process(
        build_cmd,
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=900,
    )
    assert build.returncode == 0, (
        f"live tkinter filehandler smoke build failed for {expected_platform}\n"
        f"stdout:\n{build.stdout}\n\nstderr:\n{build.stderr}"
    )

    run = run_native_test_process(
        [str(output)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    first_line = next((line for line in run.stdout.splitlines() if line), "")
    if first_line.startswith("SKIP:"):
        pytest.skip(first_line)
    assert run.returncode == 0, (
        f"live tkinter filehandler smoke run failed for {expected_platform}\n"
        f"stdout:\n{run.stdout}\n\nstderr:\n{run.stderr}"
    )
    assert any(line == "OK" for line in run.stdout.splitlines()), (
        f"live tkinter filehandler smoke did not report success for {expected_platform}\n"
        f"stdout:\n{run.stdout}\n\nstderr:\n{run.stderr}"
    )


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS-only live Tk smoke")
def test_tkinter_live_smoke_macos() -> None:
    _run_live_smoke("darwin")


@pytest.mark.skipif(
    not sys.platform.startswith("linux"), reason="Linux-only live Tk smoke"
)
def test_tkinter_live_smoke_linux() -> None:
    _run_live_smoke("linux")


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only live Tk smoke")
def test_tkinter_live_smoke_windows() -> None:
    _run_live_smoke("win32")


@pytest.mark.skipif(sys.platform != "darwin", reason="macOS-only live Tk smoke")
def test_tkinter_live_filehandler_smoke_macos() -> None:
    _run_live_filehandler_smoke("darwin")


@pytest.mark.skipif(
    not sys.platform.startswith("linux"), reason="Linux-only live Tk smoke"
)
def test_tkinter_live_filehandler_smoke_linux() -> None:
    _run_live_filehandler_smoke("linux")


@pytest.mark.skipif(sys.platform != "win32", reason="Windows-only live Tk smoke")
def test_tkinter_live_filehandler_smoke_windows() -> None:
    _run_live_filehandler_smoke("win32")
