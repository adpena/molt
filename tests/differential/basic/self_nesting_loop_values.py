"""Values nested in themselves once per loop iteration (HF-1042).

The compiler's closed-world discovery used to climb one result level per
fixpoint round on these loops and stop with a panic. gettext's expression
parser and os have this shape, so `import argparse` failed to build.
"""

import argparse
import gettext


def depth(value):
    count = 0
    while isinstance(value, (list, tuple)):
        value = value[0] if isinstance(value, list) else value[-1]
        count += 1
    return count, value


def nest_list(n):
    x = 0
    for _ in range(n):
        x = [x]
    return x


def nest_tuple(n):
    x = "leaf"
    for _ in range(n):
        x = (x,)
    return x


def parse_chain(tokens):
    node = tokens[0]
    for token in tokens[1:]:
        node = ("binop", token, node)
    return node


print(depth(nest_list(10)))
print(depth(nest_tuple(25)))
print(parse_chain(["a", "+", "b", "*", "c"]))

x = 1
for _ in range(5):
    x = [x, x]
print(len(x), depth(x))

parser = argparse.ArgumentParser(prog="demo")
parser.add_argument("--n", type=int, default=3)
print(parser.parse_args(["--n", "5"]).n, gettext.gettext("hello"))
