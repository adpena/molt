from itertools import product
import json, subprocess, sys
from pathlib import Path
def all_words(alphabet, max_len):
    return [list(w) for n in range(max_len+1) for w in product(alphabet,repeat=n)]
hays=all_words([0,128,255],3)
affs=all_words([0,128,255],2)+[[0,128,255,0],None]
class ByteSubclass(bytes): pass
class MutableSubclass(bytearray): pass
receivers={'bytes':bytes,'bytes-subclass':ByteSubclass,'bytearray':bytearray,'bytearray-subclass':MutableSubclass}
from conformance_evidence import compare_rows, read_reply, record_reference_pass
import tempfile

OP = "bytes.affix_identity"

def main() -> None:
    if sys.implementation.name != "cpython":
        raise SystemExit("CPython oracle required")
    exe = Path(sys.argv[1]).resolve(strict=True)
    rows=[]; expected=[]
    for recv,edge,h,a in product(receivers,('prefix','suffix'),hays,affs):
     for view in ('bytes','bytearray','memoryview') if a is not None else ('none',):
        rows.append(dict(receiver=recv,edge=edge,hay=h,affix=a))
        py=receivers[recv](h)
        v=(None if a is None else {'bytes':bytes,'bytearray':bytearray,'memoryview':lambda p:memoryview(bytes(p))}[view](a))
        try:
            got=py.removeprefix(v) if edge=='prefix' else py.removesuffix(v)
        except TypeError:
            assert a is None
            expected.append(dict(kind='TypeError')); continue
        base_type=bytearray if recv.startswith('bytearray') else bytes
        assert type(got) is base_type
        expected.append(dict(kind='reuse' if got is py else 'fresh',payload=list(got),type=base_type.__name__))
        if base_type is bytearray:
            got.append(42); assert list(py)==h
    invalid=[{'receiver':'memoryview','edge':'prefix','hay':[],'affix':[]},
             {'receiver':'bytes','edge':'inner','hay':[],'affix':[]},
             {'receiver':'bytes','edge':'prefix','hay':[256],'affix':[]},
             {'receiver':'bytes','edge':'suffix','hay':[],'affix':[-1]},
             {'receiver':'bytes','edge':'prefix','hay':[]}]
    observed=[]
    with tempfile.TemporaryDirectory(prefix="molt-binary-affix-oracle-") as root:
        request=Path(root)/"request.json"
        def call(chunk):
            request.write_text(json.dumps(dict(version=1,operation=OP,inputs=chunk)))
            return subprocess.run([exe,request],capture_output=True,text=True,timeout=30)
        for start in range(0,len(rows),2048):
            chunk=rows[start:start+2048]
            got=read_reply(exe,OP,call(chunk),len(chunk))
            compare_rows(exe,OP,chunk,expected[start:start+len(chunk)],got)
            observed.extend(got)
        for bad in invalid:
            reply=call([bad])
            if reply.returncode != 2 or reply.stdout:
                raise AssertionError(f"accepted malformed wire: {bad!r}")
    here=Path(__file__).resolve()
    spec=here.parents[1]/"lean/MoltPython/Spec"
    record_reference_pass(exe,OP,rows,expected,observed,[here,here.with_name("conformance_evidence.py"),spec/"Main.lean",spec/"BinaryAffix.lean"])
    print(f"{len(rows)} binary affix observations matched CPython {sys.version.split()[0]}; {len(invalid)} invalid wire controls rejected")

if __name__=="__main__":
    main()
