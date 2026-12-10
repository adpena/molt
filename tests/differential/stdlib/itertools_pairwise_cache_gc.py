"""A pairwise cached operand may close an unreachable cycle."""
import gc
import itertools
import json
import weakref


class Operand:
    pass


class Two:
    def __init__(self):
        self.a = Operand()
        self.b = Operand()
    def __iter__(self):
        return self
    def __next__(self):
        if self.a is None and self.b is None:
            raise StopIteration
        a = self.a
        self.a, self.b = self.b, None
        return a


def detached(backs, keep):
    src = Two()
    wr = weakref.ref(src.a), weakref.ref(src.b)
    pair = itertools.pairwise(src)
    del src
    first = next(pair)
    if backs:
        first[0].back = pair
    assert next(pair, None) is None
    assert next(pair, None) is None
    if not keep:
        del first
    with_wrapper = [w() is not None for w in wr]
    del pair
    after_wrapper = [w() is not None for w in wr]
    if keep:
        del first
    after_tuple = [w() is not None for w in wr]
    gc.collect()
    after_gc = [w() is not None for w in wr]
    return with_wrapper, after_wrapper, after_tuple, after_gc


current = gc.isenabled()
gc.disable()
try:
    for backs in (False, True):
        for keep in (False, True):
            print(json.dumps([backs, keep, detached(backs, keep)]))
finally:
    if current:
        gc.enable()
