import json,sys
from pathlib import Path

def witness(case):
    label,source,streams=case
    trace=[]
    cursors={}
    fail=RuntimeError("mapping failed")
    class Generic:
        def __getitem__(self,key):
            trace.append(key)
            ch=chr(key)
            n=cursors.get(ch,0)
            cursors[ch]=n+1
            actions=streams.get(ch,[["key"]])
            (kind,*tail)=actions[min(n,len(actions)-1)]
            if kind=="key":raise KeyError(key)
            if kind=="index":raise IndexError(key)
            if kind=="lookup":raise LookupError(key)
            if kind=="raise":raise fail
            if kind=="delete":return None
            if kind=="bad":return object()
            return tail[0]
    try:
        result=source.translate(Generic())
    except (ValueError,RuntimeError,TypeError) as e:
        result=dict(error=type(e).__name__,message=str(e),original=e is fail)
    else:
        result=dict(text=[ord(ch) for ch in result])
    return [label,trace,result]

def subclasses():
    trace=[]
    class D(dict):
        def __getitem__(self,key):
            trace.append(key)
            return 120
    class M(dict):
        def __missing__(self,key):
            trace.append(key)
            return 121
    out=[]
    for mode in (D,M):
        for source in ("abba","abba\u2603"):
            trace.clear()
            result=source.translate(mode({ord("b"): 122}))
            out.append([mode.__name__,[ord(x) for x in source],trace.copy(),[ord(x) for x in result]])
    return out

if __name__=="__main__":
    print(json.dumps(dict(scripted=[witness(x) for x in json.loads(Path(sys.argv[1]).read_bytes())],
                          subclasses=subclasses()),separators=(",",":"),ensure_ascii=True))
