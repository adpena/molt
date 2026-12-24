"""Purpose: the public containers of `collections` are the native ones and work (HF-1385).

`collections/__init__.py` ignores a missing native name, so a provider that lacks one
loses `collections.deque` without an error at import.
"""

from collections import ChainMap, Counter, OrderedDict, UserDict, defaultdict, deque

window = deque(maxlen=3)
for value in range(5):
    window.append(value)
window.appendleft(9)
print("deque", window, window.pop(), window.popleft(), list(window), list(reversed(window)))

groups = defaultdict(list)
for word in "one two three four five six".split():
    groups[word[0]].append(word)
print("defaultdict", dict(groups), groups["z"], len(groups))

order = OrderedDict.fromkeys("abcd", 0)
order.move_to_end("b")
order.move_to_end("c", last=False)
print("OrderedDict", list(order), order.popitem(last=False), list(reversed(order)))
print("Counter", Counter("abracadabra").most_common(2), Counter(a=2) - Counter(a=1))
print("ChainMap", dict(ChainMap({"a": 1}, {"a": 2, "b": 3})))


class Upper(UserDict):
    def __setitem__(self, key, value):
        super().__setitem__(key.upper(), value)


print("UserDict", Upper(a=1), "A" in Upper(a=1))


class ReversedKeys(dict):
    def __reversed__(self):
        return iter(["own"])


print("own __reversed__", list(reversed(ReversedKeys(a=1))), list(reversed({"a": 1, "b": 2})))
