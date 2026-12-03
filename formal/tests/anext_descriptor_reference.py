"""Differential observations for __anext__ descriptor binding at each use."""
import json


def observe(route, mode):
    trace = []
    sentinel = StopAsyncIteration("slot stop") if mode == "bind-stop" else LookupError("slot error")

    class Ready:
        def __await__(self):
            trace.append("drive")
            if False:
                yield
            return "value"

    class Next:
        def __get__(self, obj, owner):
            trace.append(["bind", obj is it, owner is Iterator])
            if mode in ("bind-stop", "bind-lookup"):
                raise sentinel
            if mode == "non-callable":
                return 17
            def call():
                trace.append("call")
                if mode == "replacement":
                    def replace_late(self):
                        trace.append("replacement")
                        raise StopAsyncIteration
                    Iterator.__anext__ = replace_late
                return Ready()
            return call

    class Iterator:
        __anext__ = Next()

        def __aiter__(self):
            trace.append("aiter")
            return self

        def __getattribute__(self, name):
            if name == "__anext__":
                trace.append("instance-lookup")
                raise AssertionError("not a slot lookup")
            return object.__getattribute__(self, name)

    it = Iterator()

    async def run():
        if route == "loop":
            values = []
            async for v in it:
                values.append(v)
                if mode != "replacement":
                    break
            return values
        if route == "default":
            return await anext(it, "default")
        return await anext(it)

    coroutine = run()
    try:
        coroutine.send(None)
    except StopIteration as result:
        outcome = ["result", result.value]
    except Exception as error:
        outcome = ["raise", type(error).__name__, str(error), error is sentinel, error.__cause__ is sentinel, error.__context__ is sentinel, (type(error.__context__).__name__ if error.__context__ else None)]
    else:
        raise AssertionError("fixture unexpectedly suspended")
    finally:
        coroutine.close()
    return [route, mode, outcome, trace]


if __name__ == "__main__":
    for lane in ("loop", "plain", "default"):
        for fixture in ("value", "bind-stop", "bind-lookup", "non-callable", "replacement"):
            print(json.dumps(observe(lane, fixture), separators=(",", ":")))
