"""The captured Python function published by captured_function_defaults."""


def live_defaults(value, /, amount=2, *, key=3, extra=5):
    return value, amount, key, extra


captured_defaults = live_defaults
