from itertools import product
import json

class Text(str):
    def __str__(self):
        raise RuntimeError("unexpected conversion")
    def __eq__(self, _):
        raise RuntimeError("unexpected equality")
    def __len__(self):
        raise RuntimeError("unexpected length")

def kind(value, subclass):
    return Text(value) if subclass else value

def track():
    spans=(
        ("first_last","left:middle:right",":"),
        ("missing","leftmiddleright",":"),
        ("whole","abcdefghijklmn","abcdefghijklmn"),
        ("none","abcdefgh",None),
        ("numeric","abcdefgh",1),
        ("empty_sep","abcdefgh",""),
        ("empty_source","","xx"),
        ("wide","A😀B😀C","😀"),
        ("surrogate","A\ud800B\ud800C","\ud800"),
        ("wide_separator_absent","abcdefgh","\ud800"),
        ("prefix","🦊abcdef","🦊"),
        ("suffix","abcdef🦊","🦊"),
        ("overlap","aaaaa","aaa"),
        ("mixed_repeated","éA😀a🦊😀a尾","😀a"),
        ("scalar_not_surrogate_pair","A😀B","\ud83d\ude00"),
    )
    out=[]
    for (label,s,q),rsub,ssub,op in product(spans,(False,True),(False,True),("partition","rpartition")):
        if not isinstance(q,str) and ssub:continue
        source=kind(s,rsub)
        sep=kind(q,ssub) if isinstance(q,str) else q
        fn=getattr(str,op)
        entry=dict(label=label,source=s,separator=q,receiver_subclass=rsub,separator_subclass=ssub,op=op)
        try:
            result=fn(source,sep)
        except (TypeError,ValueError,RuntimeError) as e:
            entry.update(result=dict(error=type(e).__name__,message=str(e)))
        else:
            entry.update(result=dict(values=result, exact=tuple(type(x) is str for x in result),
                       shares_separator=result[1] is sep if isinstance(q,str) and q else None,
                       shares_receiver=(result[0] is source if op=="partition" else result[2] is source),
                       returned_exact_tuple=type(result) is tuple))
        out.append(entry)
    return out

if __name__=="__main__":
    print(json.dumps(track(),ensure_ascii=True,separators=(",",":")))
