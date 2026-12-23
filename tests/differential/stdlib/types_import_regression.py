"""Purpose: importing intrinsic-backed types should initialize its bootstrap surface."""

import sys
import types


print(types.__name__)
print(isinstance(types.NoneType, type))
print(types.ModuleType.__name__)
if sys.version_info >= (3, 15):
    import _types

    print(
        _types.FrameLocalsProxyType.__name__,
        types.FrameLocalsProxyType is _types.FrameLocalsProxyType,
    )
    print(_types.LazyImportType.__name__, types.LazyImportType is _types.LazyImportType)
