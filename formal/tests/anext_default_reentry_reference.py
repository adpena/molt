"""Compare direct and defaulted anext await-admission, driving, and closure."""
import json
def observe(mode, default):
    trace = []
    error = StopAsyncIteration("stop") if mode.endswith("stop") else LookupError("error")

    class Gate:
        def __await__(self):
            trace.append("await-admission")
            if mode.startswith("admission"):
                raise error
            if mode == "bad-result":
                return 3

            def consume():
                trace.append("drive-first")
                try:
                    if mode.startswith("drive"):
                        raise error
                    yield "suspend"
                    trace.append("drive-resume")
                    return "ready"
                finally:
                    trace.append("drive-finally")
            return consume()

    class Iter:
        def __anext__(self):
            trace.append("anext")
            return 3 if mode == "nonawaitable" else Gate()

    def capture(e):
        return [type(e).__name__,str(e),e is error,e.__cause__ is error,e.__context__ is error]

    try:
        result = anext(Iter(), "fallback") if default else anext(Iter())
    except BaseException as e:
        return [mode,default,["call-error",capture(e)],trace]

    async def user():
        return await result

    coroutine = user()
    try:
        yielded = coroutine.send(None)
        if mode == "close":
            coroutine.close()
            return [mode,default,["closed",yielded],trace]
        if mode == "throw":
            second = coroutine.throw(error)
        else:
            second = coroutine.send(None)
        coroutine.close()
        return [mode,default,["yield-again",yielded,second],trace]
    except StopIteration as e:
        return [mode,default,["return",e.value],trace]
    except BaseException as e:
        return [mode,default,["await-error",capture(e)],trace]
    finally:
        coroutine.close()

if __name__ == "__main__":
    for m in ("admission-stop","admission-error","drive-stop","drive-error","nonawaitable","bad-result","resume","close","throw"):
        for d in (False,True):
            print(json.dumps(observe(m,d), separators=(",",":"), sort_keys=True))
