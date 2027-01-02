# MOLT_ENV: MOLT_CAPABILITIES=fs.read
# MOLT_META: verified_subset_scope=capability_policy expect_fail=molt expect_fail_reason=requires_fs_write_capability expect_molt_returncode=0 expect_molt_stdout_sha256=199398e6a5302bdbe006912fafd123a730a7425ec5deaf0acd567b9324f2b718 expect_molt_error=none
"""Purpose: a program that may only read sees that refused writes left nothing.

CPython has no capabilities and makes the changes, then removes them. Molt must
refuse each one, and its own granted read must find the directory unchanged.
"""

import _io
import posix

NEW = "molt_denied_new"


def attempt(label, make, undo):
    try:
        made = make()
    except PermissionError:
        print(label, "PermissionError", sorted(posix.listdir(".")) == before)
        return
    print(label, "made", sorted(posix.listdir(".")) == before)
    if made is not None:
        posix.close(made)
    undo(NEW)


before = sorted(posix.listdir("."))
print("fresh", NEW not in before)
attempt("mkdir", lambda: posix.mkdir(NEW), posix.rmdir)
flags = posix.O_WRONLY | posix.O_CREAT
attempt("create", lambda: posix.open(NEW, flags), posix.unlink)
attempt("create read", lambda: posix.open(NEW, posix.O_RDWR | posix.O_CREAT), posix.unlink)
for mode in ("wb", "xb", "ab", "w+b"):
    attempt("_io.open " + mode, lambda: _io.open(NEW, mode).close(), posix.unlink)
print("still granted", posix.stat(".") is not None, posix.listdir(".") != [])
