"""Skipped sequence stars do not extract wildcards or retain an old length."""


class ObservedList(list):
    def __len__(self):
        length = list.__len__(self)
        print("len", length)
        return length

    def __getitem__(self, index):
        print("item", index)
        if index in (0, 3):
            list.pop(self)
        return list.__getitem__(self, index)


def shrinking(subject):
    match subject:
        case [first, _, *_, second, _, third]:
            return first, second, third


def all_wildcards(subject):
    match subject:
        case [_, *_, _]:
            return "starred"


def fixed_wildcards(subject):
    match subject:
        case [_, _]:
            return "fixed"


def only_star(subject):
    match subject:
        case [*_]:
            return "only star"


def permit(first, last):
    print("guard", first, last)
    return False


def nested(subject):
    match subject:
        case [[first, *_], *_, last] if permit(first, last):
            return "incorrect"
        case _:
            return first, last


print("observed", shrinking(ObservedList([1, 2, 3, 4, 5, 6, 7])))
print("exact", shrinking([1, 2, 3, 4, 5, 6, 7]))
print("range", shrinking(range(1, 8)))
print(all_wildcards(ObservedList([1, 2, 3])))
print(fixed_wildcards(ObservedList([1, 2])))
print(only_star(ObservedList([1])))
print("short", shrinking(ObservedList([1, 2])))
print("nonsequence", shrinking("abcdefg"))
print("nested", nested([[8, 9], 10, 11]))
