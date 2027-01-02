"""An assert message binds its names only when the assertion fails."""


def message_store(item):
    assert item, (x := "message")
    return x


def bound_before(item):
    x = "before"
    assert item, (x := "message")
    return x


def handler_sees_store(item):
    try:
        assert item, (x := "message")
    except AssertionError as error:
        return x, str(error)
    return x


def parameter_store(item):
    assert item, (item := "message")
    return item


def deleted_in_branch(item, drop):
    value = item
    if drop:
        del value
    assert item, (value := "message")
    return value


def outcome(call, *args):
    try:
        return call(*args)
    except (AssertionError, UnboundLocalError) as error:
        return type(error).__name__, str(error)


for truth in (1, 0):
    print("message_store", truth, outcome(message_store, truth))
    print("bound_before", truth, outcome(bound_before, truth))
    print("handler_sees_store", truth, outcome(handler_sees_store, truth))
    print("parameter_store", truth, outcome(parameter_store, truth))
    for drop in (False, True):
        print("deleted", truth, drop, outcome(deleted_in_branch, truth, drop))
