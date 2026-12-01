"""A def's parameter shape, the one compiler fact for argument binding (HF-670).

The frontend builds one :class:`PythonSignature` per synchronous ``def`` or
``lambda`` from its ``ast.arguments`` and publishes it on the function's
FunctionIR row (``python_signature``). TIR binds keyword and default calls
against it (``molt_ir::PythonSignature``, ``call_binding``); the frontend's
direct-shape and default-spec projections read it. Nothing else re-derives a
parameter shape from the AST.

Physical entry order (the compiled entry's parameters, after any closure):
``positional``, then ``*args``, then ``keyword_only``, then ``**kwargs``.
"""

from __future__ import annotations

import ast
from dataclasses import dataclass
from typing import TypedDict


def physical_parameter_nodes(args: ast.arguments) -> list[ast.arg]:
    """Python parameters in compiled entry order, excluding the hidden closure."""
    nodes = args.posonlyargs + args.args
    if args.vararg is not None:
        nodes.append(args.vararg)
    nodes.extend(args.kwonlyargs)
    if args.kwarg is not None:
        nodes.append(args.kwarg)
    return nodes


class SignatureWire(TypedDict):
    """The wire form of a :class:`PythonSignature` (FunctionIR ``python_signature``)."""

    positional: list[str]
    positional_only: int
    keyword_only: list[str]
    positional_defaults: int
    keyword_only_defaults: list[str]
    var_positional: bool
    var_keyword: bool


@dataclass(frozen=True, slots=True)
class PythonSignature:
    """A def's parameter shape.

    positional: positional-only names, then positional-or-keyword names.
    positional_only: how many leading ``positional`` names are positional-only.
    keyword_only: keyword-only names, in source order.
    positional_defaults: how many trailing ``positional`` names have defaults.
    keyword_only_defaults: the keyword-only names that have defaults, in order.
    var_positional / var_keyword: whether ``*args`` / ``**kwargs`` exist.
    """

    positional: tuple[str, ...]
    positional_only: int
    keyword_only: tuple[str, ...]
    positional_defaults: int
    keyword_only_defaults: tuple[str, ...]
    var_positional: bool
    var_keyword: bool

    @classmethod
    def from_arguments(cls, arguments: ast.arguments) -> PythonSignature:
        positional = tuple(
            argument.arg for argument in (*arguments.posonlyargs, *arguments.args)
        )
        keyword_only = tuple(argument.arg for argument in arguments.kwonlyargs)
        return cls(
            positional=positional,
            positional_only=len(arguments.posonlyargs),
            keyword_only=keyword_only,
            positional_defaults=len(arguments.defaults),
            keyword_only_defaults=tuple(
                name
                for name, default in zip(keyword_only, arguments.kw_defaults)
                if default is not None
            ),
            var_positional=arguments.vararg is not None,
            var_keyword=arguments.kwarg is not None,
        )

    def direct_shape(self) -> bool:
        """An exact positional call binds nothing: no ``*args``, ``**kwargs``
        or keyword-only parameter (the ``func_new`` ``direct_shape`` projection,
        HF-846 slice 2)."""
        return not (self.var_positional or self.var_keyword or self.keyword_only)

    def parameter_count(self) -> int:
        """The compiled entry's Python parameters (closure excluded)."""
        return (
            len(self.positional)
            + len(self.keyword_only)
            + int(self.var_positional)
            + int(self.var_keyword)
        )

    def to_wire(self) -> SignatureWire:
        return {
            "positional": list(self.positional),
            "positional_only": self.positional_only,
            "keyword_only": list(self.keyword_only),
            "positional_defaults": self.positional_defaults,
            "keyword_only_defaults": list(self.keyword_only_defaults),
            "var_positional": self.var_positional,
            "var_keyword": self.var_keyword,
        }
