"""Members reached only through another module's instances and attributes."""


class Base:
    def describe(self):
        import colorsys

        return colorsys.rgb_to_hsv(0.2, 0.4, 0.4)


class Derived(Base):
    pass


def wrap(text):
    import textwrap

    return textwrap.shorten(text, width=12, placeholder="...")
