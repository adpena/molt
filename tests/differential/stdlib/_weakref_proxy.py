"""A proxy has one public weak identity even when callbacks reenter a mapping."""

import _weakref as wr


class Box:
    def __init__(self, value):
        self.value = value

    def __len__(self):
        return self.value

    def __getitem__(self, index):
        return self.value + index

    def __add__(self, other):
        return self.value + other.value if type(other) is Box else -1

    def __rsub__(self, other):
        return other - self.value


class CallableBox(Box):
    def __call__(self, arg, *, scale):
        return self.value + arg * scale


events = []


def observed(handle):
    events.append(handle)


box = Box(3)
first = wr.proxy(box, observed)
proxy = wr.proxy(box)
ref = wr.ref(box)
second = wr.ref(box, observed)
handles = wr.getweakrefs(box)
print("ref", wr.ref is wr.ReferenceType, wr.ref(box) is ref, ref() is box)
print(
    "proxy", type(proxy) is wr.ProxyType, callable(proxy), wr.proxy(box, None) is proxy
)
print("distinct", ref is not proxy, proxy is not first, wr.getweakrefcount(box))
print(
    "order",
    handles[0] is ref,
    handles[1] is proxy,
    handles[2] is second,
    handles[3] is first,
)
print(
    "opaque",
    hasattr(first, "_ref"),
    hasattr(first, "__callback__"),
    first.__class__ is Box,
)
print("live-repr", "; to 'Box' at " in repr(first))
print("slots", len(proxy), proxy[2], proxy + first, 10 - proxy)
proxy.value = 5
proxy.attr = "shared"
print("mutate", box.value, box.attr, proxy.__dict__ is box.__dict__)
del proxy.attr
print("deleted", hasattr(box, "attr"))
try:
    hash(proxy)
except TypeError as exc:
    print("hash", type(exc).__name__, exc)
for use in (lambda: {proxy: 1}, lambda: {}.get(proxy), lambda: {proxy}):
    try:
        print("key", use())
    except TypeError as exc:
        print("key", exc)
print("ref key", {ref: 1}[wr.ref(box)], hash(ref) == hash(box))
try:
    wr.ReferenceType.__call__(first)
except TypeError as exc:
    print("descriptor", type(exc).__name__)
try:
    wr.ReferenceType.__callback__.__get__(first)
except TypeError as exc:
    print("callback-descriptor", type(exc).__name__)
target = CallableBox(7)
call = wr.proxy(target)
print("call", type(call) is wr.CallableProxyType, callable(call), call(4, scale=2))
print("call-cache", wr.proxy(target) is call, wr.getweakrefs(target)[0] is call)
del target
try:
    call(1, scale=2)
except ReferenceError as exc:
    print("dead-call", str(exc))

store = {"ref": ref, "proxy": proxy}
print("live", wr._remove_dead_weakref(store, "ref"), len(store))
del box
print("callbacks", len(events), events[0] is second, events[1] is first)
print("death", ref() is None, repr(proxy).endswith("; dead>"))
try:
    print(proxy.value)
except ReferenceError as exc:
    print("dead-read", str(exc))
try:
    bool(proxy)
except ReferenceError as exc:
    print("dead-bool", str(exc))
for key in ("ref", "proxy", "missing"):
    print("remove", key, wr._remove_dead_weakref(store, key), len(store))
try:
    wr._remove_dead_weakref(None, "key")
except TypeError as exc:
    print("wrong-dict", str(exc))
store["bad"] = 1
try:
    wr._remove_dead_weakref(store, "bad")
except TypeError as exc:
    print("invalid", str(exc), store["bad"])


class Key:
    replace = False

    def __hash__(self):
        if self.replace:
            self.replace = False
            store[self] = replacement
        return 23


other = Box(9)
replacement = wr.ref(other)
key = Key()
store[key] = ref
key.replace = True
wr._remove_dead_weakref(store, key)
print("reentered", store[key] is replacement, replacement() is other)
