"""Verify callback-sensitive sequence pattern lowering before the backends."""

import textwrap

from molt.frontend import SimpleTIRGenerator
from molt.frontend._types import MoltValue

import pytest

pytestmark = pytest.mark.usefixtures("host_syntax_facts")


def test_unnamed_sequence_star_rechecks_live_length_and_skips_wildcards() -> None:
    source = textwrap.dedent(
        """
        def shrinking(subject):
            match subject:
                case [first, _, *_, second, _, third]:
                    return first, second, third

        def only_star(subject):
            match subject:
                case [*_]:
                    return True

        def all_stars(subject):
            match subject:
                case [_, *_, _]:
                    return True

        def fixed_wildcards(subject):
            match subject:
                case [_, _]:
                    return True
        """
    )
    expected = {
        "shrinking": ["LEN", "INDEX", "LEN", "INDEX", "LEN", "INDEX"],
        "only_star": [],
        "all_stars": ["LEN"],
        "fixed_wildcards": ["LEN"],
    }
    operations = {"LEN", "INDEX", "SLICE", "UNPACK_SEQUENCE", "UNPACK_EX"}
    for minor in (12, 13, 14, 15):
        gen = SimpleTIRGenerator(target_python=(3, minor))
        gen.visit(gen.prepare_source(source))
        actual = {
            name.rsplit(".", 1)[-1]: [
                op.kind for op in function["ops"] if op.kind in operations
            ]
            for name, function in gen.funcs_map.items()
            if name.rsplit(".", 1)[-1] in expected
        }
        assert actual == expected, (minor, actual)

        # A fresh LEN whose result is discarded would also satisfy the op
        # order. Require each kept suffix to use its own length in the index.
        shrinking = next(
            function["ops"]
            for name, function in gen.funcs_map.items()
            if name.rsplit(".", 1)[-1] == "shrinking"
        )
        length_ops = [op for op in shrinking if op.kind == "LEN"]
        index_ops = [op for op in shrinking if op.kind == "INDEX"]
        producers = {
            op.result.name: op for op in shrinking if op.kind in {"ADD", "SUB"}
        }

        def length_inputs(value: MoltValue) -> set[str]:
            op = producers.get(value.name)
            if op is None:
                return {value.name} & {item.result.name for item in length_ops}
            return set().union(*(length_inputs(arg) for arg in op.args))

        assert [length_inputs(op.args[1]) for op in index_ops] == [
            set(),
            {length_ops[1].result.name},
            {length_ops[2].result.name},
        ]


if __name__ == "__main__":
    test_unnamed_sequence_star_rechecks_live_length_and_skips_wildcards()
