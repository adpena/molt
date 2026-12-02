from itertools import product
import json

def observe(target, fallback, failure):
    seen=[]
    original_error=LookupError(failure)
    class Number:
        def __init__(self, token): self.token=token
        def __iadd__(self, _):
            seen.append("iadd")
            if failure == "iadd": raise original_error
            return NotImplemented if fallback else Number("inplace")
        def __add__(self, _):
            seen.append("add")
            if failure == "add": raise original_error
            return Number("binary")
    first = Number("first")
    second = Number("second")
    slots=[first,second]
    class Index:
        n=0
        def __index__(self):
            current = self.n
            seen.append(["index",current])
            self.n+=1
            if (failure == "store" and current == 1 or failure == "load" and current == 0):
                raise original_error
            return current
    class Property:
        def __init__(self,label): self.label=label
        def __get__(self,obj,owner):
            seen.append(["get",self.label])
            if failure == "load": raise original_error
            return slots[0]
        def __set__(self,obj,value):
            seen.append(["set",self.label,value.token])
            if failure == "store": raise original_error
            slots[1]=value
    class Box: x=Property("old")
    box=Box()
    def receiver():
        seen.append("receiver")
        return box if target=="attribute" else slots
    def key():
        seen.append("key")
        return Index()
    def rhs():
        seen.append("rhs")
        if target=="attribute": Box.x=Property("new")
        if failure == "rhs": raise original_error
        return 1
    try:
        if target=="attribute":
            receiver().x += rhs()
        else:
            receiver()[key()] += rhs()
        result=["returned"]
    except LookupError as e:
        result=["error",e is original_error]
    return [seen,result,[item.token for item in slots]]

def cases():
    return ((t,f,m) for t,f,m in product(("attribute","subscript"),(False,True),
                                          ("none","load","rhs","iadd","add","store"))
            if not (m=="add" and not f))

if __name__=="__main__":
    print(json.dumps([[c,observe(*c)] for c in cases()],separators=(",",":")))
