# A list mutated between a bounds proof and an index must still raise IndexError.
def after_pop():
    xs = [1, 2, 3]
    xs.pop()
    try:
        return xs[2]
    except IndexError:
        return "IndexError"


def checked_then_cleared():
    xs = [10, 20, 30]
    i = 0
    seen = []
    while i < len(xs):
        xs.clear()
        try:
            seen.append(xs[i])
        except IndexError:
            seen.append("IndexError")
        i += 1
    return seen


def after_clear():
    xs = [5] * 3
    xs.clear()
    try:
        return xs[0]
    except IndexError:
        return "IndexError"


def pop_in_loop():
    xs = [1, 2, 3, 4]
    out = []
    for i in range(len(xs)):
        if i == 1:
            del xs[2:]
        try:
            out.append(xs[i])
        except IndexError:
            out.append("IndexError")
    return out


print(after_pop())
print(checked_then_cleared())
print(after_clear())
print(pop_in_loop())

# Repeated-list storage stays a list of objects after a mixed-type store.
flags = [False] * 4
flags[1] = True
print(flags, flags[True])
flags[2] = 1
print(flags, flags[2])
ints = [0] * 4
ints[1] = 7
ints[2] = "x"
print(ints, ints[2], ints[1:3])


def block_marks(token_ids):
    in_block = [False] * len(token_ids)
    block_idx = [-1] * len(token_ids)
    depth = 0
    current_block = -1
    for i, tid in enumerate(token_ids):
        if tid == 244:
            depth += 1
            current_block += 1
        if depth > 0:
            in_block[i] = True
            block_idx[i] = current_block
        if tid == 230 and depth > 0:
            depth -= 1
    return in_block, block_idx


marks, blocks = block_marks([229, 244, 245, 246, 247, 248, 227, 230])
print(marks, blocks, len(marks), len(blocks))
