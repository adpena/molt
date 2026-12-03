"""CPython traces for nested async exit and handled-exception custody."""
import itertools
import json
import sys


def observe(body_fault, inner_mode, outer_mode):
    errors = {tag: RuntimeError(tag) for tag in ("caller", "ambient", "body", "inner", "outer")}
    labels = {id(error): label for label, error in errors.items()}
    trace = []

    def tag(error):
        return None if error is None else labels.get(id(error), "unexpected")

    def handled():
        return tag(sys.exception())

    class Pause:
        def __init__(self, name):
            self.name = name

        def __await__(self):
            yield self.name

    class Truth:
        def __init__(self, owner, mode):
            self.owner = owner
            self.mode = mode

        def __bool__(self):
            trace.append(["truth", self.owner, handled()])
            if self.mode == "truth-raise":
                raise errors[self.owner]
            return self.mode == "suppress"

    class Manager:
        def __init__(self, name, mode):
            self.name = name
            self.mode = mode

        async def __aenter__(self):
            trace.append(["enter", self.name, handled()])

        async def __aexit__(self, typ, value, tb):
            trace.append(["exit", self.name, handled(), tag(value),
                          typ is (None if value is None else type(value)),
                          tb is (None if value is None else value.__traceback__)])
            await Pause(self.name)
            trace.append(["resume", self.name, handled()])
            if self.mode == "exit-raise":
                raise errors[self.name]
            return Truth(self.name, self.mode)

    async def run():
        try:
            raise errors["ambient"]
        except RuntimeError:
            try:
                async with Manager("outer", outer_mode):
                    async with Manager("inner", inner_mode):
                        trace.append(["body", handled()])
                        if body_fault:
                            raise errors["body"]
                    trace.append(["middle", handled()])
                trace.append(["after", handled()])
            except RuntimeError as error:
                chain = []
                current = error
                while current is not None:
                    if id(current) not in labels or len(chain) == len(labels):
                        raise AssertionError("unexpected exception chain")
                    chain.append(tag(current))
                    current = current.__context__
                trace.append(["caught", tag(error), handled(), chain])
            trace.append(["restored", handled()])
        trace.append(["leaving", handled()])

    coro = run()
    try:
        raise errors["caller"]
    except RuntimeError:
        try:
            while True:
                try:
                    site = coro.send(None)
                except StopIteration:
                    break
                trace.append(["caller-yield", site, handled()])
            trace.append(["caller-done", handled()])
        finally:
            coro.close()
    return trace


def main():
    choices = ("propagate", "suppress", "exit-raise", "truth-raise")
    for body_fault, inner, outer in itertools.product((False, True), choices, choices):
        print(json.dumps([body_fault, inner, outer, observe(body_fault, inner, outer)]))


if __name__ == "__main__":
    main()
