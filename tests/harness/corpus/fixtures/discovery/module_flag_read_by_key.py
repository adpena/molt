"""Purpose: a keyed read of a module's own mapping sees an earlier keyed store."""

flag = False
globals()["flag"] = True
if globals().get("flag"):
    import colorsys

    print(colorsys.rgb_to_hsv(1.0, 0.0, 0.0))
else:
    print("store is lost")
