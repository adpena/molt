"""Purpose: a metaclass gives the classes that a lookup searches."""
# discovery-enters: colorsys
class Extra:
    def go(self):
        import colorsys
        print(colorsys.__name__)


class Meta(type):
    def mro(cls):
        return [cls, Extra, object]


class Plain(metaclass=Meta):
    pass


Plain().go()
