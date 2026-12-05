"""Compare the modeled chr and ord protocol boundaries to real pinned CPython."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass

OP = "builtin.character_protocol"

def cases():
    points = [-10**100, -(1 << 63), -(1 << 31) - 1, -(1 << 31), -1, 0, 1, 127, 128, 255, 256, 2047, 2048,
              0xd7ff, 0xd800, 0xdbff, 0xdc00, 0xdfff, 0xe000, 0xffff, 0x10000,
              0x1f600, 0x10ffff, 0x110000, (1 << 31) - 1, 1 << 31, 1 << 63, 10**100]
    return [
        *(dict(op="chr", kind=k, value=n)
          for k in ("int", "index", "int_subclass") for n in points),
        *(dict(op="chr", kind="bool", value=n) for n in (0, 1)),
        *(dict(op="chr", kind=k, value=n) for k in ("float", "float_subclass", "float_subclass_index")
          for n in (65, 1 << 31)),
        *(dict(op="chr", kind=k) for k in
          ("callback_raises", "index_invalid", "only_int", "instance_index", "plain")),
        *(dict(op="ord", kind=k, values=v) for k in ("str","str_subclass")
          for v in ([], [0], [255], [256], [0xd800], [0xdfff], [0xd83d,0xde00],
                    [0x1f600], [0x10ffff], [97, 98])),
        *(dict(op="ord", kind=k, values=v) for k in
          ("bytes","bytes_subclass","bytearray","bytearray_subclass")
          for v in ([], [0], [128], [255], [195,169], [0,255])),
        *(dict(op="ord", kind=k) for k in ("memoryview", "plain")),
    ]

def oracle(row):
    events = []
    original = RuntimeError("index failed")
    value = row.get("value")
    def fake(name, returned=None):
        def hook(*args):
            events.append(name)
            return returned
        return hook

    def index_raises(self):
        events.append("index")
        raise original

    def subclass(t, v):
        return type("Subclass", (t,), {
            "__len__": fake("len", 37), "__getitem__": fake("getitem", 62),
            "__iter__": fake("iter"), "__index__": fake("index", 71),
            "__int__": fake("int", 71)})(v)

    kind = row["kind"]
    match kind:
        case "int": arg = value
        case "bool": arg = bool(value)
        case "int_subclass": arg = subclass(int, value)
        case "float": arg = float(value)
        case "float_subclass": arg = type("PlainFloat", (float,), {})(value)
        case "float_subclass_index":
            arg = type("IndexedFloat", (float,), {"__index__": fake("index", value)})(65)
        case "index":
            arg = type("Indexed", (), {"__index__": fake("index", value),
                                      "__int__": fake("int", 71)})()
        case "callback_raises": arg = type("IndexRaises", (), {"__index__": index_raises})()
        case "index_invalid": arg = type("BadIndex", (), {"__index__": fake("index", "88")})()
        case "only_int": arg = type("IntOnly", (), {"__int__": fake("int", 71)})()
        case "instance_index":
            arg = type("InstanceOnly", (), {})()
            arg.__index__ = fake("index", 71)
        case "str" | "str_subclass":
            arg = "".join(map(chr, row["values"]))
            if kind.endswith("_subclass"): arg = subclass(str, arg)
        case "bytes" | "bytes_subclass":
            arg = bytes(row["values"])
            if kind.endswith("_subclass"): arg = subclass(bytes, arg)
        case "bytearray" | "bytearray_subclass":
            arg = bytearray(row["values"])
            if kind.endswith("_subclass"): arg = subclass(bytearray, arg)
        case "memoryview": arg = memoryview(b"x")
        case "plain": arg = object()
        case _: raise AssertionError(kind)

    try:
        actual = (chr if row["op"] == "chr" else ord)(arg)
        result, same = type(actual).__name__, False
        normal = ord(actual) if type(actual) is str else actual
    except Exception as exc:
        result, normal, same = type(exc).__name__, None, exc is original
    return dict(trace=events, result=result, value=normal, same_error=same)

def main():
    if sys.implementation.name != "cpython":
        raise SystemExit("CPython oracle required")
    exe = Path(sys.argv[1]).resolve(strict=True)
    inputs = [dict(row, minor=sys.version_info.minor) for row in cases()]
    expected = [oracle(row) for row in inputs]
    with tempfile.TemporaryDirectory(prefix="molt-char-oracle-") as tmp:
        req = Path(tmp) / "request.json"
        def run(rows):
            req.write_text(json.dumps(dict(version=1, operation=OP, inputs=rows)))
            return subprocess.run([exe, req], capture_output=True, text=True, timeout=30)
        observed = read_reply(exe, OP, run(inputs), len(inputs))
        compare_rows(exe, OP, inputs, expected, observed)
        for row in (dict(op="ord", kind="bytes", values=[256]),
                    dict(op="ord", kind="str", values=[0x110000]),
                    dict(op="chr", kind="int", value=True),
                    dict(op="chr", kind="bool", value=2),
                    dict(op="chr", kind="unknown"),
                    dict(op="ord", kind="bytes", values=["65"])):
            bad = run([dict(row, minor=sys.version_info.minor)])
            if bad.returncode != 2 or bad.stdout:
                raise AssertionError(f"accepted malformed row: {row}")
    here = Path(__file__).resolve()
    spec = here.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(exe, OP, inputs, expected, observed, [
        here, here.with_name("conformance_evidence.py"), spec / "Main.lean",
        spec / "CharacterProtocol.lean", spec / "SurrogatePassWords.lean",
        spec / "AlignedTextSearch.lean"])
    print(f"{len(inputs)} chr/ord observations matched CPython {sys.version.split()[0]}; 6 invalid wire controls rejected")

if __name__ == "__main__":
    main()
