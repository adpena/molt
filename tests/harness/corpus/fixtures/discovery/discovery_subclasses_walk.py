# HF-1463 covers the native type.__subclasses__ provider.
"""Purpose: type.__subclasses__() gives a class that no expression names."""


class Base:
    pass


def define():
    class Hidden(Base):
        def run(self):
            return "subclass ran"

    return Hidden.__name__, Hidden


kept = define()
print(kept[0], Base.__subclasses__()[0]().run())
bases = [item for item in object.__subclasses__() if item.__name__ == "Base"]
print([item().run() for base in bases for item in base.__subclasses__()])
