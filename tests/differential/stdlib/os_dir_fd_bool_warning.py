# MOLT_ENV: MOLT_CAPABILITIES=fs.read,fs.write,env.read
"""Purpose: every `dir_fd` reader warns for a bool from 3.13, before the system call.

Each function converts its arguments in the order of its signature.
"""

import glob
import os
import tempfile
import warnings

CALLS = {
    "stat": lambda: os.stat("absent-name", dir_fd=True),
    "mkdir": lambda: os.mkdir("absent-name/x", dir_fd=True),
    "access": lambda: os.access("absent-name", os.F_OK, dir_fd=True),
    "chmod": lambda: os.chmod("absent-name", 0, dir_fd=True),
    "readlink": lambda: os.readlink("absent-name", dir_fd=True),
    "symlink": lambda: os.symlink("a", "absent-name/x", dir_fd=True),
    "utime": lambda: os.utime("absent-name", dir_fd=True),
}

for action in ("always", "error"):
    for name, call in CALLS.items():
        with warnings.catch_warnings(record=True) as seen:
            warnings.simplefilter(action)
            try:
                result = call()
            except Exception as error:
                result = type(error).__name__
        print(action, name, result)
        print("   ", [(w.category.__name__, str(w.message)) for w in seen])


class Loud:
    def __bool__(self):
        raise RuntimeError("truth was asked")

    def __fspath__(self):
        raise RuntimeError("path was asked")


ORDER = {
    "access path": lambda: os.access(Loud(), os.F_OK, dir_fd="x"),
    "access mode": lambda: os.access("absent-name", "m", dir_fd="x"),
    "access dir_fd": lambda: os.access("absent-name", os.F_OK, dir_fd="x", effective_ids=Loud()),
    "access flag": lambda: os.access("absent-name", os.F_OK, effective_ids=Loud()),
    "chmod path": lambda: os.chmod(Loud(), 0, dir_fd="x"),
    "chmod mode": lambda: os.chmod("absent-name", "m", dir_fd="x"),
    "chmod dir_fd": lambda: os.chmod("absent-name", 0, dir_fd="x", follow_symlinks=Loud()),
    "chmod flag": lambda: os.chmod("absent-name", 0, follow_symlinks=Loud()),
    "utime path": lambda: os.utime(Loud(), dir_fd=True),
}

for name, call in ORDER.items():
    with warnings.catch_warnings(record=True) as seen:
        warnings.simplefilter("always")
        try:
            result = call()
        except Exception as error:
            result = (type(error).__name__, str(error))
    print("order", name, result, len(seen))

# A flag that raises leaves the file as it is.
name = os.path.join(tempfile.mkdtemp(), "times")
open(name, "w").close()
os.utime(name, (5, 7))
try:
    os.utime(name, (1, 2), follow_symlinks=Loud())
except RuntimeError as error:
    print("order utime flag", error, os.stat(name).st_mtime)
os.unlink(name)
os.rmdir(os.path.dirname(name))


class Index:
    def __init__(self, value):
        self.value = value

    def __index__(self):
        return self.value


class IndexAndPath(Index):
    def __fspath__(self):
        return "absent-name"


# A path argument that also takes a descriptor reads it with the same converter.
DESCRIPTORS = {
    "stat bool": lambda: type(os.stat(True)).__name__,
    "stat above": lambda: os.stat(2**40),
    "stat far above": lambda: os.stat(2**70),
    "stat below": lambda: os.stat(-(2**40)),
    "stat index": lambda: os.stat(Index(10**6)),
    "stat index above": lambda: os.stat(Index(2**40)),
    "stat index and path": lambda: os.stat(IndexAndPath(10**6)),
    "exists bool": lambda: os.path.exists(True),
    "chdir index": lambda: os.chdir(Index(10**6)),
    "chdir above": lambda: os.chdir(2**40),
    "chmod index": lambda: os.chmod(Index(10**6), 0),
    "utime index": lambda: os.utime(Index(10**6)),
    "truncate index": lambda: os.truncate(Index(10**6), 0),
}

for name, call in DESCRIPTORS.items():
    with warnings.catch_warnings(record=True) as seen:
        warnings.simplefilter("always")
        try:
            result = call()
        except OSError as error:
            result = (type(error).__name__, error.errno)
        except Exception as error:
            result = (type(error).__name__, str(error))
    print("descriptor", name, result, [str(w.message) for w in seen])

for pattern in ("absent-name/*.absent", "absent-name"):
    for label, value in (("bool", True), ("above", 2**40), ("index above", Index(2**40))):
        with warnings.catch_warnings(record=True) as seen:
            warnings.simplefilter("always")
            try:
                result = glob.glob(pattern, dir_fd=value)
            except Exception as error:
                result = (type(error).__name__, str(error))
        print("glob", pattern, label, result, [str(w.message) for w in seen])
