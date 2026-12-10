"""Width conversion and strict truth testing precede the batched body."""
from itertools import batched
from sys import version_info


def run(width, truth, source, with_strict):
    trace = []
    index_error = ArithmeticError("width")
    truth_error = LookupError("truth")
    source_error = UnicodeError("source")

    class Width:
        def __index__(self):
            trace.append("index")
            if width is None:
                raise index_error
            return width

    class Strict:
        def __bool__(self):
            trace.append("truth")
            if truth is None:
                raise truth_error
            return truth

    class Source:
        def __iter__(self):
            trace.append("iter")
            if not source:
                raise source_error
            return iter((1, 2))

    try:
        if with_strict:
            result = batched(Source(), Width(), strict=Strict())
        else:
            result = batched(Source(), Width())
    except (TypeError, ValueError, OverflowError, ArithmeticError, LookupError, UnicodeError) as exc:
        if type(exc) is ArithmeticError:
            assert exc is index_error
        if type(exc) is LookupError:
            assert exc is truth_error
        if type(exc) is UnicodeError:
            assert exc is source_error
        return type(exc).__name__, trace
    assert list(result) == [(1, 2)]
    return "OK", trace


assert run(2, None, True, False) == ("OK", ["index", "iter"])
assert run(None, None, True, False) == ("ArithmeticError", ["index"])
if version_info[:2] < (3, 13):
    assert run(2, True, True, True) == ("TypeError", [])
    assert run(None, None, False, True) == ("TypeError", [])
else:
    assert run(None, None, False, True) == ("ArithmeticError", ["index"])
    assert run(1 << 80, None, False, True) == ("OverflowError", ["index"])
    assert run(0, None, False, True) == ("LookupError", ["index", "truth"])
    assert run(0, True, False, True) == ("ValueError", ["index", "truth"])
    assert run(2, None, False, True) == ("LookupError", ["index", "truth"])
    assert run(2, None, True, True) == ("LookupError", ["index", "truth"])
    assert run(2, True, False, True) == ("UnicodeError", ["index", "truth", "iter"])
    assert run(2, False, True, True) == ("OK", ["index", "truth", "iter"])

print("batched constructor order ok")
