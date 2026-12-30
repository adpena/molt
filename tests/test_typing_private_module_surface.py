"""The native _idfunc binder is also typing.NewType.__call__."""

from __future__ import annotations

import inspect
from importlib import import_module

from tools.public_objects import load_public_objects


def test_typing_idfunc_matches_clinic() -> None:
    identity = load_public_objects()["molt_typing_idfunc"]
    function = getattr(import_module("_typing"), identity.name)
    assert identity.module == function.__module__
    assert identity.qualname == function.__qualname__
    signature = inspect.signature(function)
    call = identity.call
    assert call is not None
    assert call.posonly == tuple(signature.parameters)
    assert all(
        p.kind == p.POSITIONAL_ONLY and p.default is p.empty
        for p in signature.parameters.values()
    )
    assert not (call.positional or call.kwonly or call.vararg or call.varkw)
    assert not (call.defaults or call.kwdefaults)
