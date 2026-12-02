"""Reference callback exception custody against CPython sequence APIs."""
import ctypes
from itertools import product

f=ctypes.pythonapi.PySequence_Fast
f.argtypes = (ctypes.py_object, ctypes.c_char_p)
f.restype = ctypes.py_object
sl=ctypes.pythonapi.PyList_SetSlice
sl.argtypes = (ctypes.py_object, ctypes.c_ssize_t, ctypes.c_ssize_t, ctypes.py_object)
sl.restype = ctypes.c_int

def observe(row):
    api, stage, error, ambient_on = (row[k] for k in ('api','stage','error','ambient'))
    ambient = ValueError("ambient")
    origin = (TypeError if error == "type" else LookupError)("original")
    cause = RuntimeError("explicit cause")
    events, target = [], [1, 2, 3]
    def hit(event):
        events.append(event)
        if event==stage:
            target.append(9)
            raise origin from cause
    class Original:
        def __iter__(self):
            hit('second')
            return self
        def __length_hint__(self):
            hit('hint')
            return 1
        def __next__(self):
            hit('next')
            raise StopIteration
    class Source:
        def __iter__(self):
            hit('first')
            return Original()
    def observe_op():
        try:
            rhs=Source()
            if api == "fast":
                f(rhs, b"fast message")
            elif api == "c-slice":
                sl(target, 0, 2, rhs)
            elif api == "syntax":
                target[:2] = rhs
            else:
                target[:3:2] = rhs
        except BaseException as exc:
            return [events,type(exc).__name__,str(exc),exc is origin,
                    exc.__cause__ is cause,exc.__context__ is ambient,
                    exc.__context__ is origin,exc.__suppress_context__,target]
        return [events,"ok","",False,False,False,False,False,target]
    if not ambient_on:
        return observe_op()
    try:
        raise ambient
    except ValueError:
        return observe_op()

def cases():
    for api,stage,kind,ambient in product(('fast','c-slice','syntax','strided'),
                                         ('first','second','hint','next'),
                                         ('type','lookup'),(False,True)):
        yield dict(api=api,stage=stage,error=kind,ambient=ambient)

