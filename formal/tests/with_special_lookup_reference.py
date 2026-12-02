"""Observe type-only acquisition by the real with and async with statements."""
import asyncio
from itertools import product


def cases(minor):
    for syntax, enter, leave in product(
        ("sync", "async"),
        ("working", "absent", "attribute-error", "failing", "noncallable", "raises-on-call", "replaces-exit"),
        ("working", "absent", "attribute-error", "failing", "noncallable"),
    ):
        yield {"minor": minor, "syntax": syntax, "enter": enter, "leave": leave}


def observe(row):
    events = []
    asynchronous = row.get("syntax") == "async"
    enter_name, exit_name = (("__aenter__", "__aexit__") if asynchronous
                                 else ("__enter__", "__exit__"))
    errors = {
        "enter": AttributeError("enter descriptor attribute error"),
        "exit": AttributeError("exit descriptor attribute error"),
        "enter-fail": ValueError("enter descriptor failed"),
        "exit-fail": ValueError("exit descriptor failed"),
        "call": LookupError("enter call failed"),
    }

    def enter(instance):
        events.append("call-enter")
        if row["enter"] == "raises-on-call":
            raise errors["call"]
        if row["enter"] == "replaces-exit":
            setattr(Manager, exit_name, async_replacement if asynchronous else replacement)
        return instance

    def leave(instance, kind, value, traceback):
        events.append("call-original-exit")
        return False

    def replacement(instance, kind, value, traceback):
        events.append("call-replacement-exit")
        return False


    async def async_enter(instance):
        return enter(instance)

    async def async_leave(instance, kind, value, traceback):
        return leave(instance, kind, value, traceback)

    async def async_replacement(instance, kind, value, traceback):
        return replacement(instance, kind, value, traceback)

    class Descriptor:
        def __init__(self, label, mode, callback):
            self.label = label
            self.mode = mode
            self.callback = callback

        def __get__(self, receiver, owner):
            events.append("lookup-" + self.label)
            if self.mode == "attribute-error":
                raise errors[self.label]
            if self.mode == "failing":
                raise errors[self.label + "-fail"]
            if self.mode == "noncallable":
                return 13
            return self.callback.__get__(receiver, owner)

    class Meta(type):
        def __getattribute__(self, name):
            if name in (enter_name, exit_name):
                events.append("unexpected-metaclass-" + name)
            return super().__getattribute__(name)

    class Manager(metaclass=Meta):
        pass

    if row["enter"] != "absent":
        entry = Descriptor("enter", row["enter"], async_enter if asynchronous else enter)
        setattr(Manager, enter_name, entry)
    if row["leave"] != "absent":
        exit_method = Descriptor("exit", row["leave"], async_leave if asynchronous else leave)
        setattr(Manager, exit_name, exit_method)
    receiver = Manager()

    def instance_enter():
        events.append("unexpected-instance-enter")
        return receiver

    object.__setattr__(receiver, enter_name, instance_enter)
    object.__setattr__(receiver, exit_name, lambda *args: events.append("unexpected-instance-exit"))
    async def await_body():
        async with receiver as bound:
            events.append("body" if bound is receiver else "wrong-body-binding")

    try:
        if asynchronous:
            asyncio.run(await_body())
        else:
            with receiver as bound:
                events.append("body" if bound is receiver else "wrong-body-binding")
    except (TypeError, AttributeError, ValueError, LookupError) as exc:
        result = [
            "error", type(exc).__name__, str(exc), any(exc is candidate for candidate in errors.values())
        ]
    else:
        result = ["return"]
    return [events, result]
