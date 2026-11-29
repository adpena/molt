"""PythonSignature against CPython's own signature model (HF-670).

The compiler's parameter-shape fact must agree with ``inspect.signature`` of
the same def, the independent oracle for parameter kinds and defaults.
"""

from __future__ import annotations

import ast
import inspect

import pytest

from molt.compiler_analysis.python_signature import PythonSignature

_DEFS = (
    "def f(): pass",
    "def f(a, b): pass",
    "def f(a, b=1, c=2): pass",
    "def f(a, /, b, *, c, d=3): pass",
    "def f(a, b=1, /, c=2, *args, d, e=5, **kw): pass",
    "def f(*, only): pass",
    "def f(**kw): pass",
    "def f(a, *args): pass",
)


def _parsed(source: str) -> ast.arguments:
    definition = ast.parse(source).body[0]
    assert isinstance(definition, ast.FunctionDef)
    return definition.args


def _defined(source: str) -> inspect.Signature:
    namespace: dict[str, object] = {}
    exec(source, namespace)  # noqa: S102 - the oracle evaluates its own fixture
    function = namespace["f"]
    assert callable(function)
    return inspect.signature(function)


def _oracle(signature: inspect.Signature) -> PythonSignature:
    kinds = inspect.Parameter
    parameters = list(signature.parameters.values())
    positional = [
        p
        for p in parameters
        if p.kind in (kinds.POSITIONAL_ONLY, kinds.POSITIONAL_OR_KEYWORD)
    ]
    keyword_only = [p for p in parameters if p.kind is kinds.KEYWORD_ONLY]
    return PythonSignature(
        positional=tuple(p.name for p in positional),
        positional_only=sum(p.kind is kinds.POSITIONAL_ONLY for p in parameters),
        keyword_only=tuple(p.name for p in keyword_only),
        positional_defaults=sum(p.default is not p.empty for p in positional),
        keyword_only_defaults=tuple(
            p.name for p in keyword_only if p.default is not p.empty
        ),
        var_positional=any(p.kind is kinds.VAR_POSITIONAL for p in parameters),
        var_keyword=any(p.kind is kinds.VAR_KEYWORD for p in parameters),
    )


@pytest.mark.parametrize("source", _DEFS)
def test_signature_matches_inspect(source: str) -> None:
    signature = PythonSignature.from_arguments(_parsed(source))
    oracle = _defined(source)
    assert signature == _oracle(oracle)
    assert signature.parameter_count() == len(oracle.parameters)


def test_direct_shape_and_wire_form() -> None:
    plain = PythonSignature.from_arguments(_parsed("def f(a, b=1): pass"))
    assert plain.direct_shape()
    wire = plain.to_wire()
    assert wire["positional"] == ["a", "b"]
    assert wire["positional_defaults"] == 1
    assert not PythonSignature.from_arguments(
        _parsed("def f(a, *, b): pass")
    ).direct_shape()
