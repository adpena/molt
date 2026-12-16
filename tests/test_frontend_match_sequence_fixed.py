"""Fixed sequence patterns use an owned unpack before subpattern callbacks."""

from molt.frontend import SimpleTIRGenerator

import pytest

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def test_fixed_sequence_match_unpacks_before_comparing() -> None:
    source = """
def with_literal(subject):
    match subject:
        case [1, _]:
            return True

def nested(subject):
    match subject:
        case [[first, last], depth]:
            return first, last, depth
"""
    for minor in (12, 13, 14, 15):
        gen = SimpleTIRGenerator(target_python=(3, minor))
        gen.visit(gen.prepare_source(source))
        functions = {
            body["name"].rsplit(".", 1)[-1]: body["ops"]
            for body in gen.to_json()["functions"]
        }
        for name, count in (("with_literal", 1), ("nested", 2)):
            ops = functions[name]
            items = [
                (i, op) for i, op in enumerate(ops) if op["kind"] == "unpack_sequence"
            ]
            assert len(items) == count, (name, minor, items)
            assert not any(op["kind"] in {"index", "slice"} for op in ops)
            for position, op in items:
                assert op["value"] == 2
                assert len(op["args"]) == 3
                assert ops[position + 1]["kind"] == "check_exception"
            if name == "with_literal":
                # One equality is the sequence-length gate, while the literal
                # comparison must follow successful unpack and its error edge.
                eq_sites = [i for i, op in enumerate(ops) if op["kind"] == "eq"]
                assert len(eq_sites) == 2
                assert eq_sites[0] < items[0][0] < eq_sites[1]


if __name__ == "__main__":
    test_fixed_sequence_match_unpacks_before_comparing()
