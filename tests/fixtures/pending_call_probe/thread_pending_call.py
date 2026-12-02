import sys

from pending_call_probe._native import (
    arm_thread_callback,
    balanced_thread_custody,
    clear_saved,
    error_with_result,
    missing_thread_restore,
    retain_and_call,
    saved,
    thread_callback_count,
)


if sys.argv[-1] == "--invalid-custody":
    missing_thread_restore()
    raise AssertionError("invalid fixed native return escaped custody validation")

assert thread_callback_count() == 0
arm_thread_callback()
# A real taken Python backedge is the shared dispatch obligation after the
# publisher's blocking join releases/restores the main thread's GIL custody.
total = 0
for i in range(1000):
    total += i
assert thread_callback_count() == 1
arm_thread_callback()
for i in range(1000):
    total += i
assert thread_callback_count() == 2
print("foreign thread pending calls", thread_callback_count(), total)


def succeeds(values: list[object]) -> int:
    assert values[1] == 17
    values[0] = None
    values.append(23)
    return len(values)


def fails(values: list[object]) -> None:
    assert values[1] == 17
    values[0] = None
    values.append(29)
    raise ValueError("exception after native and Python mutation")


values = [succeeds]
assert retain_and_call(values) == 3
assert saved() is values
del values
assert saved() == [None, 17, 23]
clear_saved()
assert saved() is None

values = [fails]
try:
    retain_and_call(values)
except ValueError as raised:
    assert str(raised) == "exception after native and Python mutation"
else:
    raise AssertionError("native callback swallowed the original error")
assert saved() is values
del values
assert saved() == [None, 17, 29]
clear_saved()
assert saved() is None

try:
    retain_and_call()
except TypeError:
    pass
else:
    raise AssertionError("METH_O accepted a missing operand")

try:
    retain_and_call(value=[succeeds])
except TypeError:
    pass
else:
    raise AssertionError("METH_O accepted a keyword operand")

assert saved() is None
values = [11]
assert balanced_thread_custody(values) is values

try:
    error_with_result(values)
except SystemError as raised:
    assert isinstance(raised.__cause__, ValueError)
    assert str(raised.__cause__) == "native returned a value with an error"
else:
    raise AssertionError("native callback accepted a result with a pending error")
assert values == [11, None]
print("reentrant mutation, ownership, exceptions and arity verified")
