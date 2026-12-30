"""Purpose: `type.__new__` chooses the metaclass, and each keyword is a class keyword."""


def show(label, call):
    try:
        value = call()
        print(label, value if not isinstance(value, type) else (type(value).__name__, value.__name__, value.__bases__))
    except Exception as error:
        print(label, type(error).__name__, error)


log = []


class M1(type):
    pass


class M2(type):
    pass


class M3(M1):
    def __new__(cls, name, bases, namespace, **keywords):
        log.append(("M3.new", cls.__name__, name, sorted(keywords)))
        return super().__new__(cls, name, bases, namespace)

    def __init__(self, name, bases, namespace, **keywords):
        log.append(("M3.init", type(self).__name__, name, sorted(keywords)))
        super().__init__(name, bases, namespace)


class M4(M1):
    def __init__(self, *arguments, **keywords):
        log.append(("M4.init", type(self).__name__, len(arguments), sorted(keywords)))


class Above(type):
    def __call__(self, *arguments, **keywords):
        log.append(("Above.call", self.__name__))
        return super().__call__(*arguments, **keywords)


class M5(M1, metaclass=Above):
    pass


class M6(M1):
    def __new__(cls, *arguments, **keywords):
        log.append(("M6.new", cls.__name__))
        return 5


B1 = M1("B1", (), {})
B2 = M2("B2", (), {})
B3 = M3("B3", (), {})
B4 = M4("B4", (), {})
B5 = M5("B5", (), {})


class Entries:
    def __mro_entries__(self, bases):
        return (object,)


class Bad:
    @property
    def __mro_entries__(self):
        raise KeyError("asked")


class Plain:
    pass


class Swap(M1):
    pass


for maker in (type, M1, M2, M3, M4, M5, Swap):
    for tag, bases in (
        ("none", ()),
        ("B1", (B1,)),
        ("B2", (B2,)),
        ("B3", (B3,)),
        ("B4", (B4,)),
        ("B5", (B5,)),
        ("B1 B3", (B1, B3)),
        ("B3 B1", (B3, B1)),
        ("B1 B2", (B1, B2)),
        ("B3 B4", (B3, B4)),
        ("value", (1,)),
        ("object value", (B1, Plain())),
        ("entries", (Entries(),)),
        ("entries late", (1, Entries())),
        ("bad entries", (Bad(),)),
        ("alias", (list[int],)),
        ("bool", (bool,)),
        ("twice", (B1, B1)),
    ):
        for form, call in (
            ("call", lambda: maker("C", bases, {})),
            ("new", lambda: type.__new__(maker, "C", bases, {})),
        ):
            log.clear()
            show(f"{maker.__name__} {tag} {form}", call)
            if log:
                print("   ", log)

base6 = type.__new__(M6, "base6", (), {})
for maker in (type, M1, M6):
    log.clear()
    show(f"{maker.__name__} base6", lambda: maker("C", (base6,), {}))
    print("   ", log)


class K(type):
    def __new__(cls, name, bases, namespace, **keywords):
        log.append(("K.new", sorted(keywords)))
        return super().__new__(cls, name, bases, namespace)

    def __init__(self, name, bases, namespace, **keywords):
        log.append(("K.init", sorted(keywords)))


BK = K("BK", (), {})
log.clear()
show("keywords", lambda: type("C", (BK,), {}, extra=1))
print("   ", log)
log.clear()
show("keywords new", lambda: type.__new__(type, "C", (BK,), {}, extra=1))
print("   ", log)

show("by keyword", lambda: type(name="a", bases=(), dict={}))
show("by keyword mixed", lambda: type("a", (), dict={}))
show("one and keyword", lambda: type(1, x=2))
show("only keyword", lambda: type(x=2))
show("three and keyword", lambda: type("a", (), {}, x=2))


def statement(tag, bases, meta):
    def body():
        class C(*bases, metaclass=meta):
            pass

        return C

    log.clear()
    show("statement " + tag, body)
    if log:
        print("   ", log)


statement("B3 M1", (B3,), M1)
statement("B2 M1", (B2,), M1)
statement("B5 type", (B5,), type)
statement("value", (1,), M1)
statement("plain callable", (B3,), lambda *a, **k: ("called", len(a), sorted(k)))


seen = []


class Watch:
    def __init_subclass__(cls, **keywords):
        seen.append(sorted(keywords.items()))


class Meta(type):
    pass


for maker in (type, Meta):
    for key in ("name", "bases", "dict", "namespace", "cls", "self", "metaclass", "kwargs"):
        seen.clear()
        show(f"{maker.__name__} call {key}", lambda: maker("C", (Watch,), {}, **{key: 1}))
        show(f"{maker.__name__} new {key}", lambda: type.__new__(maker, "C", (Watch,), {}, **{key: 1}))
        print("   ", seen)
    for count in range(5):
        values = ("C", (Watch,), {}, 4)[:count]
        for keywords in ({}, {"name": "x"}, {"dict": {}}):
            tag = f"{maker.__name__} {count} {sorted(keywords)}"
            show(tag + " call", lambda: maker(*values, **keywords))
            show(tag + " new", lambda: type.__new__(maker, *values, **keywords))
            show(tag + " init", lambda: type.__init__(maker, *values, **keywords))
show("new nothing", lambda: type.__new__())
show("new value", lambda: type.__new__(1, "C", (), {}))
show("new int", lambda: type.__new__(int, "C", (), {}))
show("init nothing", lambda: type.__init__())
show("init value", lambda: type.__init__(1, "C", (), {}))


class Direct(Watch, name=1, bases=2, dict=3, namespace=4):
    pass


print(seen[-1])


class Through(Watch, metaclass=Meta, name=1, bases=2, dict=3, namespace=4):
    pass


print(seen[-1])


class NoNew(type):
    __new__ = None


class IntNew(type):
    __new__ = 5


class Vanishing(type):
    def __new__(meta, name, bases, namespace):
        del Vanishing.__new__
        return type.__new__(meta, name, bases, namespace)


class Mixin:
    pass


class Mixed(Mixin, type):
    pass


class StaticInit(type):
    __init__ = staticmethod(type.__init__)


show("new is none", lambda: NoNew("C", (), {}))
show("new is five", lambda: IntNew("C", (), {}))
show("new deletes itself", lambda: Vanishing("C", (), {}).__name__)
show("base is an object", lambda: type("C", (object(),), {}))
show("base is a mixin", lambda: Mixed("C", (Mixin(),), {}))
show("base is five", lambda: type("C", (5,), {}))
show("init is unbound", lambda: StaticInit("C", (), {}))
