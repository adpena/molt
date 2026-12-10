"""Popitem chooses the newest live entry without calling the stored key."""


def observe(slots, subclass=False):
    hooks = []

    class Key:
        def __init__(self, index):
            self.index = index

        def __hash__(self):
            hooks.append("hash")
            return 1

        def __eq__(self, other):
            hooks.append("eq")
            return self is other

    class Mapping(dict):
        def __iter__(self):
            hooks.append("iter")
            raise AssertionError

        def __delitem__(self, key):
            hooks.append("delete")
            raise AssertionError

    class Value:
        def __init__(self, value):
            self.value = value

    keys = [Key(i) for i in range(len(slots))]
    values = [Value(i if v is None else v) for i, v in enumerate(slots)]
    mapping = Mapping() if subclass else {}
    for i in range(len(slots)):
        dict.__setitem__(mapping, keys[i], values[i])
    for i, v in enumerate(slots):
        if v is None:
            dict.__delitem__(mapping, keys[i])
    hooks.clear()
    try:
        pair = dict.popitem(mapping)
    except KeyError:
        result = ["raise", "KeyError"]
    else:
        assert type(pair) is tuple and len(pair) == 2
        key, value = pair
        assert keys[key.index] is key and values[key.index] is value
        result = ["return", [str(key.index), value.value]]
    return [hooks, result, [[str(k.index), v.value] for k, v in dict.items(mapping)]]


if __name__ == "__main__":
    for values in ([], [None], [None, 7], [4, None, 6, None, None], [4, None, 6, 8]):
        print(observe(values))
        print(observe(values, subclass=True))
