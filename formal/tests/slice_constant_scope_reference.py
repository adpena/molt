"""Observe slice key identity only while all compared key objects remain live."""
class Box:
    def __init__(self):
        self.keys = []

    def __getitem__(self, key):
        self.keys.append(key)
        return 0

    def __setitem__(self, key, value):
        self.keys.append(key)


def implicit_five(box):
    box[:5] += 1


def implicit_five_again(box):
    box[:5] += 1


def implicit_six(box):
    box[:6] += 1


def explicit_five(box):
    box[:5:None] += 1


def explicit_dynamic(box):
    bound = 5
    box[:bound:None] += 1


def implicit_dynamic(box):
    bound = 5
    box[:bound] += 1


def bool_bound(box):
    box[:False] += 1


def int_bound(box):
    box[:0] += 1


def float_bound(box):
    box[:0.0] += 1


def neg_float_bound(box):
    box[:-0.0] += 1


def compile_alone():
    names = {}
    # Reference interpreter only. Two separate compile calls supply the
    # same source, and therefore different compilation pools.
    exec(compile("def fresh(box): box[:5] += 1", "same.py", "exec"), names)
    return names["fresh"]


def cases():
    return ("same-function", "sibling-functions", "other-bound",
            "explicit-literal", "explicit-dynamic", "mixed-step",
            "implicit-dynamic", "separate-compilations", "bool-int",
            "float-int", "negative-zero", "literal-then-dynamic")


def observe(label):
    functions = {
        "same-function": (implicit_five, implicit_five),
        "sibling-functions": (implicit_five, implicit_five_again),
        "other-bound": (implicit_five, implicit_six),
        "explicit-literal": (explicit_five, explicit_five),
        "explicit-dynamic": (explicit_dynamic, explicit_dynamic),
        "mixed-step": (implicit_five, explicit_five),
        "implicit-dynamic": (implicit_dynamic, implicit_dynamic),
        "bool-int": (bool_bound, int_bound),
        "float-int": (float_bound, int_bound),
        "negative-zero": (neg_float_bound, float_bound),
        "literal-then-dynamic": (implicit_five, implicit_dynamic),
    }
    selected = (compile_alone(), compile_alone()) if label == "separate-compilations" else functions[label]
    box = Box()
    for op in selected:
        op(box)
    held = []
    aliases = []
    for key in box.keys:
        label = next((i for i, before in enumerate(held) if key is before), None)
        if label is None:
            label = len(held)
            held.append(key)
        aliases.append(label)
    return aliases
