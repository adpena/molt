"""Purpose: the class of a native instance is a value like any other."""
# discovery-enters: colorsys
def main():
    data = [3, 1]
    if data.__class__ is list:
        import colorsys
        print(colorsys.rgb_to_hsv(1.0, 0.0, 0.0))
main()
