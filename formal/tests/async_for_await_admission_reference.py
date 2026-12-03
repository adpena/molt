import asyncio,json
for case in ("admission-stop","admission-lookup","anext-stop","drive-stop","nonawaitable","bad-await-result"):
    trace=[]
    class A:
        def __await__(self):
            trace.append("await-lookup")
            if case=="admission-stop":
                raise StopAsyncIteration("admission sentinel")
            if case=="admission-lookup":
                raise LookupError("admission err")
            if case=="bad-await-result":
                return 2
            def g():
                trace.append("drive")
                if False: yield
                raise StopAsyncIteration("drive sentinel")
            return g()
    class Source:
        def __aiter__(self):
            return self
        def __anext__(self):
            trace.append("anext")
            if case=="anext-stop":
                raise StopAsyncIteration("sync sentinel")
            if case=="nonawaitable":
                return 8
            return A()
    async def consume():
        async for x in Source(): return x
        return "end"
    try:
        ans=["result",asyncio.run(consume())]
    except Exception as e:
        c=e.__cause__
        ans=[type(e).__name__,str(e),None if c is None else [type(c).__name__,str(c)], e.__context__ is c]
    print(json.dumps([case,ans,trace],separators=(',',':')))
