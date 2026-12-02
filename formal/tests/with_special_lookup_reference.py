"""Bind and call the two synchronous context manager methods via real with."""
from itertools import product


def cases(minor):
    for enter, leave in product(
        ("working", "absent", "attribute-error", "failing", "noncallable", "raises-on-call", "replaces-exit"),
        ("working", "absent", "attribute-error", "failing", "noncallable"),
    ):
        yield {"minor": minor, "enter": enter, "leave": leave}


def observe(row):
    events = []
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
            Manager.__exit__ = replacement
        return instance

    def leave(instance, kind, value, traceback):
        events.append("call-original-exit")
        return False

    def replacement(instance, kind, value, traceback):
        events.append("call-replacement-exit")
        return False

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
            if name in ("__enter__", "__exit__"):
                events.append("unexpected-metaclass-" + name)
            return super().__getattribute__(name)

    class Manager(metaclass=Meta):
        pass

    if row["enter"] != "absent":
        Manager.__enter__ = Descriptor("enter", row["enter"], enter)
    if row["leave"] != "absent":
        Manager.__exit__ = Descriptor("exit", row["leave"], leave)
    receiver = Manager()

    def instance_enter():
        events.append("unexpected-instance-enter")
        return receiver

    object.__setattr__(receiver, "__enter__", instance_enter)
    object.__setattr__(receiver, "__exit__", lambda *args: events.append("unexpected-instance-exit"))
    try:
        with receiver as bound:
            events.append("body" if bound is receiver else "wrong-body-binding")
    except (TypeError, AttributeError, ValueError, LookupError) as exc:
        result = [
            "error", type(exc).__name__, str(exc), any(exc is candidate for candidate in errors.values())
        ]
    else:
        result = ["return"]
    return [events, result]
