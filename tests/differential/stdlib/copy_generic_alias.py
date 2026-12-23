"""Import copy first so its dependencies see the loader's types exports."""

import copy
from types import GenericAlias


alias = list[int]
print(copy.__name__, type(alias) is GenericAlias)
