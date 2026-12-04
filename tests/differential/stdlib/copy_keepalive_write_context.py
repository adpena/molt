import copy
import sys


class SeedKey:
    def __init__(self, memo_id, missing, replacement, trace):
        self.memo_id = memo_id
        self.missing = missing
        self.replacement = replacement
        self.trace = trace
        self.armed = False

    def __hash__(self):
        return hash(self.memo_id)

    def __eq__(self, other):
        if self.armed and other == self.memo_id:
            self.trace.append(("write", sys.exception() is self.missing))
            raise self.replacement
        return False


class Appender:
    def __init__(self, key):
        self.key = key

    def append(self, original):
        self.key.trace.append(("append", sys.exception() is None))
        self.key.armed = True
        raise self.key.missing


class ChildKeyError(KeyError):
    pass


for kind in (KeyError, ChildKeyError):
    memo = {}
    trace = []
    missing = kind("append")
    replacement = ValueError("write")
    key = SeedKey(id(memo), missing, replacement, trace)
    memo[key] = None
    memo[id(memo)] = Appender(key)
    try:
        copy.deepcopy([[]], memo)
    except Exception as error:
        print(kind.__name__, trace, error is replacement, error.__context__ is missing)
    else:
        print(kind.__name__, "unexpected return")
