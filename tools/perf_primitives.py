"""The primitive instruction programs: one declaration of workload bytes.

Each program descends from the integrator's 2026-10-31 copy primitive
experiment or 2026-11-01 construction experiment. N is supplied at execution,
never at compilation. Counts include loop/control work; no empty-loop
subtraction. tools/perf_instructions.py measures them; its per-op axes are the
HF-459 axes the V1 ledger's engine families own (tools/finding_coverage.py).
This module imports nothing heavier than dataclasses, so ledger tooling can
read the axis list without the measurement stack.
"""

from __future__ import annotations

from dataclasses import dataclass


@dataclass(frozen=True)
class Primitive:
    name: str
    body: str
    iterations: int = 1_000_000
    divisor: int = 1
    setup: str = ""
    result: str = "run(n)"
    # The C-bar reference: the body of `static long run(long n)` in C, built
    # with clang -O2 and counted like the Python program (N from argv[1]).
    # It prints run(n), which must equal the CPython reference's output.
    c_loop: str | None = None
    c_setup: str = ""

    def program(self) -> str:
        return (
            "import sys\n"
            + self.setup
            + "\ndef run(n):\n"
            + "\n".join("    " + line for line in self.body.splitlines())
            + "\n\nn = int(sys.argv[1])\nprint("
            + self.result
            + ")\n"
        )

    def operations(self) -> int:
        return self.iterations // self.divisor

    def c_program(self) -> str:
        """The C reference program: run(n) of c_loop, N from argv[1]."""
        if self.c_loop is None:
            raise ValueError(f"{self.name} declares no C reference")
        return (
            "#include <stdio.h>\n#include <stdlib.h>\n"
            + self.c_setup
            + "\nstatic long run(long n) {\n"
            + "\n".join("    " + line for line in self.c_loop.splitlines())
            + "\n}\n\nint main(int argc, char **argv) {\n"
            + "    long n = argc > 1 ? strtol(argv[1], 0, 10) : 0;\n"
            + '    printf("%ld\\n", run(n));\n    return 0;\n}\n'
        )


_COPY_SETUP = """
class Plain:
    def __init__(self):
        self.a = 1

def two_args(x, memo):
    return x

DISPATCH = {int: two_args, str: two_args, Plain: two_args}
OBJS = [Plain() for _ in range(64)]
NIL = []
"""

_ID_ORACLE = """
def check_checksum(total, n):
    ids = [id(obj) for obj in OBJS]
    if len(set(ids)) != len(OBJS):
        return False
    expected = 0
    # The 64-object cycle cancels after two passes. Calculate the reference
    # outside the measured loop, retaining the full loop result as an input.
    for i in range(n % 128):
        expected ^= ids[i & 63]
    return total == expected
"""

# Process start alone; its startup axis owns every program's fixed cost.
EMPTY = Primitive("empty", "return n", iterations=1)

