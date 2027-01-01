"""Purpose: a class with type parameters keeps its own binding for each parameter.

CPython imports typing when such a class statement runs, so these rows are not in
class_annotation_namespace.py, which imports no library module.
"""
# MOLT_META: min_py=3.12

import sys


def nested_owner(flag):
    class Owner:
        marker = "body"
        if flag:
            class Nested[T: marker]:
                pass
        marker = "finished"

    return Owner


owner = nested_owner(True)
owner.marker = "updated"
print("nested", owner.Nested.__type_params__[0].__bound__)
print("no nested", hasattr(nested_owner(False), "Nested"))


class TypeFrames[T]:
    direct = T
    values = [T for _ in (0,)]

    def inherited(self):
        type Alias = T
        return Alias

    def shadowed[T](self):
        type Alias = T
        return Alias

    def alias_shadowed(self):
        type Alias[T] = T
        return Alias


owner = TypeFrames()
print("body frame", TypeFrames.direct is TypeFrames.__type_params__[0])
print("inline frame", TypeFrames.values[0] is TypeFrames.__type_params__[0])
print("inherited frame", owner.inherited().__value__ is TypeFrames.__type_params__[0])
print("method frame", owner.shadowed().__value__ is TypeFrames.shadowed.__type_params__[0])
alias = owner.alias_shadowed()
print("alias frame", alias.__value__ is alias.__type_params__[0])

if sys.version_info >= (3, 14):

    class InjectTypeName(type):
        @classmethod
        def __prepare__(mcls, name, bases):
            return {"T": "prepared"}

    class MappedTypeParameter[T](metaclass=InjectTypeName):
        value: T

    print("parameter mapping hit", MappedTypeParameter.__annotate__(1)["value"])
    del MappedTypeParameter.T
    print("parameter mapping miss", MappedTypeParameter.__annotate__(1)["value"] is MappedTypeParameter.__type_params__[0])

    T = "global"

    class DeclaredTypeName[T]:
        T = "class"
        value: T
        type Alias = T

    del DeclaredTypeName.T
    print("declared parameter miss", DeclaredTypeName.__annotate__(1)["value"], DeclaredTypeName.Alias.__value__)


T = "global"


class LocalParameter[T]:
    print("generic local before", T)
    T = "class"
    print("generic local after", T)

    def annotated(self, value: T):
        pass


print("generic local annotation", LocalParameter.annotated.__annotations__["value"])


class ForwardBound[T: U, U]:
    pass


class ForwardConstraints[T: (U, int), U]:
    pass


print("forward bound", ForwardBound.__type_params__[0].__bound__ is ForwardBound.__type_params__[1])
print("forward constraints", ForwardConstraints.__type_params__[0].__constraints__[0] is ForwardConstraints.__type_params__[1])
