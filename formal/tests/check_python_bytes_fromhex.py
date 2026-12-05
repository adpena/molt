"""Check the bounded binary fromhex model against actual pinned CPython."""
from itertools import product
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

from conformance_evidence import compare_rows, read_reply, record_reference_pass

OP = "bytes.fromhex_protocol"

def cases():
    docs = [
        [], [48], [48, 32], [120], [120, 233], [0b0], [65, 70],
        [9, 13, 65, 56, 11, 65, 98, 12], [65, 9, 66], [48, 48, 48, 13],
        [56, 48, 9, 98, 48], [97, 48, 32, 90, 65], [48, 48, 226],
        [120, 0xd800], [48, 48, 0x1f600], [48, 48, 48, 0xa0],
        [55, 54]*33, list(b"".join(f"{i:02x}".encode("ascii") for i in range(256))),
    ]
    for receiver in ("bytes","bytearray","B","A","raises"):
        for kind in ("str","str_sub","bytes","bytearray","memoryview","provider",
                     "provider_raises","noncontiguous","released","other"):
            for units in docs:
                if kind not in ("str","str_sub") and not all(n < 256 for n in units):
                    continue
                if kind=="noncontiguous" and len(units)<2:
                    continue
                yield dict(receiver=receiver,input=kind,units=units)
    alphabet = (0, 9, 11, 32, 48, 57, 66, 97, 103, 255)
    for length in range(4):
        for units in product(alphabet, repeat=length):
            yield dict(receiver="bytes",input="str",units=list(units))
            yield dict(receiver="bytes",input="bytes",units=list(units))

def oracle(row):
    events = []
    same = RuntimeError("observer failed")
    class S(str):
        def __len__(self):
            events.append("str.len")
            return 0
        def __getitem__(self, index):
            events.append("str.getitem")
            return "x"
    class Provider:
        def __init__(self, data, raises=False):
            self.data=data
            self.raises=raises
        def __buffer__(self, flags):
            events.append(f"acquire:{flags}")
            if self.raises:
                raise same
            return memoryview(self.data)
        def __release_buffer__(self, view):
            events.append("release")
    class Other:
        def __bytes__(self):
            events.append("bytes")
            return b"12"
        def __str__(self):
            events.append("str")
            return "12"
    class B(bytes):
        def __new__(cls, value):
            events.append("new:"+type(value).__name__)
            return super().__new__(cls,value)
    class A(bytearray):
        def __new__(cls,value):
            events.append("new:"+type(value).__name__)
            return super().__new__(cls,value)
        def __init__(self,value):
            events.append("init:"+type(value).__name__)
            super().__init__(value)
    class Raises(bytearray):
        def __new__(cls,value):
            events.append("new:"+type(value).__name__)
            raise same
    receiver={"bytes":bytes,"bytearray":bytearray,"B":B,"A":A,"raises":Raises}[row["receiver"]]
    k,units = row["input"],row["units"]
    if k in ("str","str_sub"):
        raw="".join(map(chr,units))
        obj=raw if k=="str" else S(raw)
    else:
        raw=bytes(units)
        if k=="bytes": obj=raw
        elif k=="bytearray": obj=bytearray(raw)
        elif k=="memoryview": obj=memoryview(raw)
        elif k=="provider": obj=Provider(raw)
        elif k=="provider_raises": obj=Provider(raw,True)
        elif k=="released":
            obj=memoryview(raw)
            obj.release()
        elif k=="noncontiguous":
            obj=memoryview(bytes(x for value in raw for x in (value,255)))[::2]
        elif k=="other": obj=Other()
        else: raise AssertionError(k)
    try:
        result=receiver.fromhex(obj)
    except Exception as exc:
        msg=str(exc)
        pos=re.fullmatch(r"non-hexadecimal number found in fromhex\(\) arg at position (\d+)",msg)
        type_message = ("fromhex() argument must be str, not " if sys.version_info.minor<14
                        else "fromhex() argument must be str or bytes-like, not ") + (
                            type(obj).__name__ if sys.version_info.minor<14 else type(obj).__qualname__)
        if isinstance(exc,ValueError) and pos:
            error=dict(kind="ValueError:position",index=int(pos[1]))
        elif isinstance(exc,ValueError) and msg=="fromhex() arg must contain an even number of hexadecimal digits":
            error=dict(kind="ValueError:odd")
        elif isinstance(exc,ValueError) and msg=="operation forbidden on released memoryview object":
            error=dict(kind="ValueError:released")
        elif isinstance(exc,BufferError) and msg=="memoryview: underlying buffer is not C-contiguous":
            error=dict(kind="BufferError:contiguity")
        elif isinstance(exc,TypeError) and msg==type_message:
            error=dict(kind="TypeError:argument")
        elif exc is same:
            error=dict(kind="RuntimeError",same=True)
        else:
            error=dict(kind=type(exc).__name__+":"+msg)
        return dict(trace=events,error=error,result=None,value=None)
    return dict(trace=events,error=None,result=type(result).__name__,value=list(result))

def main():
    if sys.implementation.name!="cpython":
        raise SystemExit("CPython oracle required")
    exe=Path(sys.argv[1]).resolve(strict=True)
    inputs=[dict(row,minor=sys.version_info.minor) for row in cases()]
    expected=[oracle(row) for row in inputs]
    got=[]
    with tempfile.TemporaryDirectory(prefix="molt-fromhex-oracle-") as root:
        req=Path(root)/"request.json"
        def call(rows):
            req.write_text(json.dumps(dict(version=1,operation=OP,inputs=rows)))
            return subprocess.run([exe,req],capture_output=True,text=True,timeout=30)
        for start in range(0,len(inputs),256):
            batch=inputs[start:start+256]
            observed=read_reply(exe,OP,call(batch),len(batch))
            compare_rows(exe,OP,batch,expected[start:start+len(batch)],observed)
            got.extend(observed)
        for step in (dict(units=[0x110000]),dict(units=[True]),dict(input="bytes",units=[256]),
                     dict(input="noncontiguous",units=[65]),dict(receiver="ordinary"),
                     dict(minor=11),dict(input="no-such-kind")):
            bad=call([{**inputs[0],**step}])
            if bad.returncode!=2 or bad.stdout: raise AssertionError(step)
    here=Path(__file__).resolve()
    spec=here.parents[1]/"lean/MoltPython/Spec"
    record_reference_pass(exe,OP,inputs,expected,got,
                          [here,here.with_name("conformance_evidence.py"),spec/"Main.lean",spec/"BytesFromHex.lean"])
    print(f"{len(inputs)} fromhex observations matched CPython {sys.version.split()[0]}; 7 invalid wire controls rejected.")

if __name__=="__main__":
    main()
