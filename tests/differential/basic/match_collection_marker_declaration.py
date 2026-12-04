"""Class declarations and virtual registration have different marker updates."""

from abc import ABCMeta
from collections.abc import Mapping, Sequence
from itertools import product


class IntegerSubclass(int):
    pass


class SequenceBase(Sequence):
    def __getitem__(self, key):
        raise IndexError

    def __len__(self):
        return 0


class MappingBase(Mapping):
    def __getitem__(self, key):
        raise KeyError(key)

    def __iter__(self):
        return iter(())

    def __len__(self):
        return 0


def cases():
    declarations = ("absent", "zero", "seq", "map", "both", "overflow",
                    "int-subclass", "bool", "text")
    for inherited, declaration in product(("none", "seq", "map"), declarations):
        yield {"form": "declaration", "inherited": inherited, "declaration": declaration}


def observe(row):
    inherited = row["inherited"]
    bases = {"none": (), "seq": (SequenceBase,), "map": (MappingBase,)}[inherited]
    declarations = {
        "zero": 0, "seq": 32, "map": 64, "both": 96, "overflow": 1 << 90,
        "int-subclass": IntegerSubclass(32), "bool": True, "text": "32",
    }
    namespace = {"__len__": lambda self: 0}
    if row["declaration"] != "absent":
        namespace["__abc_tpflags__"] = declarations[row["declaration"]]
    try:
        candidate = ABCMeta("Candidate", bases, namespace)
    except (TypeError, OverflowError) as error:
        return ["error", type(error).__name__, str(error)]
    subject = candidate()
    match subject:
        case []:
            sequence = True
        case _:
            sequence = False
    match subject:
        case {}:
            mapping = True
        case _:
            mapping = False
    return ["ok", sequence, mapping, "__abc_tpflags__" in candidate.__dict__]


if __name__ == "__main__":
    for case in cases():
        print(case, observe(case))
