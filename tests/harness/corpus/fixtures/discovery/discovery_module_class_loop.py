"""An indirect module class assignment changes implicit operator dispatch."""
import sys

import discovery_star_pkg as package


class WithNegation(type(sys)):
    def __neg__(self):
        return 1


for module in [package]:
    module.__class__ = WithNegation
if -package:
    from discovery_star_pkg.leaf import answer

    print(answer())
