"""Observe the per-name commit boundary of a multi-name from import."""
import sys


def rows():
    return [
        {"failure_at": failure_at, "repeat_alias": repeat_alias}
        for failure_at in (0, 1, 2, 3)
        for repeat_alias in (False, True)
    ]


def observe(failure_at, repeat_alias):
    first, second, third = "old-first", "old-second", "old-third"
    caught = None
    try:
        if repeat_alias:
            if failure_at == 0:
                from sys import (
                    _molt_missing_unique_export as first,  # noqa: F811
                    version_info as first,  # noqa: F811
                    implementation as third,
                )
            elif failure_at == 1:
                from sys import (
                    flags as first,  # noqa: F811
                    _molt_missing_unique_export as first,  # noqa: F811
                    implementation as third,
                )
            elif failure_at == 2:
                from sys import (
                    flags as first,  # noqa: F811
                    version_info as first,  # noqa: F811
                    _molt_missing_unique_export as third,
                )
            else:
                from sys import (
                    flags as first,  # noqa: F811
                    version_info as first,  # noqa: F811
                    implementation as third,
                )
        else:
            if failure_at == 0:
                from sys import (
                    _molt_missing_unique_export as first,  # noqa: F811
                    version_info as second,
                    implementation as third,
                )
            elif failure_at == 1:
                from sys import (
                    flags as first,  # noqa: F811
                    _molt_missing_unique_export as second,
                    implementation as third,
                )
            elif failure_at == 2:
                from sys import (
                    flags as first,  # noqa: F811
                    version_info as second,
                    _molt_missing_unique_export as third,
                )
            else:
                from sys import (
                    flags as first,  # noqa: F811
                    version_info as second,
                    implementation as third,
                )
    except ImportError as error:
        caught = [type(error).__name__, error.name, sys.exception() is error]

    def label(value):
        if value is sys.flags:
            return "flags"
        if value is sys.version_info:
            return "version_info"
        if value is sys.implementation:
            return "implementation"
        return value

    return [caught, [label(first), label(second), label(third)]]


if __name__ == "__main__":
    for row in rows():
        print(row["failure_at"], row["repeat_alias"], observe(**row))
