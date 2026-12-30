"""Purpose: a type parameter reaches each kind of body, and global and nonlocal keep their names."""


class Outer[T]:
    def plain(self):
        type Alias = T
        return Alias

    def generated(self):
        type Alias = T
        yield Alias

    async def awaited(self):
        type Alias = T
        return Alias

    async def streamed(self):
        type Alias = T
        yield Alias

    def own[T](self):
        type Alias = T
        yield Alias


def finish(step):
    try:
        step.send(None)
    except StopIteration as stop:
        return stop.value


owner = Outer()
(parameter,) = Outer.__type_params__
for alias in (
    owner.plain(),
    next(owner.generated()),
    finish(owner.awaited()),
    finish(owner.streamed().__anext__()),
):
    print(alias.__name__, alias.__value__ is parameter)
(own,) = Outer.own.__type_params__
print("own", next(owner.own()).__value__ is own, own is parameter)


T = int


class Declared[T]:
    global T
    value: T
    seen = T


print("global", Declared.__annotations__, Declared.seen, Declared.__type_params__)


def outer():
    T = str

    class Subject[U]:
        nonlocal T
        value: T
        seen = T
        T = bytes

    return Subject, T


subject, changed = outer()
print("nonlocal", subject.seen, subject.__type_params__, changed)
print("nonlocal annotation", subject.__annotations__)
