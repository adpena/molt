def observe_copy_recheck(row):
    events = []
    first = AttributeError("first")
    second = RuntimeError("second")

    class Source(dict):
        attempts = 0

        def __iter__(self):
            events.append("iter")
            return super().__iter__()

        @property
        def keys(self):
            self.attempts += 1
            events.append("bind:" + str(self.attempts))
            if self.attempts == 1:
                return self.fail
            if row["retry"] == "absent":
                raise AttributeError("missing")
            if row["retry"] == "raise":
                raise second
            return self.fail

        def fail(self):
            events.append("call")
            raise first

    source = Source({"present": 1})
    try:
        if row["copy_attribute"] == "display":
            result = {**source}
        elif row["copy_attribute"] == "rest":
            match source:
                case {**rest}:
                    result = rest
        else:
            match source:
                case {"absent": 1, **rest}:
                    result = rest
                case _:
                    result = "miss"
    except Exception as exception:
        result = [type(exception).__name__, exception is first,
                  exception is second, exception.__context__ is first]
    return [events, result]


if __name__ == "__main__":
    for form in ("display", "rest", "unmatched"):
        for retry in ("present", "absent", "raise"):
            print(form, retry, observe_copy_recheck({"copy_attribute": form, "retry": retry}))
