"""Purpose: a class body that falls back to a module name sees a keyed store."""

flag = False
globals()["flag"] = True


class Reader:
    if flag:
        import colorsys

        value = colorsys.rgb_to_hsv(1.0, 0.0, 0.0)
    else:
        value = "store is lost"
    flag = "class name"


print(Reader.value, Reader.flag)
