"""Actual class namespace preparation and original __classcell__ custody."""
import itertools
import types


class PhaseFailure(Exception):
    pass


def cases():
    for cell_needed, prepare, action, body_fault in itertools.product(
        (False, True), ("ok", "raise", "invalid"),
        ("keep", "drop", "invalid", "fresh", "mismatch", "non-type"), (False, True)
    ):
        yield dict(cell_needed=cell_needed, prepare=prepare, action=action, body_fault=body_fault)


def observe(row):
    events = []
    fault = PhaseFailure("phase")
    marker = object()

    class Namespace(dict):
        def __setitem__(self, key, value):
            if key in ("member", "method", "__classcell__"):
                events.append(["write", key])
            super().__setitem__(key, value)

    class Base:
        pass

    class Meta(type):
        @classmethod
        def __prepare__(cls, name, bases):
            events.append(["prepare", name == "Subject", bases == (Base,)])
            if row["prepare"] == "raise":
                raise fault
            if row["prepare"] == "invalid":
                return 5
            return Namespace()

        def __new__(cls, name, bases, ns):
            cell = ns.get("__classcell__")
            if cell is None:
                relation = False
                empty = False
            else:
                relation = isinstance(cell, types.CellType) and ns["method"].__closure__[0] is cell
                try:
                    cell.cell_contents
                except ValueError:
                    empty = True
                else:
                    empty = False
            events.append(["new-start", cell is not None, relation, empty])
            action = row["action"]
            if action == "non-type":
                events.append(["new-end", "non-type"])
                return marker
            if action == "drop":
                ns.pop("__classcell__", None)
            elif action == "invalid":
                dict.__setitem__(ns, "__classcell__", "not-cell")
            elif action == "fresh":
                dict.__setitem__(ns, "__classcell__", types.CellType())
            created = super().__new__(cls, name, bases, ns)
            if action == "mismatch" and cell is not None:
                cell.cell_contents = Base
            if cell is None:
                state = "missing"
            else:
                try:
                    value = cell.cell_contents
                except ValueError:
                    state = "empty"
                else:
                    state = "returned" if value is created else "other"
            events.append(["new-end", state])
            return created

    def body():
        events.append(["body"])
        if row["body_fault"]:
            raise fault

    try:
        if row["cell_needed"]:
            class Subject(Base, metaclass=Meta):
                member = 1
                body()

                def method(self):
                    return __class__
        else:
            class Subject(Base, metaclass=Meta):
                member = 1
                body()

                def method(self):
                    return "no-cell"
    except (TypeError, RuntimeError, PhaseFailure) as exc:
        result = ["raise", type(exc).__name__, exc is fault]
    else:
        if row["action"] == "non-type":
            return [events, ["return-object", Subject is marker]]
        answer = Subject().method()
        result = ["return", (answer is Subject) if row["cell_needed"] else answer == "no-cell",
                  "__classcell__" not in Subject.__dict__]
    return [events, result]
