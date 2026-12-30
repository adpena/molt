"""Purpose: a store through a closure cell writes the local itself."""
# discovery-enters: colorsys
def main():
    flag = False
    def read():
        return flag
    read.__closure__[0].cell_contents = True
    if flag:
        import colorsys
        print(colorsys.rgb_to_hsv(1.0, 0.0, 0.0))
main()
