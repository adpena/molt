"""Purpose: a program started with stderr closed runs, as a C program does.

A shell's `2>&-` starts a program with file descriptor 2 closed. CPython runs
with sys.stderr set to None, and a native AOT executable starts with fd 2 closed. The
development JIT runner points fd 2 at its compiler output capture while it
compiles; it must close fd 2 again before the program starts, not refuse to
start (HF-371).

Both native code owners then differ from CPython the same way: the runtime
opens /dev/null at start, and with fd 2 closed that descriptor becomes fd 2,
so the child sees stderr open. The twins must agree on that until the runtime
keeps a closed fd 2 closed (HF-455).

Today no child starts: `subprocess` stops first (HF-1379), and the mark pins that
ending. With that repaired, the ending of HF-455 is exit 0 with "rc 0" and "child
ran, stderr open". Any other ending, or two tiers that end differently, fails the
case.
"""
# MOLT_ENV: MOLT_CAPABILITIES=process.exec,env.read,fs.read
# MOLT_META: backends=jit,native platforms=linux,macos expect_fail=molt expect_fail_reason=open_finding finding=HF-1379 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20_execute_child%20in%20subprocess.py%0ATypeError:%20too%20many%20positional%20arguments

import os
import subprocess
import sys


def child() -> None:
    try:
        os.fstat(2)
        state = "open"
    except OSError:
        state = "closed"
    print("child ran, stderr", state)


def main() -> None:
    if sys.argv[1:2] == ["child"]:
        child()
        return
    program = sys.argv[0]
    # CPython runs the script through its interpreter; a compiled program is
    # its own executable.
    command = (
        [sys.executable, "-I", "-S", "-B", program]
        if sys.implementation.name == "cpython"
        else [program]
    )
    result = subprocess.run(
        ["/bin/sh", "-c", 'exec "$@" 2>&-', "sh", *command, "child"],
        capture_output=True,
        text=True,
    )
    print("rc", result.returncode)
    print(result.stdout, end="")


main()