# One declaration owns the complete set, workload bytes and normalization.
# reduce_ex/new_and_update count outer operations, recursion counts a depth-100
# traversal. Each legacy loop retains its original body and loop divisor.
PRIMITIVES = (
    Primitive(
        "loop",
        "total = 0\nfor i in range(n):\n    total += i\nreturn total",
        setup=_COPY_SETUP,
        c_loop="long total = 0;\nfor (long i = 0; i < n; i++) total += i;\nreturn total;",
    ),
    Primitive(
        "id",
        "total = 0\nobjs = OBJS\nfor i in range(n):\n    total ^= id(objs[i & 63])\nreturn total",
        setup=_COPY_SETUP + _ID_ORACLE,
        result="check_checksum(run(n), n)",
    ),
    Primitive(
        "memo_get",
        "memo = {id(o): o for o in OBJS}\nobjs = OBJS\nhits = 0\nfor i in range(n):\n    if memo.get(id(objs[i & 63]), NIL) is not NIL:\n        hits += 1\nreturn hits",
        setup=_COPY_SETUP,
    ),
    Primitive(
        "memo_set",
        "memo = {}\nobjs = OBJS\nfor i in range(n):\n    memo[id(objs[i & 63])] = i\nreturn len(memo)",
        setup=_COPY_SETUP,
    ),
    Primitive(
        "type_dispatch",
        "objs = OBJS\nfound = 0\nfor i in range(n):\n    if DISPATCH.get(type(objs[i & 63])) is not None:\n        found += 1\nreturn found",
        setup=_COPY_SETUP,
    ),
    Primitive(
        "getattr_miss",
        'objs = OBJS\nmisses = 0\nfor i in range(n):\n    if getattr(objs[i & 63], "__deepcopy__", None) is None:\n        misses += 1\nreturn misses',
        setup=_COPY_SETUP,
    ),
    Primitive(
        "dynamic_call",
        "f = DISPATCH[int]\ntotal = 0\nfor i in range(n):\n    total += f(i, None)\nreturn total",
        setup=_COPY_SETUP,
    ),
    Primitive(
        "isinstance",
        "objs = OBJS\ncount = 0\nfor i in range(n):\n    if isinstance(objs[i & 63], str):\n        count += 1\nreturn count",
        setup=_COPY_SETUP,
    ),
    Primitive(
        "tuple_unpack",
        "total = 0\nfor i in range(n):\n    rv = (i, None, i, None, None)\n    a, b, c, d, e = rv\n    total += a + c\nreturn total",
        setup=_COPY_SETUP,
    ),
    Primitive(
        "reduce_ex",
        "objs = OBJS\ncount = 0\nfor i in range(n // 10):\n    count += len(objs[i & 63].__reduce_ex__(4))\nreturn count",
        divisor=10,
        setup=_COPY_SETUP,
    ),
    Primitive(
        "new_and_update",
        'state = {"a": 1}\ncount = 0\nfor i in range(n // 10):\n    y = Plain.__new__(Plain)\n    y.__dict__.update(state)\n    count += y.a\nreturn count',
        divisor=10,
        setup=_COPY_SETUP,
    ),
    Primitive(
        "recursion",
        "total = 0\nfor _ in range(n // 100):\n    total += recurse(100)\nreturn total",
        divisor=100,
        setup=_COPY_SETUP
        + "\ndef recurse(n):\n    if n == 0:\n        return 0\n    return recurse(n - 1) + 1\n",
    ),
    Primitive(
        "plain_construction",
        "p = Point(-1, 2)\nfor i in range(n):\n    p = Point(i, 2)\nreturn p",
        iterations=100_000,
        setup="\nclass Point:\n    def __init__(self, x, y):\n        self.x = x\n        self.y = y\n",
        result="(lambda p: (p.x, p.y))(run(n))",
    ),
    Primitive(
        "dataclass_construction",
        "p = Point(-1, 2)\nfor i in range(n):\n    p = Point(i, 2)\nreturn p",
        iterations=100_000,
        setup="\nfrom dataclasses import dataclass\n\n@dataclass\nclass Point:\n    x: int\n    y: int\n",
        result="(lambda p: (p.x, p.y))(run(n))",
    ),
    Primitive(
        "raise_user",
        'count = 0\nfor _ in range(n):\n    try:\n        raise ValueError("x")\n    except ValueError:\n        count += 1\nreturn count',
    ),
    Primitive(
        "raise_runtime",
        'count = 0\nfor _ in range(n):\n    try:\n        int("abc")\n    except ValueError:\n        count += 1\nreturn count',
    ),
)


