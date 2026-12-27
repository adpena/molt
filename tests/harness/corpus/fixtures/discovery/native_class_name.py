"""Purpose: the name of a native class is a string."""
# discovery-enters: colorsys
if "x".__class__.__name__ == "str":
    import colorsys
    print(colorsys.__name__)
