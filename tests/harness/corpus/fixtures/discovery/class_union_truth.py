"""Purpose: the union of two classes is an object, and it is true."""
# discovery-enters: colorsys
def f():
    class C: pass
    class D: pass
    if C | D:
        import colorsys
        print(colorsys.__name__)
f()
