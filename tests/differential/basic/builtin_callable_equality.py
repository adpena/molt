"""Purpose: builtin methods and method wrappers compare by receiver and function.

Each access makes a new object, so identity is the wrong answer. CPython:
Objects/methodobject.c meth_richcompare and meth_hash, Objects/descrobject.c
wrapper_richcompare and wrapper_hash.
"""


class Box:
    def method(self):
        pass


def check(label, left, right):
    print(label, left == right, left != right, hash(left) == hash(right))


first, second = {}, {}
items = [1]
box, other = Box(), Box()

print(first.clear is first.clear, items.__len__ is items.__len__)
# The receivers are equal and unhashable: only their identity counts.
check("same dict", first.clear, first.clear)
print("equal dicts", first.clear == second.clear, first.clear != second.clear)
print("other name", first.clear == first.copy)
check("class method", dict.fromkeys, dict.fromkeys)
print("two classes", dict.__new__ == list.__new__, dict.fromkeys == list.append)
check("wrapper", items.__len__, items.__len__)
print("wrapper other receiver", items.__len__ == [1].__len__)
print("wrapper other name", items.__len__ == items.__iter__)
print("wrapper and method", items.__len__ == items.append)
check("python method", box.method, box.method)
print("python method other receiver", box.method == other.method)
check("function", len, len)
print("two functions", len == repr)

# Each access finds the same key.
print(len({first.clear, first.clear, second.clear, items.__len__, items.__len__}))
print({first.clear: "found"}[first.clear], [first.clear].index(first.clear))

kind = type(first.clear)
print(kind.__eq__(first.clear, first.clear), kind.__eq__(first.clear, 1))
print(kind.__lt__(first.clear, first.clear))
print("__eq__" in kind.__dict__, "__hash__" in kind.__dict__)
print("__eq__" in type(items.__len__).__dict__, "__hash__" in type(items.__len__).__dict__)
try:
    first.clear < second.clear
except TypeError as error:
    print(error)
