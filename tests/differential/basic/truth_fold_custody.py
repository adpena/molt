events = []
class Token:
    def __init__(self, name):
        self.name = name
    def __del__(self):
        events.append("drop:" + self.name)

class Input:
    def __init__(self, mode):
        self.mode = mode
    def __iter__(self):
        events.append("iter")
        return map(self.mode, One())
class One:
    def __init__(self):
        self.used = False
    def __iter__(self):
        return self
    def __next__(self):
        if self.used:
            events.append("next:end")
            raise StopIteration
        self.used = True
        events.append("next:item")
        return 1
    def __del__(self):
        events.append("drop:iterator")

def stop(_):
    events.append("producer:stop")
    raise StopIteration(Token("stop-payload"))

class StopSub(StopIteration):
    pass

def substop(_):
    events.append("producer:substop")
    raise StopSub(Token("substop-payload"))

marker = ValueError("producer")
def fail(_):
    events.append("producer:error")
    raise marker

truth_stop = StopIteration("truth")
class Truth:
    def __init__(self, value):
        self.value = value
    def __bool__(self):
        events.append("bool")
        if self.value == "stop":
            raise truth_stop
        return self.value
    def __del__(self):
        events.append("drop:item")

def yes(_):
    return Truth(True)
def no(_):
    return Truth(False)
def bad_truth(_):
    return Truth("stop")

class NoIter:
    def __iter__(self):
        events.append("iter:error")
        raise marker

for fold in (all, any):
    for tag, factory in (("stop", stop), ("substop", substop), ("fail", fail),
                         ("yes", yes), ("no", no), ("truth-stop", bad_truth),
                         ("iter-error", None)):
        events.clear()
        try:
            value = fold(Input(factory) if factory else NoIter())
            result = repr(value)
        except (StopIteration, ValueError) as exc:
            expected = truth_stop if tag == "truth-stop" else marker if tag in ("fail", "iter-error") else None
            result = type(exc).__name__ + ":" + str(exc is expected)
            exc.__traceback__ = None
        print(fold.__name__, tag, result, ",".join(events))
