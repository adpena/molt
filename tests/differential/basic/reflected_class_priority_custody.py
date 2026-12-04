import json

def exercise(op, scenario):
    trace = []
    class Decision:
        def __bool__(self):
            trace.append("truth")
            return scenario == "truth_true"
        def __del__(self):
            trace.append("drop:comparison")

    class Token:
        def __init__(self, label, key):
            self.label = label
            self.key = key
        def __ne__(self, other):
            trace.append("ne:" + self.label + ":" + other.label)
            if scenario in ("truth_true", "truth_false"):
                return Decision()
            return self.key != other.key
        def __del__(self):
            trace.append("drop:" + self.label)

    def old(*args):
        trace.append("right:old")
        return "old"
    def new(*args):
        trace.append("right:new")
        return "new"
    def forward(*args):
        trace.append("left")
        return NotImplemented

    name = "__radd__" if op == "add" else "__rpow__"
    fwd = "__add__" if op == "add" else "__pow__"

    class D:
        def __get__(self, instance, owner):
            label = owner.__name__
            if instance is not None:
                trace.append("instance:" + label)
                return old
            trace.append("class:" + label)
            if scenario == "same_raw":
                return Token(label, label)
            if scenario == "replace_right" and owner is Child:
                setattr(Child, name, new)
                return Token(label, label)
            if scenario == "missing_right" and owner is Child:
                raise AttributeError(name)
            return Token(label, "equal")

    class Parent: pass
    class Child(Parent): pass
    setattr(Parent, name, D())
    setattr(Parent, fwd, forward)
    if scenario == "equal_distinct":
        setattr(Child, name, D())
    try:
        out = Parent() + Child() if op == "add" else (
            pow(Parent(), Child(), 7) if op == "pow3" else
            pow(Parent(), Child()) if op == "pow_binary" else pow(Parent(), Child(), None))
    except TypeError:
        out = "TypeError"
    return [op, scenario, out, trace]

for op in ["add", "pow_binary", "pow2", "pow3"]:
    for scenario in ["same_raw", "replace_right", "missing_right", "equal_distinct", "truth_true", "truth_false"]:
        print(json.dumps(exercise(op, scenario), separators=(',',':')))
