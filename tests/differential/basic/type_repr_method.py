"""Purpose: type declares its own __repr__, which a metaclass can call."""


class Meta(type):
    def __repr__(cls):
        return "meta:" + super().__repr__()


class Named(metaclass=Meta):
    pass


print(Named, [Named])
print(type.__repr__(int), type.__repr__(Named))
print("__repr__" in vars(type), type.__repr__ is object.__repr__)
try:
    type.__repr__(1)
except TypeError as error:
    print(error)
