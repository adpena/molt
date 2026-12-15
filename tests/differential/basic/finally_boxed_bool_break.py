"""HF-829. A boxed boolean must still exit a loop during exception unwinding."""


def probe(flags, fail):
    index = 0
    try:
        try:
            if fail:
                raise ValueError("outer")
        finally:
            # The heterogeneous list keeps the element dynamic. A missed
            # break reaches the loop else instead of hanging the test.
            while index < len(flags):
                flag = flags[index]
                index += 1
                if flag:
                    print("break", index)
                    break
            else:
                print("exhausted", index)
    except ValueError as exc:
        print("caught", str(exc))
    else:
        print("normal")


probe([False, True, None], False)
probe([False, True, None], True)
probe([True, None], True)
probe([False, None], True)
