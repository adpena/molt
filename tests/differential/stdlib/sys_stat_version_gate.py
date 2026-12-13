"""Purpose: regression for sys-version propagation into version-gated stat exports."""

import stat
import sys
from types import SimpleNamespace

assert type(sys.implementation) is SimpleNamespace
assert sys.implementation.version is sys.version_info

version_triplet = tuple(sys.version_info[:3])
expect_313 = sys.version_info >= (3, 13)
actual_313 = hasattr(stat, "SF_DATALESS")

assert actual_313 == expect_313, (version_triplet, actual_313, expect_313)

if expect_313:
    assert stat.UF_SETTABLE == 0x0000FFFF
    assert stat.UF_TRACKED == 0x00000040
    assert stat.UF_DATAVAULT == 0x00000080
    print("SF_SETTABLE", stat.SF_SETTABLE)
    assert stat.SF_RESTRICTED == 0x00080000
    assert stat.SF_FIRMLINK == 0x00800000
    assert stat.SF_DATALESS == 0x40000000
    print("SF_SUPPORTED", getattr(stat, "SF_SUPPORTED", None))
    print("SF_SYNTHETIC", getattr(stat, "SF_SYNTHETIC", None))

print("sys_version_triplet", version_triplet)
print("sys_version_info", tuple(sys.version_info))
print("sys_version", sys.version.split()[0])
print("sys_hexversion", hex(sys.hexversion))
print("implementation_version", tuple(sys.implementation.version))
print("implementation_hexversion", hex(sys.implementation.hexversion))
print("expect_313", expect_313)
print("actual_313", actual_313)