# The C-bar cells: the loops of the six benchmarks measured against clang -O2
# on 2026-11-28 (call_anatomy.md, "Where the time goes"), one iteration per
# operation. Their C bodies are the hot-loop lane's references.
CBAR_PRIMITIVES = (
    Primitive(
        "generator_chain",
        "total = 0\nouter = 0\nwhile outer < n // 1000:\n    for x in chain(range(500), range(500)):\n        total += x\n    outer += 1\nreturn total",
        setup="\ndef chain(*iterables):\n    for it in iterables:\n        for elem in it:\n            yield elem\n",
        c_setup=(
            "typedef struct { int which; long cur; long ends[2]; } Chain;\n"
            "static int next(Chain *c, long *out) {\n"
            "    while (c->which < 2) {\n"
            "        if (c->cur < c->ends[c->which]) { *out = c->cur++; return 1; }\n"
            "        c->which++; c->cur = 0;\n"
            "    }\n"
            "    return 0;\n"
            "}\n"
        ),
        c_loop=(
            "long total = 0;\n"
            "for (long outer = 0; outer < n / 1000; outer++) {\n"
            "    volatile long e0 = 500;\n"
            "    Chain c = {0, 0, {e0, e0}};\n"
            "    long x;\n"
            "    while (next(&c, &x)) total += x;\n"
            "}\n"
            "return total;"
        ),
    ),
    Primitive(
        "itertools_tee",
        "a, b = itertools.tee(range(n))\ntotal = 0\nfor _ in range(n):\n    left = next(a)\n    right = next(b)\n    total += left + right\nreturn total",
        iterations=200_000,
        setup="\nimport itertools\n",
        c_setup=(
            "typedef struct { long *buf; long produced; } Tee;\n"
            "static long tnext(Tee *t, long *cursor) {\n"
            "    if (*cursor == t->produced) { t->buf[t->produced] = t->produced; t->produced++; }\n"
            "    return t->buf[(*cursor)++];\n"
            "}\n"
        ),
        c_loop=(
            "Tee t = {malloc((n + 1) * sizeof(long)), 0};\n"
            "long a = 0, b = 0, total = 0;\n"
            "for (long k = 0; k < n; k++) { long l = tnext(&t, &a), r = tnext(&t, &b); total += l + r; }\n"
            "free(t.buf);\n"
            "return total;"
        ),
    ),
    Primitive(
        "gc_pressure",
        'results = []\nfor i in range(n):\n    results.append({"key": i, "value": [i, i + 1, i + 2]})\nreturn len(results)',
        iterations=200_000,
        c_setup="typedef struct { long *value; long key; } Rec;\n",
        c_loop=(
            "Rec **results = NULL; long len = 0, cap = 0;\n"
            "for (long i = 0; i < n; i++) {\n"
            "    if (len == cap) { cap = cap ? cap * 2 : 8; results = realloc(results, cap * sizeof *results); }\n"
            "    Rec *r = malloc(sizeof *r); r->key = i;\n"
            "    r->value = malloc(3 * sizeof(long)); r->value[0] = i; r->value[1] = i + 1; r->value[2] = i + 2;\n"
            "    results[len++] = r;\n"
            "}\n"
            "return len;"
        ),
    ),
    Primitive(
        "descriptor_property",
        "box = Box(1)\ni = 0\ntotal = 0\nwhile i < n:\n    total += box.x\n    i += 1\nreturn total",
        iterations=500_000,
        setup="\nclass Box:\n    def __init__(self, x):\n        self._x = x\n\n    @property\n    def x(self):\n        return self._x\n",
        c_setup="typedef struct { long x; } Box;\nstatic long get_x(volatile Box *b) { return b->x; }\n",
        c_loop=(
            "volatile Box box = {1};\n"
            "long i = 0, total = 0;\n"
            "while (i < n) { total += get_x(&box); i++; }\n"
            "return total;"
        ),
    ),
    Primitive(
        "exception_heavy",
        "total = 0\nfor i in range(n):\n    try:\n        if i % 3 == 0:\n            raise ValueError(i)\n        total += i\n    except ValueError as e:\n        total += int(str(e))\nreturn total",
        iterations=300_000,
        c_loop=(
            "long total = 0; char buf[32];\n"
            "for (long i = 0; i < n; i++) {\n"
            '    if (i % 3 == 0) { snprintf(buf, sizeof buf, "%ld", i); total += strtol(buf, 0, 10); }\n'
            "    else total += i;\n"
            "}\n"
            "return total;"
        ),
    ),
    Primitive(
        "struct_point",
        "i = 0\nwhile i < n:\n    p = Point(0, 0)\n    p.x = i\n    p.y = i + 1\n    i += 1\nreturn i",
        setup="\nclass Point:\n    def __init__(self, x=0, y=0):\n        self.x = x\n        self.y = y\n",
        c_setup="typedef struct { long x, y; } Point;\n",
        c_loop=(
            "long i = 0; volatile Point *sink;\n"
            "while (i < n) {\n"
            "    Point *p = malloc(sizeof *p); p->x = 0; p->y = 0; sink = p;\n"
            "    p->x = i; p->y = i + 1; free(p); i++;\n"
            "}\n"
            "(void)sink;\n"
            "return i;"
        ),
    ),
)
PRIMITIVES = PRIMITIVES + CBAR_PRIMITIVES


def per_op_axes() -> tuple[str, ...]:
    """Every per-operation axis; each names one primitive's cost (HF-459)."""
    return tuple(f"{p.name}/per_op" for p in PRIMITIVES)
