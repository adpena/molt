import asyncio,json
for case in ("missing","initial-none","bad-result","next-none","non-awaitable","sync-stop","await-stop"):
    class Candidate:
        pass
    class Source:
        def __aiter__(self):
            return Candidate()
    if case=="missing": del Source.__aiter__
    if case=="initial-none": Source.__aiter__=None
    if case=="next-none": Candidate.__anext__=None
    if case=="non-awaitable": Candidate.__anext__=lambda self:55
    if case=="sync-stop":
        def stop(self): raise StopAsyncIteration()
        Candidate.__anext__=stop
    if case=="await-stop":
        async def stop(self): raise StopAsyncIteration()
        Candidate.__anext__=stop
    async def drive():
        async for x in Source():
            return x
        return "end"
    try: ans=["result",asyncio.run(drive())]
    except Exception as e: ans=[type(e).__name__,str(e)]
    print(json.dumps([case,ans],separators=(',',':')))
