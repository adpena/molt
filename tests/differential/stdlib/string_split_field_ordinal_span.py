def main():
    row = "first::café::last"
    print(ord(row.split("::")[1][3]))
    print(ord(row.split("::")[1][-1]))
    try:
        print(ord(row.split("::")[8][0]))
    except IndexError as error:
        print("field index:", error)
    try:
        print(ord(row.split("::")[1][8]))
    except IndexError as error:
        print("character index:", error)


main()
