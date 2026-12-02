from asyncio import CancelledError
import itertools
import json
import sys


def observe(cancel_at, body_fault, exit_action):
    events = []
    cancel = CancelledError("cancel")
    original = ValueError("original")
    replacement = RuntimeError("exit")
    identities = {id(cancel): "cancel", id(original): "body", id(replacement): "exit"}

    def label(exc):
        return identities.get(id(exc))

    class Step:
        def __init__(self, site):
            self.site = site

        def __await__(self):
            events.append(["await", self.site, label(sys.exception())])
            try:
                yield self.site
            except CancelledError as error:
                events.append(["delivered", self.site, label(error), label(error.__context__)])
                raise
            events.append(["resume", self.site, label(sys.exception())])

    class Flag:
        def __bool__(self):
            events.append(["truth", label(sys.exception())])
            if exit_action == "truth-raise":
                raise replacement
            return exit_action == "suppress"

    class Manager:
        async def __aenter__(self):
            events.append(["enter"])
            await Step("enter")
            return self

        async def __aexit__(self, kind, error, trace):
            events.append(["exit", label(error), label(sys.exception()),
                           kind is (None if error is None else type(error)),
                           trace is (None if error is None else error.__traceback__)])
            await Step("exit")
            if exit_action == "exit-raise":
                raise replacement
            return Flag()

    async def run():
        async with Manager():
            events.append(["body"])
            await Step("body")
            if body_fault:
                raise original
        events.append(["after"])

    coro = run()
    next_action = None
    injected = False
    try:
        while True:
            if next_action == cancel_at and not injected:
                events.append(["inject", cancel_at])
                injected = True
                next_action = coro.throw(cancel)
            else:
                next_action = coro.send(None)
            events.append(["suspend", next_action])
    except StopIteration:
        events.append(["done"])
    except BaseException as error:
        events.append(["escape", label(error), label(error.__context__)])
    return events


if __name__ == "__main__":
    for site, body, final in itertools.product(
        ("none", "enter", "body", "exit"), (False, True),
        ("propagate", "suppress", "truth-raise", "exit-raise"),
    ):
        print(json.dumps([site, body, final, observe(site, body, final)], separators=(",", ":")))
