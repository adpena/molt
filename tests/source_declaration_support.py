"""Fixtures in the compiler's typed module-declaration response format."""

from molt.backend_protocol_generated import ModuleFunctionFacts


def module_function(
    name: str,
    *,
    kind: str = "sync",
    positional_only: int = 0,
    parameter_count: int = 0,
    keyword_only: int = 0,
    variadic: bool = False,
    decorated: bool = False,
    unambiguous_symbol: bool = True,
) -> ModuleFunctionFacts:
    return ModuleFunctionFacts(
        name=name,
        kind=kind,
        positional_only=positional_only,
        parameter_count=parameter_count,
        keyword_only=keyword_only,
        variadic=variadic,
        decorated=decorated,
        unambiguous_symbol=unambiguous_symbol,
    )
