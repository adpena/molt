"""Purpose: a caught local raise answers its readers exactly as the real exception would.

Each loop raises inside a function and catches it there, so the compiler may keep
the exception virtual. Every reader below must print CPython's result, including
the readers that force the real object to exist (escapes, handled-state reads,
traceback reads, Python code running inside the handler).
"""

import sys


def str_reader(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            out.append(str(e))
    return out


def str_reader_text(n):
    out = []
    for i in range(n):
        try:
            raise LookupError("item %d" % i)
        except LookupError as e:
            out.append(str(e))
    return out


def str_reader_empty(n):
    out = []
    for _ in range(n):
        try:
            raise RuntimeError()
        except RuntimeError as e:
            out.append(str(e))
    return out


def str_reader_key_error(n):
    # KeyError has its own str slot: str(KeyError(k)) is repr(k).
    out = []
    for i in range(n):
        try:
            raise KeyError("k%d" % i)
        except KeyError as e:
            out.append(str(e))
    return out


def repr_reader(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            out.append(repr(e))
    return out


def args_reader(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            first = e.args
            out.append((first, first is e.args))
    return out


def type_reader(n):
    out = []
    for i in range(n):
        try:
            raise ZeroDivisionError(i)
        except ArithmeticError as e:
            out.append(
                (
                    type(e) is ZeroDivisionError,
                    type(e).__name__,
                    isinstance(e, ArithmeticError),
                    isinstance(e, LookupError),
                )
            )
    return out


def truth_reader(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            out.append(bool(e))
            if e:
                out.append("truthy")
    return out


def fused_int_reader(n):
    total = 0
    for i in range(n):
        try:
            if i % 3 == 0:
                raise ValueError(i - 5)
            total += i
        except ValueError as e:
            total += int(str(e))
    return total


def fused_int_reader_text(values):
    out = []
    for value in values:
        try:
            raise ValueError(value)
        except ValueError as e:
            try:
                out.append(int(str(e)))
            except ValueError as inner:
                out.append(("bad", str(inner), type(inner.__context__).__name__))
    return out


def fused_int_reader_big(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(10**20 + i)
        except ValueError as e:
            out.append(int(str(e)))
    return out


class Loud:
    def __str__(self):
        handled = sys.exception()
        return "loud(%s)" % type(handled).__name__


def user_str_sees_the_exception(n):
    out = []
    for _ in range(n):
        try:
            raise ValueError(Loud())
        except ValueError as e:
            out.append(str(e))
    return out


class Accumulator:
    def __init__(self):
        self.seen = []

    def __iadd__(self, other):
        handled = sys.exception()
        self.seen.append((other, type(handled).__name__, handled.args))
        return self


def generic_add_sees_the_exception(n):
    acc = Accumulator()
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            acc += int(str(e))
    return acc.seen


def sum_crosses_the_inline_window(n):
    total = 2**46 - 3
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            total += int(str(e))
    return total


def handled_state_reader(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            out.append(sys.exception() is e)
    return out


def traceback_reader(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            # The raise's own line, as an offset: WASM has no source text.
            tb = e.__traceback__
            length = 1
            while tb.tb_next is not None:
                tb = tb.tb_next
                length += 1
            first = traceback_reader.__code__.co_firstlineno
            out.append((tb.tb_lineno - first, tb.tb_frame.f_code.co_name, length))
    return out


def context_reader(n):
    out = []
    for i in range(n):
        try:
            raise KeyError("outer")
        except KeyError:
            try:
                raise ValueError(i)
            except ValueError as e:
                out.append((type(e.__context__).__name__, e.__context__.args))
    return out


escaped = []


def escape_reader(n):
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            escaped.append(e)
    return [(x.args, x.__traceback__ is not None) for x in escaped]


def new_error_in_handler(n):
    out = []
    for i in range(n):
        try:
            try:
                raise ValueError(i)
            except ValueError:
                raise TypeError("t%d" % i)
        except TypeError as t:
            out.append((t.args, type(t.__context__).__name__, t.__context__.args))
    return out


def unmatched_clause(n):
    out = []
    for i in range(n):
        try:
            try:
                raise ValueError(i)
            except KeyError:
                out.append("wrong")
        except ValueError as e:
            out.append(e.args)
    return out


def control_flow_in_handler(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            if i == 1:
                continue
            if i == 3:
                break
            out.append(str(e))
    return out


def return_from_handler(i):
    try:
        raise ValueError(i)
    except ValueError as e:
        return int(str(e)) * 2


def nested_try_in_handler(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            try:
                out.append(str(e))
            except Exception:
                out.append("never")
    return out


def loop_in_handler(n):
    out = []
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            for j in range(2):
                out.append(int(str(e)) + j)
    return out


def generator_in_handler(n):
    for i in range(n):
        try:
            raise ValueError(i)
        except ValueError as e:
            yield str(e)
            yield sys.exception() is e


print("str", str_reader(4))
print("str text", str_reader_text(3))
print("str empty", str_reader_empty(2))
print("str key", str_reader_key_error(2))
print("repr", repr_reader(3))
print("args", args_reader(3))
print("type", type_reader(2))
print("truth", truth_reader(2))
print("fused", fused_int_reader(30))
print("fused text", fused_int_reader_text(["12", " 7 ", "x", True, -4]))
print("fused big", fused_int_reader_big(2))
print("user str", user_str_sees_the_exception(2))
print("generic add", generic_add_sees_the_exception(3))
print("window", sum_crosses_the_inline_window(6))
print("handled", handled_state_reader(3))
print("traceback", traceback_reader(2))
print("context", context_reader(2))
print("escape", escape_reader(3))
print("new error", new_error_in_handler(2))
print("unmatched", unmatched_clause(2))
print("control flow", control_flow_in_handler(6))
print("return", [return_from_handler(i) for i in range(3)])
print("nested", nested_try_in_handler(2))
print("loop", loop_in_handler(2))
print("generator", list(generator_in_handler(2)))
print("after", sys.exception())
