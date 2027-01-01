"""Observable import closures of the product filesystem operation."""

from pathlib import Path

import pytest

from molt.cli.module_resolution import _stdlib_root_path
from molt.target_python import _DEFAULT_TARGET_PYTHON_VERSION
from molt.cli.module_graph import discover_filesystem
from tests.process_guard_common import run_guarded_test_process

pytestmark = pytest.mark.usefixtures("host_syntax_facts")
# The cases are red on main. When one passes, delete its mark.
RED = pytest.mark.xfail(
    strict=True,
    raises=AssertionError,
    reason="HF-926: the graph of a deferred import has the entry only",
)


def _selected(entry: Path) -> set[str]:
    graph = discover_filesystem(
        _DEFAULT_TARGET_PYTHON_VERSION,
        entry,
        [("program", entry.parent), ("stdlib", _stdlib_root_path())],
    ).filesystem
    assert graph is not None
    return set(graph.module_names)


def test_constructor_entries_survive_only_attributed_stores(tmp_path: Path) -> None:
    """A writer reached through a method alias invalidates only its own class."""
    entry = tmp_path / "entry.py"
    entry.write_text(
        "class Closed:\n"
        "    def __init__(self, value): self.field = value\n"
        "class Open:\n"
        "    def __init__(self, value): self.field = value\n"
        "    def write(self, name):\n"
        "        alias = self\n"
        "        setattr(alias, name, 'changed')\n"
        "first = Closed(1)\n"
        "second = Closed(2)\n"
        "other = Open(3)\n"
        "other.write('field')\n",
        encoding="utf-8",
    )
    graph = discover_filesystem(
        _DEFAULT_TARGET_PYTHON_VERSION, entry, [("program", entry.parent)]
    ).filesystem
    assert graph is not None
    slot = graph.entries[0].module
    assert slot is not None
    premise = graph.modules[slot].premise
    assert premise is not None
    (closed,) = premise.resolved_initializers
    assert (closed.owner.line, closed.initializer.line) == (1, 2)
    assert [site.line for site in closed.sites] == [8, 9]
    assert [row.owner.line for row in premise.initializer_refusals] == [3]


@pytest.mark.long_pole
@pytest.mark.parametrize(
    ("source", "required", "excluded"),
    [
        # Only the two unittest closures exceed the presubmit median (HF-938).
        pytest.param(
            "import unittest\n",
            {"unittest"},
            {"unittest.async_case", "asyncio"},
            marks=(pytest.mark.slow, RED),
        ),
        pytest.param(
            "import unittest\nunittest.IsolatedAsyncioTestCase\n",
            {"unittest.async_case", "asyncio"},
            set(),
            marks=(pytest.mark.slow, RED),
        ),
        pytest.param(
            "from collections import Counter\nCounter([1, 2]).most_common(1)\n",
            {"heapq"},
            set(),
            marks=RED,
        ),
        pytest.param(
            "import json\njson.JSONDecoder().raw_decode('1')\n",
            {"operator"},
            set(),
            marks=RED,
        ),
        # Bootstrap modules expose no namespace: types binds its runtime
        # payload by name, the frozen importer passes no globals, and the
        # ByteString hooks select one warnings member.
        (
            "import types\nimport _collections_abc\nimport importlib._bootstrap_external\n",
            set(),
            {"functools", "collections", "re", "reprlib", "math", "itertools"},
        ),
        pytest.param(
            "import types\ntypes.coroutine(lambda: None)\n",
            {"functools"},
            set(),
            marks=RED,
        ),
        pytest.param(
            "from dataclasses import dataclass\n"
            "@dataclass\nclass Point:\n    x: int\n    y: int = 2\n"
            "print(Point(1).x)\n",
            {"dataclasses"},
            {
                "_collections",
                "_compatibility_errors",
                "_weakref",
                "atexit",
                "collections",
                "collections.abc",
                "copy",
                "functools",
                "gc",
                "heapq",
                "math",
                "re",
                "weakref",
            },
            marks=RED,
            id="dataclasses-minimal",
        ),
        pytest.param(
            "from email.message import EmailMessage\nEmailMessage().as_string()\n",
            {"email.generator"},
            set(),
            marks=RED,
        ),
    ],
)
def test_public_stdlib_deferred_demand_graph(
    tmp_path: Path, source: str, required: set[str], excluded: set[str]
) -> None:
    entry = tmp_path / "entry.py"
    entry.write_text(source, encoding="utf-8")
    graph = _selected(entry)
    assert required <= graph
    assert excluded.isdisjoint(graph)


