"""Executable CPython comparison for grouped hex and argument admission."""
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass

OP = "bytes.hex_protocol"

def cases():
    inputs = ([], [0], [0xab, 0, 0xff, 1, 24], [0, 1, 2, 3, 4, 5, 6, 7])
    groups = [
        dict(group="default"), dict(group="bad_index"), dict(group="raises"), dict(group="float"),
        *(dict(group="int", width=n) for n in
          (0, 1, -1, 2, -2, 3, -3, -(1 << 31), (1 << 31)-1, 1 << 31, -(1 << 31)-1,
           (1 << 63)-1, -(1 << 63), 1 << 63, -(1 << 63)-1, 10**100)),
        *(dict(group="index", width=n) for n in (0, 2, -3, 1 << 31, -(1 << 63), 1 << 63)),
    ]
    separators = [
        dict(sep="omitted"), dict(sep="none"), dict(sep="raises"),
        *(dict(sep="str", units=a) for a in ([58], [], [97,98], [233], [0xd800])),
        *(dict(sep="bytes", units=a) for a in ([0], [128], [58], [])),
        dict(sep="str_sub", length=2, units=[58]),
        dict(sep="str_sub", length=1, units=[58]),
        *(dict(sep="str_sub", length=1, units=[65, n]) for n in (233, 256, 0x1f600)),
        dict(sep="bytes_sub", length=1, units=[45]),
        dict(sep="bytes_sub", length=0, units=[45]),
        dict(sep="other_len", length=1, units=[]),
        dict(sep="other_len", length=0, units=[]),
        dict(sep="list", units=[]), dict(sep="list", units=[65]),
    ]
    for receiver in ("bytes", "bytearray", "memoryview", "strided"):
        for data in inputs:
            for separator in separators:
                for grouper in groups:
                    yield dict(receiver=receiver, input=data, **separator, **grouper)
        yield dict(receiver=receiver, input=list(range(256)), sep="omitted", group="default")
    for separator in separators:
        for grouper in groups:
            yield dict(receiver="released_memoryview", input=[], **separator, **grouper)

def oracle(row):
    trace = []
    original = RuntimeError("observer failed")
    data = bytes(row["input"])
    source = {"bytes": lambda: data, "bytearray": lambda: bytearray(data),
              "memoryview": lambda: memoryview(data),
              "strided": lambda: memoryview(b"".join(bytes([b, 255]) for b in data))[::2],
              "released_memoryview": lambda: memoryview(data)}[row["receiver"]]()
    if row["receiver"] == "released_memoryview":
        source.release()
    width = row.get("width")
    def ret(label, result=None, *, fail=False):
        def method(self, *args):
            trace.append(label)
            if fail: raise original
            return result
        return method
    kwargs = {}
    match row["group"]:
        case "default": pass
        case "int": kwargs["bytes_per_sep"] = width
        case "index": kwargs["bytes_per_sep"] = type("Index", (), {"__index__": ret("index",width)})()
        case "bad_index": kwargs["bytes_per_sep"] = type("BadIndex", (), {"__index__": ret("index","2")})()
        case "raises": kwargs["bytes_per_sep"] = type("RaisingIndex", (), {"__index__": ret("index",fail=True)})()
        case "float": kwargs["bytes_per_sep"] = 1.0
    units = row.get("units", [])
    match row["sep"]:
        case "omitted": pass
        case "none": kwargs["sep"] = None
        case "str": kwargs["sep"] = "".join(map(chr, units))
        case "bytes": kwargs["sep"] = bytes(units)
        case "list": kwargs["sep"] = list(units)
        case "str_sub" | "bytes_sub":
            cls, payload = (str, "".join(map(chr,units))) if row["sep"] == "str_sub" else (bytes, bytes(units))
            kwargs["sep"] = type("CustomLength", (cls,), {"__len__": ret("length",row["length"]) })(payload)
        case "other_len": kwargs["sep"] = type("Other", (), {"__len__": ret("length",row["length"])})()
        case "raises": kwargs["sep"] = type("RaisingSep", (), {"__len__": ret("length", fail=True)})()
    try:
        outcome = source.hex(**kwargs)
    except (TypeError, ValueError, OverflowError, RuntimeError) as exc:
        message = str(exc)
        error = {
            "sep must be length 1.":"ValueError:length",
            "operation forbidden on released memoryview object":"ValueError:released",
            "sep must be ASCII.":"ValueError:ascii",
            "sep must be str or bytes.":"TypeError:separator_type",
            "object of type 'NoneType' has no len()":"TypeError:no_length",
            "Python int too large to convert to C int":"OverflowError:c_int",
            "Python int too large to convert to C ssize_t":"OverflowError:ssize",
            "'float' object cannot be interpreted as an integer":"TypeError:not_indexable",
            "__index__ returned non-int (type str)":"TypeError:bad_index",
            "BadIndex.__index__() must return an int, not str":"TypeError:bad_index",
        }.get(message, type(exc).__name__ if exc is original else f"{type(exc).__name__}:{message}")
        return dict(trace=trace,error=error,output=None,same_error=exc is original)
    assert type(outcome) is str
    return dict(trace=trace,error=None,output=list(map(ord,outcome)),same_error=False)

def main():
    if sys.implementation.name != "cpython":
        raise SystemExit("CPython oracle required")
    exe = Path(sys.argv[1]).resolve(strict=True)
    coordinate = dict(minor=sys.version_info.minor,ssize=struct.calcsize("n")*8)
    all_inputs = [dict(r,**coordinate) for r in cases()]
    expected = [oracle(r) for r in all_inputs]
    observed = []
    with tempfile.TemporaryDirectory(prefix="molt-hex-oracle-") as root:
        req = Path(root) / "request.json"
        def call(rows):
            req.write_text(json.dumps(dict(version=1,operation=OP,inputs=rows)))
            return subprocess.run([exe,req],capture_output=True,text=True,timeout=30)
        for start in range(0,len(all_inputs),2048):
            rows = all_inputs[start:start+2048]
            values = read_reply(exe,OP,call(rows),len(rows))
            compare_rows(exe, OP, rows, expected[start:start+len(rows)], values)
            observed.extend(values)
        good = dict(receiver="bytes",input=[65],group="index",width=2,sep="bytes",units=[58],**coordinate)
        for mutation in (dict(input=[256]),dict(input=[True]),dict(width="2"),dict(minor=11),
                         dict(ssize=16),dict(units=[256]),dict(receiver="released"),
                         dict(receiver="released_memoryview",input=[65]),
                         dict(sep="bytes_sub",length=1,units=[]),
                         dict(sep="bytes_sub",length=1 << coordinate["ssize"],units=[65])):
            bad=call([{**good, **mutation}])
            if bad.returncode != 2 or bad.stdout:
                raise AssertionError(f"accepted malformed wire: {mutation}")
    here = Path(__file__).resolve()
    spec = here.parents[1] / "lean/MoltPython/Spec"
    record_reference_pass(exe,OP,all_inputs,expected,observed,
                          [here,here.with_name("conformance_evidence.py"),spec/"Main.lean",spec/"BytesHexProtocol.lean"])
    print(f"{len(all_inputs)} bytes hex observations matched CPython {sys.version.split()[0]}; 10 invalid wire controls rejected")

if __name__ == "__main__":
    main()
