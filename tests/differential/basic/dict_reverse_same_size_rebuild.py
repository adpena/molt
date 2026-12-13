import sys


def reverse_view(mapping, projection):
    if projection == 0:
        return reversed(mapping)
    if projection == 1:
        return reversed(mapping.values())
    return reversed(mapping.items())


def projected(key, projection):
    if projection == 0:
        return key
    if projection == 1:
        return key * 10
    return (key, key * 10)


def refill(mapping, count):
    mapping.clear()
    for key in range(10, 10 + count):
        mapping[key] = key * 10


if sys.version_info[:2] >= (3, 15):
    for projection in range(3):
        mapping = {0: 0, 1: 10, 2: 20, 3: 30, 4: 40}
        del mapping[1]
        del mapping[2]
        del mapping[3]
        iterator = reverse_view(mapping, projection)
        assert next(iterator) == projected(4, projection)
        refill(mapping, 2)
        assert next(iterator, None) is None

        mapping = {0: 0, 1: 10, 2: 20, 3: 30, 4: 40}
        del mapping[1]
        iterator = reverse_view(mapping, projection)
        assert next(iterator) == projected(4, projection)
        refill(mapping, 4)
        for key in (13, 12, 11):
            assert next(iterator) == projected(key, projection)
        try:
            next(iterator)
        except RuntimeError as error:
            assert str(error) == "dictionary keys changed during iteration"
        else:
            raise AssertionError("reverse iterator returned an unexpected extra entry")
        assert next(iterator, None) is None
