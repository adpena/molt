"""Fixtures in the compiler's typed module-declaration response format."""

from __future__ import annotations

import ast
from typing import TYPE_CHECKING

from molt.compiler_analysis.python_source_keys import python_node_source_key
from molt.backend_protocol_generated import ModuleFunctionFacts
from molt.compiler_analysis.python_function_kind import FunctionKind


if TYPE_CHECKING:
    from molt.frontend import SimpleTIRGenerator
    from molt.frontend._types import SimpleIROp


def module_function(
    name: str,
    *,
    kind: FunctionKind = FunctionKind.SYNC,
    positional_only: int = 0,
    parameter_count: int = 0,
    keyword_only: int = 0,
    variadic: bool = False,
    decorated: bool = False,
    unambiguous_symbol: bool = True,
) -> ModuleFunctionFacts:
    return ModuleFunctionFacts(
        name=name,
        kind=kind.value,
        positional_only=positional_only,
        parameter_count=parameter_count,
        keyword_only=keyword_only,
        variadic=variadic,
        decorated=decorated,
        unambiguous_symbol=unambiguous_symbol,
    )


def assert_shared_tuple(
    generator: SimpleTIRGenerator,
    source: str,
    ops: list[SimpleIROp],
    value: str,
    expected: tuple[str | int, ...],
) -> None:
    """Follow the constant operand back to the source site and its contents."""
    receipts = generator.source_callable_bodies
    assert receipts is not None
    definitions = {op["out"]: op for op in ops if op.get("out")}
    load = definitions[value]
    assert load["kind"] == "call" and load["s_value"] == "molt_module_constant"
    _, index = load["args"]
    assert definitions[index]["kind"] == "const"
    slot = definitions[index]["value"]
    sites = []
    for node in ast.walk(ast.parse(source)):
        if (
            isinstance(node, (ast.Tuple, ast.ImportFrom))
            and receipts.tuples.get(python_node_source_key(node)) == slot
        ):
            sites.append(
                tuple(alias.name for alias in node.names)
                if isinstance(node, ast.ImportFrom)
                else ast.literal_eval(node)
            )
    assert sites == [expected]
