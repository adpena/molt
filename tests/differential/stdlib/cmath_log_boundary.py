"""Observe complex log call effects and statuses, not floating-point result bits."""
import cmath
import math

values = [0j,complex(-0.,-0.), complex(-0.,0.),complex(0.,-0.),
          1+0j,complex(1.,-0.),2+0j,-1+0j,1j,complex(math.inf,0),
          complex(math.nan,0),complex(0,-math.inf),complex(math.nan,math.inf),
          "wrong type", RuntimeError("callback")]
class Operand:
    def __init__(self, name, value, trace):
        self.name, self.value, self.trace = name, value, trace
    def __complex__(self):
        self.trace.append(self.name)
        if isinstance(self.value, RuntimeError):
            raise self.value
        return self.value

def stage(kind, error=None):
    if kind == "raised":
        return {"kind": "raised", "error": error}
    return {"kind": "numeric", "status": "domain" if kind == "zero" else "clear",
            "zero_output_pair": kind == "one"}


def observations():
    states = ([stage("zero")] * 4 + [stage("one")] * 2 + [stage("other")] * 7
              + [stage("raised", "TypeError"), stage("raised", "RuntimeError")])
    for x, nx in zip(values, states, strict=True):
        for y, by in zip([None] + values, [None] + states, strict=True):
            trace = []
            first = Operand("x", x, trace)
            try:
                if y is None:
                    cmath.log(first)
                else:
                    cmath.log(first, Operand("base", y, trace))
                result = "value"
            except (TypeError, ValueError, RuntimeError) as exc:
                result = type(exc).__name__
            yield {"numerator": nx, "base": by}, {"attempts": trace, "result": result}


def direct_controls():
    class NoCall:
        def __complex__(self):
            raise RuntimeError("must not be reached")
    outputs = []
    for x, y in ((0, 10**1000), (10**1000, NoCall()), (2, complex(1, math.ulp(0.)))):
        try:
            cmath.log(x, y)
        except (TypeError, ValueError, OverflowError, RuntimeError) as exc:
            outputs.append(type(exc).__name__)
        else:
            outputs.append("value")
    for x in (0j, 1+0j, 2+0j):
        try:
            cmath.log(x, None)
        except TypeError:
            outputs.append("explicit-None-TypeError")
        else:
            outputs.append("explicit-None-value")
    return outputs


def fallback_controls():
    class Witness(Exception):
        pass
    error = Witness("exact instance")
    trace = []
    verified = []

    class Both:
        def __complex__(self):
            trace.append("complex")
            raise error

        def __float__(self):
            trace.append("unexpected float")
            return 2.

    class Real:
        def __float__(self):
            trace.append("float")
            return 2.

    class Index:
        def __index__(self):
            trace.append("index")
            return 2

    for obj, event in ((Real(), "float"), (Index(), "index")):
        trace.clear()
        z = cmath.log(0, obj)
        verified.append(z.real == float("-inf") and trace == [event])
    for args in ((Both(), Real()), (0, Both())):
        trace.clear()
        try:
            cmath.log(*args)
        except Witness as exc:
            verified.append(exc is error and trace == ["complex"])
        else:
            verified.append(False)
    return verified


if __name__ == "__main__":
    for _, obs in observations():
        print(obs["result"], ",".join(obs["attempts"]))
    print(direct_controls())
    print(fallback_controls())
