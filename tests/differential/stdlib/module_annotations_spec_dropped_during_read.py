"""Purpose: a module's __spec__ may be deleted by its own _initializing property."""

import types

events = []
module = types.ModuleType("probe")


class Spec:
    def __init__(self, busy):
        self.busy = busy

    @property
    def _initializing(self):
        del module.__spec__
        events.append("spec read")
        return self.busy

    def __del__(self):
        events.append(f"spec freed {self.busy}")


def annotate(format):
    events.append("annotate")
    return {"value": int}


module.__annotate__ = annotate
for busy in (True, False):
    module.__spec__ = Spec(busy)
    print(module.__annotations__)
    print(hasattr(module, "__spec__"), "__annotations__" in vars(module))
    print(events)
    events.clear()