@pytest.mark.parametrize("binding", ["ordinary", "meta", "inherited_meta"])
def test_literal_keyword_reaches_computed_import_through_bound_methods(
    tmp_path: Path, binding: str
) -> None:
    import sys

    sources = {
        "entry.py": (
            "from factory import optimize, parse\n"
            "value = optimize(parse().copy())\n"
            "print(value.sql(dialect=' spark ,opt=true'))\n"
            "try:\n"
            "    value.sql(policy=None, dialect='unused', wrong_arg='invalid')\n"
            "except TypeError:\n"
            "    pass\n"
        ),
        "factory.py": (
            "from provider import Concrete\n"
            "def parse():\n"
            "    return Concrete()\n"
            "def optimize(expression, schema=None):\n"
            "    return expression\n"
        ),
        "provider.py": (
            "import importlib\n"
            "class TagType(type):\n"
            "    def __instancecheck__(cls, candidate):\n"
            "        return candidate is None\n"
            "class Tag(metaclass=TagType):\n"
            "    pass\n"
            "class Dialect:\n"
            "    @classmethod\n"
            "    def get_or_raise(cls, dialect):\n"
            "        if isinstance(dialect, str):\n"
            "            name, *options = dialect.split(',')\n"
            "            return cls.get(name.strip())\n"
            "        raise ValueError(dialect)\n"
            "    @classmethod\n"
            "    def get(cls, key, default=None):\n"
            "        return cls._try_load(key)\n"
            "    @classmethod\n"
            "    def _try_load(cls, name):\n"
            "        if isinstance(name, Tag):\n"
            "            name = name.value\n"
            "        return importlib.import_module(f'dialects.{name}').answer\n"
            "class Expression:\n"
            "    def copy(self):\n"
            "        return self\n"
            "    def sql(self, policy=None, *, dialect=''):\n"
            "        return Dialect.get_or_raise(dialect)\n"
            "class Concrete(Expression):\n"
            "    pass\n"
        ),
        "dialects/__init__.py": "",
        "dialects/spark.py": "answer = 42\n",
        "dialects/unused.py": "raise AssertionError('invalid call reached a body')\n",
    }
    if binding != "ordinary":
        source = sources["provider.py"]
        before, rest = source.split("class Dialect:\n", 1)
        split = rest.index("    @classmethod\n    def get(")
        after = rest.index("class Expression:")
        held = rest[split:after]
        # The metaclass classmethod binds to Meta. A regular method binds to
        # the actual class object, whose fallback again looks up on Meta.
        held = held.replace("    @classmethod\n    def get(", "    def get(", 1)
        base = "class Dialect(metaclass=Meta):\n"
        if binding == "inherited_meta":
            base = "class Base(metaclass=Meta):\n    pass\nclass Dialect(Base):\n"
        sources["provider.py"] = (
            before + "class Meta(type):\n" + held + base + rest[:split] + rest[after:]
        )
    for name, text in sources.items():
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    entry = tmp_path / "entry.py"
    observed = run_guarded_test_process(
        [sys.executable, "-B", str(entry)], cwd=tmp_path, capture_output=True, text=True
    )
    assert observed.returncode == 0, observed.stderr
    assert observed.stdout == "42\n"

    for _ in range(2):
        assert {name for name in _selected(entry) if name.startswith("dialects.")} == {
            "dialects.spark"
        }
