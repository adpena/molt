"""Purpose: a try/finally's normal path opens no handler level of its own.

On the normal path CPython runs the finally body with the enclosing handled
exception still visible; only an exception entering the finally replaces it.
A finally that raises chains the pending exception, if any, as __context__.
"""

import sys


def name(value):
    return None if value is None else type(value).__name__


def normal_finally_inside_handler():
    try:
        raise ValueError("outer")
    except ValueError:
        try:
            marker = 1
        finally:
            print("normal finally sees", name(sys.exc_info()[1]), marker)
        try:
            raise KeyError("inner")
        except KeyError:
            print("inner handler sees", name(sys.exc_info()[1]))
        finally:
            print("after inner sees", name(sys.exc_info()[1]))
        print("handler end sees", name(sys.exc_info()[1]))
    print("outside sees", name(sys.exc_info()[1]))


def raising_finally():
    try:
        try:
            pass
        finally:
            raise RuntimeError("from finally")
    except RuntimeError as error:
        print("caught", error, name(error.__context__))
    try:
        try:
            raise ValueError("body")
        finally:
            raise RuntimeError("replaces")
    except RuntimeError as error:
        print("caught", error, name(error.__context__))


def returning_finally():
    try:
        return "body"
    finally:
        print("finally on return sees", name(sys.exc_info()[1]))


def loop_exits():
    out = []
    for i in range(4):
        try:
            if i == 1:
                continue
            if i == 3:
                break
            out.append(i)
        finally:
            out.append(("f", i, name(sys.exc_info()[1])))
    print(out)


def generator_close():
    def gen():
        try:
            yield 1
            yield 2
        finally:
            print("gen finally sees", name(sys.exc_info()[1]))

    g = gen()
    print(next(g))
    g.close()


normal_finally_inside_handler()
raising_finally()
print(returning_finally())
loop_exits()
generator_close()
