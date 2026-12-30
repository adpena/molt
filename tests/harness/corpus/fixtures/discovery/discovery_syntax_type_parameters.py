"""Purpose: resolve generic parameters and delayed bounds through the provider."""


class Record[T: int, *Fields]:
    pass


def head[T](item: T) -> T:
    return item


print(Record.__type_params__[0].__bound__, len(Record.__type_params__))
print(head.__type_params__[0].__name__, head(42))
