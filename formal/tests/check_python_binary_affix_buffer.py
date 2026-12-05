"""Observe binary affix admission through CPython's simple buffer protocol."""
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from conformance_evidence import compare_rows, read_reply, record_reference_pass

OP = "bytes.affix_buffer_admission"

class AffixExport:
    def __init__(self, scenario):
        self.scenario=scenario
        self.view=None
        self.error=OSError("affix acquisition")
        self.events=[]
    def __buffer__(self, flags):
        self.events.append(["get",flags])
        if self.scenario=="raises":
            raise self.error
        if self.scenario=="wrong-return":
            return b"x"
        if self.scenario=="strided":
            self.view=memoryview(b"x!x")[::2]
        elif self.scenario=="empty":
            self.view=memoryview(b"")
        elif self.scenario=="released":
            self.view=memoryview(b"x")
            self.view.release()
        else:
            self.view=memoryview(b"x")
        return self.view
    def __release_buffer__(self, view):
        self.events.append(["release",view is self.view])

def trial(recv,edge,case):
    source=(bytes if recv=="bytes" else bytearray)([120,97,122])
    exported=AffixExport(case.removeprefix("hook-")) if case.startswith("hook-") else None
    if exported is not None:
        affix=exported
    elif case=="view-strided":
        affix=memoryview(b"x!x")[::2]
    elif case=="view-released":
        affix=memoryview(b"x")
        affix.release()
    elif case=="index-only":
        class IndexOnly:
            def __index__(self):
                raise AssertionError("binary affix must not inspect __index__")
        affix=IndexOnly()
    else:
        affix=memoryview(b"x")
    try:
        out=source.removeprefix(affix) if edge=="prefix" else source.removesuffix(affix)
        result=dict(kind="reuse" if out is source else "fresh",type=type(out).__name__,payload=list(out))
    except (TypeError,BufferError,ValueError,OSError) as e:
        result=dict(kind=type(e).__name__,same_error=exported is not None and e is exported.error)
    return recv,edge,case, [] if exported is None else exported.events,result
def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("expected CPython and the compiled python_spec executable")
    exe = Path(sys.argv[1]).resolve(strict=True)
    labels, cases, expected = [], [], []
    for receiver in ("bytes", "bytearray"):
        for edge in ("prefix", "suffix"):
            for case in ("hook-view", "hook-empty", "hook-strided", "hook-released",
                         "hook-wrong-return", "hook-raises", "view-contiguous", "view-strided",
                         "view-released", "index-only"):
                _, _, _, trace, result = trial(receiver, edge, case)
                source = "hook-view" if case == "hook-empty" else case
                row = dict(receiver=receiver, edge=edge, hay=[120, 97, 122],
                           affix=[] if case == "hook-empty" else [120], source=source)
                cases.append(row)
                expected.append([trace, result])
                labels.append({"model_request": row, "case": case})
    with tempfile.TemporaryDirectory(prefix="molt-affix-buffer-") as tmp:
        request = Path(tmp) / "req.json"
        def call(rows):
            request.write_text(json.dumps(dict(version=1, operation=OP, inputs=rows)))
            return subprocess.run([exe, request], capture_output=True, text=True, timeout=30)
        values = read_reply(exe, OP, call(cases), len(cases))
        compare_rows(exe, OP, labels, expected, values)
        for mutation in (dict(source="copied"), dict(affix=None), dict(affix=[256]),
                         dict(hay=[True]), dict(hay=[1.25]), dict(receiver="memoryview")):
            reply = call([{**cases[0], **mutation}])
            if reply.returncode != 2 or reply.stdout:
                raise AssertionError(f"accepted malformed request: {mutation!r}")
    here = Path(__file__).resolve()
    spec = here.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(exe, OP, labels, expected, values,
                          [here, here.with_name("conformance_evidence.py"),
                           spec / "Main.lean", spec / "BinaryAffix.lean", spec / "BufferCustody.lean"])
    print(f"{len(cases)} binary affix buffer observations matched CPython {sys.version.split()[0]}; 6 malformed requests rejected")

if __name__ == "__main__":
    main()
