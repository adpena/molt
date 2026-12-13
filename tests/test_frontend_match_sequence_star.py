"""Verify callback-sensitive sequence pattern lowering before the backends."""

import textwrap

from molt.frontend import SimpleTIRGenerator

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
        "shrinking": ["len", "index", "len", "index", "len", "index"],
        "only_star": [],
        "all_stars": ["len"],
        "fixed_wildcards": ["len"],
    }
    operations = {"len", "index", "slice", "unpack_sequence", "unpack_ex"}
    for minor in (12, 13, 14, 15):
        gen = SimpleTIRGenerator(target_python=(3, minor))
        gen.visit(gen.prepare_source(source))
        bodies = {
            body["name"].rsplit(".", 1)[-1]: body["ops"]
            for body in gen.to_json()["functions"]
        }
        actual = {
            name: [op["kind"] for op in bodies[name] if op["kind"] in operations]
            for name in expected
        }
        assert actual == expected, (minor, actual)

        # Each suffix index must depend on its own fresh length. A discarded
        # length operation alone would also satisfy the order above.
        shrinking = bodies["shrinking"]
        lengths = [op["out"] for op in shrinking if op["kind"] == "len"]
        indices = [op["args"][1] for op in shrinking if op["kind"] == "index"]
        producers = {
            op["out"]: op["args"] for op in shrinking if op["kind"] in {"add", "sub"}
        }

        def length_inputs(value: str) -> set[str]:
            if value not in producers:
                return {value} & set(lengths)
            return set().union(*(length_inputs(arg) for arg in producers[value]))

        assert [length_inputs(index) for index in indices] == [
            set(),
            {lengths[1]},
            {lengths[2]},
        ]


if __name__ == "__main__":
    test_unnamed_sequence_star_rechecks_live_length_and_skips_wildcards()
