"""Observe enumerate recipes, shared source progress, and separate counters."""


def observe(label, index, subclass, warmup, schedule):
    trace = []
    events = iter(warmup + [event for _, event in schedule])

    class Source:
        def __iter__(self):
            trace.append("iter")
            return self

        def __next__(self):
            trace.append("next")
            kind, payload = next(events)
            if kind == "item":
                return payload
            if kind == "stop":
                raise StopIteration(payload)
            raise RuntimeError("source")

    class Derived(enumerate):
        pass

    def step(stream):
        try:
            return {"item": list(next(stream))}
        except StopIteration as error:
            return {"stop": error.value}
        except RuntimeError as error:
            if type(error) is not RuntimeError or str(error) != "source":
                raise
            return {"raise": "RuntimeError"}

    source = Source()
    cls = Derived if subclass else enumerate
    original = cls(source, index)
    before = original.__reduce__()[1][1]
    warmed = [step(original) for _ in warmup]
    recipe = original.__reduce__()
    again = original.__reduce__()
    constructor, args = recipe
    if constructor is not cls:
        raise AssertionError("reduce did not return the actual class")
    shape = [
        "subclass" if constructor is Derived else constructor.__name__,
        len(recipe),
        len(args),
        args[0] is source,
        args is again[1],
    ]
    replay = constructor(*args)
    if type(replay) is not cls or replay.__reduce__()[1][0] is not source:
        raise AssertionError("reconstruction changed class or source")
    steps = [step(original if use_original else replay) for use_original, _ in schedule]
    actual = {
        "shape": shape,
        "before": before,
        "atReplay": args[1],
        "warmup": warmed,
        "steps": steps,
        "after": [e.__reduce__()[1][1] for e in (original, replay)],
        "trace": trace,
        "signature": enumerate.__reduce__.__text_signature__,
    }
    print(label, ((index, subclass, warmup, schedule), actual))


alternate = [(True, ("item", 7)), (False, ("item", 8)), (True, ("item", 9)), (True, ("item", 10))]
resume = [(False, ("stop", 42)), (True, ("fail", None)), (False, ("item", 7)), (True, ("item", 8))]
mixed = [("item", 1), ("stop", 4), ("fail", None), ("item", 2)]
observe("exact-unaltered", 0, False, [], alternate)
observe("exact-signed-crossing", (1 << 63) - 2, False, [("item", 1)], alternate)
observe("derived-mixed-warmup", 700, True, mixed, resume)
observe("derived-positive-bigint", 1 << 100, True, [], resume)
observe("exact-negative-bigint", -(1 << 100), False, mixed, alternate)
observe("derived-stop-zero", 0, True, [("stop", 0)], resume)
