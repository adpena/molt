"""Fixtures in the compiler's typed module-declaration response format."""

from molt.backend_protocol_generated import ModuleFunctionFacts
from molt.compiler_analysis.python_function_kind import FunctionKind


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
