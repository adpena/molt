"""Purpose: differential coverage for PEP 585 generics + PEP 604 unions."""


alias_list = list[int]
alias_dict = dict[str, int]
union_type = int | str

print(type(alias_list).__name__, repr(alias_list))
print(type(alias_dict).__name__, repr(alias_dict))
print(type(union_type).__name__, repr(union_type))
# The class has another name and another module from 3.14.
print(type(union_type), type(union_type).__qualname__, type(union_type).__module__)
for read in (
    lambda: len(union_type),
    lambda: union_type(),
    lambda: union_type + 1,
    lambda: iter(union_type),
    lambda: 1 in union_type,
    lambda: union_type < 1,
    lambda: "a" + union_type,
    lambda: int(union_type),
    lambda: type(union_type).missing,
    lambda: type("Sub", (type(union_type),), {}),
    lambda: setattr(type(union_type), "x", 1),
    lambda: type(union_type).__repr__(3),
    lambda: type(union_type).__eq__(3, 4),
):
    try:
        read()
    except (AttributeError, TypeError) as error:
        print(type(error).__name__, error)
print(type(union_type).__repr__, type(union_type).__or__, "__module__" in type(union_type).__dict__)
print(repr(union_type.__eq__).split(" at 0x")[0], repr([].append).split(" at 0x")[0])
print(union_type.__args__)
print(repr(list[int | str]))
print(isinstance(alias_list, type(list[int])))
