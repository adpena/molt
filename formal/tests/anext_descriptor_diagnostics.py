"""Compare actual diagnostics across the three async descriptor slots."""
import json


class Raising:
    def __get__(self, obj, owner):
        raise LookupError("lookup failed")


def invoke(slot, obj):
    if slot == "__aiter__":
        return aiter(obj)
    if slot == "__anext__":
        return anext(obj)

    async def await_once():
        return await obj

    coroutine = await_once()
    try:
        return coroutine.send(None)
    finally:
        coroutine.close()


if __name__ == "__main__":
    names = (
        ("qualified", "ExternalName", "external_package"),
        ("long", "DescriptorOwner_abcdefghij_abcdefghij_abcdefghij_abcdefghij_abcdefghij", "__main__"),
        ("unicode", "界" * 24, "__main__"),
    )
    for label, name, mod in names:
        for slot in ("__aiter__", "__anext__", "__await__"):
            receiver = type(name, (), {"__module__": mod, slot: Raising()})()
            try:
                invoke(slot, receiver)
            except Exception as e:
                outcome = [type(e).__name__, str(e), e.__context__ is None, e.__cause__ is None]
                print(json.dumps([label, name, slot, *outcome]))
            else:
                raise AssertionError("the slot descriptor did not raise")
