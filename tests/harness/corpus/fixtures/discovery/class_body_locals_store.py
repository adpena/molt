"""Purpose: a class body reads a free name in its own namespace first."""
# discovery-enters: colorsys
def f():
    flag = False
    class C:
        locals()["flag"] = True
        if flag:
            import colorsys
            print(colorsys.__name__)
f()
