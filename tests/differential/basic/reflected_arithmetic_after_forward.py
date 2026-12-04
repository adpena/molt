"""Observe the Python numeric wrapper continuation after the forward call."""
import json

def probe(form, starts_same):
    out = []
    fw = "__add__" if form=="add" else "__pow__"
    rv = "__radd__" if form=="add" else "__rpow__"
    class Left: pass
    class Peer: pass
    def forward(self, other, *args):
        out.append("forward")
        other.__class__ = Peer if starts_same else Left
        return NotImplemented
    def reflected(self, other, *args):
        out.append("reflected:" + type(self).__name__)
        return "return"
    for cls in (Left, Peer):
        setattr(cls,fw,forward)
        setattr(cls,rv,reflected)
    left,right=Left(),(Left() if starts_same else Peer())
    try:
        result = left + right if form=="add" else pow(left,right,7) if form=="pow3" else pow(left,right)
    except TypeError:
        result = "TypeError"
    return [form, starts_same, result, out, type(right).__name__]

for form in ("add","pow2","pow3"):
    for starts_same in (False, True):
        print(json.dumps(probe(form, starts_same),separators=(',',':')))

def probe(form, scenario):
    out=[]
    class Base: pass
    class Peer: pass
    class Sub(Base): pass
    marker=object()
    signal=ValueError('forward')
    def forward(self, other, *args):
        out.append('forward')
        if scenario=='accept':return marker
        if scenario=='raise':raise signal
        return NotImplemented
    def reflected(self, other, *args):
        out.append('reflect')
        return NotImplemented if scenario=='priority_declines' else marker
    f='__add__' if form=='add' else '__pow__'
    r='__radd__' if form=='add' else '__rpow__'
    setattr(Base,f,forward)
    setattr(Sub if scenario=='priority_declines' else Peer,r,reflected)
    a,b=Base(),(Sub() if scenario=='priority_declines' else Peer())
    try:
        value=a+b if form=='add' else pow(a,b) if form=='pow2' else pow(a,b,7)
        answer='marker' if value is marker else 'wrong value'
    except ValueError as error:
        answer='same error' if error is signal else 'wrong error'
    except TypeError:
        answer='TypeError'
    return [form,scenario,answer,out]
for form in ('add','pow2','pow3'):
    for scenario in ('live_peer','priority_declines','accept','raise'):
        print(json.dumps(probe(form,scenario),separators=(',',':')))
