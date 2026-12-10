"""Check keyword binding, conversion order, saturation, and signed zero."""
import math


def observe(label, action):
    try:
        print(label, action().hex())
    except (TypeError, ValueError, RuntimeError) as exc:
        print(label, type(exc).__name__)


observe("default", lambda: math.nextafter(1.0, 2.0))
observe("none", lambda: math.nextafter(1.0, 2.0, steps=None))
observe("zero", lambda: math.nextafter(-0.0, 0.0, steps=0))
observe("clamp", lambda: math.nextafter(-math.inf, math.inf, steps=1 << 200))
observe("bool", lambda: math.nextafter(1.0, 2.0, steps=True))
observe("negative", lambda: math.nextafter(1.0, 1.0, steps=-1))
observe("negative-large", lambda: math.nextafter(1.0, 2.0, steps=-(1 << 200)))
observe("not-index", lambda: math.nextafter(1.0, 2.0, steps=2.0))
observe("positional-steps", lambda: math.nextafter(1.0, 2.0, 1))
observe("keyword-x", lambda: math.nextafter(x=1.0, y=2.0, steps=1))
observe("wrong-keyword", lambda: math.nextafter(1.0, 2.0, count=1))
observe("left-zero", lambda: math.nextafter(-5e-324, 1.0, steps=1))
observe("right-zero", lambda: math.nextafter(5e-324, -1.0, steps=1))
observe("past-left-zero", lambda: math.nextafter(-5e-324, 1.0, steps=2))
observe("past-right-zero", lambda: math.nextafter(5e-324, -1.0, steps=2))

seen = []
failure = RuntimeError("index sentinel")


class Float:
    def __init__(self, tag, value):
        self.tag = tag
        self.value = value

    def __float__(self):
        seen.append(self.tag)
        return self.value


class Step:
    def __init__(self, value):
        self.value = value

    def __index__(self):
        seen.append("index")
        if self.value is failure:
            raise failure
        return self.value


observe("index", lambda: math.nextafter(Float("left", 1.0), Float("right", 2.0), steps=Step(3)))
print(seen)
seen.clear()
observe("invalid-index", lambda: math.nextafter(Float("left", 1.0), Float("right", 2.0), steps=Step(1.0)))
print(seen)
seen.clear()
try:
    math.nextafter(Float("left", 1.0), Float("right", 2.0), steps=Step(failure))
except RuntimeError as exc:
    print("index-error-is-same", exc is failure, seen)
else:
    raise AssertionError("index error swallowed")
