events = []
fault = LookupError("truth")

class Token:
    def __init__(self, value):
        self.value = value

    def __bool__(self):
        events.append("truth")
        if self.value is None:
            raise fault
        return self.value

class Source:
    def __init__(self, result):
        self.result = result

    def __eq__(self, other):
        events.append("compare")
        return self.result

    def read(self):
        events.append("read")
        return self.result

def choose(left, right, default):
    selected = left.read()
    if left == right:
        return selected
    return default

def negate(left, right):
    if not left:
        return right
    return left

def comparison_value(left, right):
    return left == right

default = object()
for flag in [True, False, None]:
    token = Token(flag)
    source = Source(token)
    events.clear()
    assert comparison_value(source, default) is token
    assert events == ["compare"]
    events.clear()
    try:
        selected = choose(source, default, default)
    except LookupError as caught:
        assert caught is fault
        trace = caught.__traceback__.tb_next
        assert trace.tb_frame.f_code.co_name == "choose"
        position = list(trace.tb_frame.f_code.co_positions())[trace.tb_lasti // 2]
        assert position == (28, 28, 7, 20)
        print("choose", trace.tb_lineno, position)
        assert flag is None
        selected = None
    else:
        assert selected is (token if flag else default)
    assert events == ["read", "compare", "truth"]
    print(flag, tuple(events))
    if flag is not None:
        events.clear()
        assert negate(token, default) is (token if flag else default)
        assert events == ["truth"]


def member(item, container: str = "abc"):
    return item in container


class Bag:
    def __contains__(self, item):
        events.append("contains")
        if item is default:
            raise fault
        return True


assert member("b")
events.clear()
assert member("item", Bag())
try:
    member(default, Bag())
except LookupError as caught:
    assert caught is fault
else:
    raise AssertionError("missing containment exception")
assert events == ["contains", "contains"]
print("containment", tuple(events))


class Tracked:
    def __del__(self):
        events.append("release")


class Factory:
    def make(self):
        events.append("create")
        return Tracked()

    def observe(self, value):
        events.append("observe")
        return value


def replace_local(factory):
    current = factory.make()
    current = factory.make()
    return factory.observe(current)


events.clear()
survivor = replace_local(Factory())
assert events == ["create", "create", "release", "observe"]
del survivor
assert events[-2:] == ["observe", "release"]
print("assignment", tuple(events))
