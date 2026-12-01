"""Purpose: differential coverage for values that disagree with annotations."""


def add_one(x: int) -> int:
    return x + 1


print(add_one(4))
try:
    add_one("4")
except TypeError as exc:
    print(type(exc).__name__)
    print("hint-mismatch", "int" in str(exc))



def annotated_branch(flag):
    z = 5
    if flag:
        total: float = 0
        z = 7
    if z == 5:
        return "five"
    return "seven"


def annotated_loop(limit):
    i = 0
    total = 0
    while i < limit:
        marker: float = i
        total += i
        i += 1
    return i, total


print("annotated-branch", annotated_branch(False), annotated_branch(True))
print("annotated-loop", annotated_loop(4))


class AnnotatedMethod:
    def original(self, value: int):
        return value


def annotated_generator(value: int):
    yield value


payload = [4]
print("method-identity", AnnotatedMethod().original(payload) is payload)
print("generator-identity", next(annotated_generator(payload)) is payload)
print("annotations", add_one.__annotations__ == {"x": int, "return": int})


def with_offset(offset):
    def packed(x: float, /, *items: int, scale: int = 2, **labels: str):
        print(offset, x, items, scale, labels)
        items = "rebound"
        labels = (1, 2, 3)
        return items[2], labels[1]

    return packed


packed = with_offset(3)
print(packed(1.5, 4, 5, scale=7, key="ok"))
print(packed.__annotations__ == {"x": float, "items": int, "scale": int, "labels": str})
