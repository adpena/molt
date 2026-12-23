"""Purpose: a store through globals() changes a module flag that a later test reads."""

import sys

flag = False
globals()["flag"] = True
if flag:
    print("module branch runs")
else:
    print("module branch is lost")

name = "computed"
computed = False
globals()[name] = True
if computed:
    print("computed branch runs")
else:
    print("computed branch is lost")

lazy = False


def load():
    if lazy:
        import colorsys

        return colorsys.rgb_to_hsv(1.0, 0.0, 0.0)
    return "stale"


print(load())
globals()["lazy"] = True
print(load())
print(sys.modules["colorsys"].__name__)
