"""Exercise set cursor custody without depending on hash-table ordering."""
import sys


def cases():
    for initial in (0, 1):
        for before in ([], ["hint"], ["next"], ["next", "next"]):
            for body in (
                ["grow", "hint", "restore", "hint", "next", "next"],
                ["grow", "next", "hint", "restore", "hint", "next", "next"],
                ["clear", "hint", "next", "restore", "hint", "next", "next"],
                ["grow", "next", "restore", "fresh", "hint", "next", "next"],
                ["grow", "hint", "restore", "fresh", "hint", "next", "next"],
            ):
                yield dict(initial=initial, minor=sys.version_info.minor, actions=before+body)


def observe(row):
    initial = row["initial"]
    original = {1} if initial else set()
    values = original.copy()
    cursor = iter(values)
    result = []
    for action in row["actions"]:
        if action == "clear":
            values.clear()
        elif action == "restore":
            values.intersection_update(original)
            values.update(original)
        elif action == "grow":
            values.update(original)
            values.add(2)
        elif action == "fresh":
            cursor = iter(values)
        elif action == "hint":
            result.append(["hint", cursor.__length_hint__()])
        else:
            try:
                result.append(["value", next(cursor)])
            except StopIteration:
                result.append(["stop"])
            except RuntimeError as exc:
                result.append(["error", str(exc)])
    return result
