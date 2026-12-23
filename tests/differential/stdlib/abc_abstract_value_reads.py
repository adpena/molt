"""Purpose: ABC creation reads only __isabstractmethod__ on each class value.

An inherited abstract name is read from the new class through its descriptor.
"""

from abc import ABCMeta, abstractmethod

seen = []


class Spy:
    def __getattr__(self, name):
        seen.append(name)
        raise AttributeError(name)


class Flag:
    @property
    def __isabstractmethod__(self):
        seen.append("flag")
        return True


class Descriptor:
    def __init__(self, value):
        self.value = value

    def __get__(self, instance, owner):
        seen.append(("get", owner.__name__))
        return self.value


def show(cls):
    print(cls.__name__, seen, sorted(cls.__abstractmethods__))
    seen.clear()


class Base(metaclass=ABCMeta):
    spy = Spy()
    flag = Flag()


show(Base)


class Concrete(Base):
    flag = Descriptor(1)


show(Concrete)


class StillAbstract(Base):
    flag = Descriptor(Flag())


show(StillAbstract)


class Wrapped(metaclass=ABCMeta):
    @classmethod
    @abstractmethod
    def on_class(cls): ...

    @staticmethod
    @abstractmethod
    def on_nothing(): ...

    @property
    def readable(self): ...

    @readable.setter
    @abstractmethod
    def readable(self, value): ...

    @abstractmethod
    def plain(self): ...

    def concrete(self): ...


show(Wrapped)
