import asyncio, json
from itertools import product

def item():
    return 7

for action, default in product(("value","await-stop","sync-stop","sync-fail","nonawaitable","await-fail"), (False, True)):
    trace=[]
    class Async:
        def __aiter__(self):
            trace.append("aiter")
            return self
        def __anext__(self):
            trace.append("anext")
            if action == "sync-stop":
                raise StopAsyncIteration("sync")
            if action == "sync-fail":
                raise LookupError("sync")
            if action == "nonawaitable":
                return 88
            async def wait():
                trace.append("await")
                if action == "await-stop":
                    raise StopAsyncIteration("await")
                if action == "await-fail":
                    raise LookupError("await")
                return item()
            return wait()
    async def await_one(value):
        return await value
    it=Async()
    assert aiter(it) is it
    try:
        promise=anext(it,45) if default else anext(it)
    except Exception as e:
        observed=["call",type(e).__name__,str(e)]
        immediate=trace[:]
    else:
        immediate=trace[:]
        try:
            observed=["result",asyncio.run(await_one(promise))]
        except Exception as e:
            observed=["await",type(e).__name__,str(e)]
    print(json.dumps([action,default,immediate,observed,trace],separators=(',',':')))

for action in ("missing","none-hook","candidate-next-missing","candidate-next-none","awaitable-hook"):
    events=[]
    class Candidate:
        pass
    if action=="candidate-next-none":
        Candidate.__anext__=None
    class Source:
        def __aiter__(self):
            events.append("aiter")
            return Candidate()
    if action=="none-hook":
        Source.__aiter__=None
    elif action=="missing":
        del Source.__aiter__
    elif action=="awaitable-hook":
        class Awaitable:
            def __await__(self):
                events.append("await-hook")
                return iter(())
        Source.__aiter__=lambda self: Awaitable()
    try:
        value=aiter(Source())
        result=["ok",type(value).__name__]
    except Exception as e:
        result=[type(e).__name__,str(e)]
    print(json.dumps([action,result,events],separators=(',',':')))
