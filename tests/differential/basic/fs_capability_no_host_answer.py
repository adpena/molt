# MOLT_ENV: MOLT_CAPABILITIES=
# MOLT_META: verified_subset_scope=capability_policy expect_fail=molt expect_fail_reason=requires_fs_capability expect_molt_returncode=0 expect_molt_stdout_sha256=e59916301f08866de99b02d8c24d27b194567edea823a7102384f95877f82ffa expect_molt_error=none
"""Purpose: without a capability no host answer reaches the program.

CPython has no capabilities. Molt must refuse each call before it asks the
host, so a path that exists and one that does not give the same answer: a host
that was asked would report the absent one as FileNotFoundError. Runs over
posix and _io alone, the entries that pinned os, io and pathlib call.
"""

import _io
import posix


def answer(call, path):
    try:
        call(path)
    except OSError as exc:
        return type(exc).__name__, exc.errno, str(exc).replace(repr(path), "PATH")
    return ("answered",)


def show(label, call, there="/", absent="/molt-denied-absent"):
    first, second = answer(call, there), answer(call, absent)
    print(label, first[0], first == second)


show("stat", posix.stat)
show("lstat", posix.lstat)
show("listdir", posix.listdir)
show("scandir", posix.scandir)
show("readlink", posix.readlink)
show("open", lambda path: posix.open(path, posix.O_RDONLY))
show("_io.open", lambda path: _io.open(path, "rb"))
show("FileIO", lambda path: _io.FileIO(path))
show("open_code", _io.open_code)
show("environ", lambda name: posix.environ.get(name), b"PATH", b"MOLT_ABSENT")
show("environ in", lambda name: name in posix.environ, b"PATH", b"MOLT_ABSENT")


def created(path):
    posix.mkdir(path)
    posix.rmdir(path)


def written(path):
    with _io.open(path, "wb") as handle:
        handle.write(b"x")
    posix.unlink(path)


for label, call in (("mkdir", created), ("write", written)):
    show(label, call, "molt_denied_new", "molt_denied_absent/new")
show("unlink", posix.unlink, "/", "molt_denied_absent")
show("rmdir", posix.rmdir, "/", "molt_denied_absent")
