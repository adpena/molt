import copy

class SubKeyError(KeyError):
    pass

class MemoCollision:
    def __init__(self, target_id, error, trace):
        self.target_id = target_id
        self.error = error
        self.trace = trace
        self.armed = False
        self.fired = False

    def __hash__(self):
        return hash(self.target_id)

    def __eq__(self, other):
        if other == self.target_id and self.armed and not self.fired:
            self.fired = True
            self.trace.append("tuple memo lookup")
            raise self.error
        return False

class ArmsDuringCopy:
    def __init__(self, trace):
        self.trace = trace

    def __deepcopy__(self, memo):
        self.key.armed = True
        self.trace.append("child")
        return self

def tuple_probe(error):
    trace = []
    child = ArmsDuringCopy(trace)
    item = (child,)
    key = MemoCollision(id(item), error, trace)
    child.key = key
    memo = {key: "seed"}
    memo[id(memo)] = []
    try:
        result = copy.deepcopy([item], memo)
    except Exception as exc:
        print("tuple", type(error).__name__, trace, "raised", exc is error)
    else:
        print("tuple", type(error).__name__, trace, "returned", result[0] is item)

class AppendFailure:
    def __init__(self, error, trace):
        self.error = error
        self.trace = trace

    def append(self, value):
        self.trace.append("append")
        raise self.error

def keepalive_probe(error):
    trace = []
    root = [[]]
    memo = {}
    bad = AppendFailure(error, trace)
    memo[id(memo)] = bad
    try:
        result = copy.deepcopy(root, memo)
    except Exception as exc:
        print("keepalive", type(error).__name__, trace, "raised",
              exc is error, memo[id(memo)] is bad)
    else:
        kept = memo[id(memo)]
        print("keepalive", type(error).__name__, trace, "returned",
              kept[0] is root[0], kept[1] is root, memo[id(root)] is result)

for cls in (KeyError, SubKeyError, RuntimeError):
    tuple_probe(cls("probe"))
    keepalive_probe(cls("append"))
