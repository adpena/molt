"""Purpose: a store through f_locals writes the local itself."""
# discovery-enters: colorsys
import sys
def main():
    flag = False
    sys._getframe().f_locals["flag"] = True
    if flag:
        import colorsys
        print(colorsys.rgb_to_hsv(1.0, 0.0, 0.0))
main()
