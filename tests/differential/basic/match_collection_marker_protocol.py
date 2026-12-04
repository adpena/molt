"""Pattern matches observe a collection marker; ABC membership is separate."""
from collections.abc import Mapping, Sequence
from itertools import product


def cases():
    actions = ("root-map", "root-seq", "child-map", "child-seq", "deep-map", "deep-seq")
    return (dict(actions=sequence) for sequence in product(actions, repeat=3))


def observe(row):
    class Root:
        def __len__(self):
            return 0

    class Child(Root):
        pass

    class Deep(Child):
        pass

    nodes = dict(root=Root, child=Child, deep=Deep)

    def read(classes):
        def snapshot(cls):
            subject = cls()
            match subject:
                case {}:
                    flag = "mapping"
                case []:
                    flag = "sequence"
                case _:
                    flag = "neither"
            return [flag, isinstance(subject, Mapping), isinstance(subject, Sequence)]
        return [snapshot(cls) for cls in classes]

    trace = [read(nodes.values())]
    for action in row["actions"]:
        target, abc = action.split("-")
        (Mapping if abc == "map" else Sequence).register(nodes[target])
        trace.append(read(nodes.values()))

    class New(Deep):
        pass

    trace.append(read([Root, Child, Deep, New]))
    return trace


if __name__ == "__main__":
    import json
    print(json.dumps([[row, observe(row)] for row in cases()], separators=(",", ":")))
