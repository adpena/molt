"""Purpose: differential coverage for os.pipe fd shape, and the inheritable default and blocking mode of new descriptors."""

import errno
import os

rfd, wfd = os.pipe()
try:
    print("pipe_ints", isinstance(rfd, int), isinstance(wfd, int))
    print("pipe_distinct", rfd != wfd)
    print("pipe_inheritable", os.get_inheritable(rfd), os.get_inheritable(wfd))
    copy = os.dup(rfd)
    print("dup_inheritable", os.get_inheritable(copy))
    os.close(copy)
    print("pipe_blocking", os.get_blocking(rfd), os.get_blocking(wfd))
    print("set_blocking", os.set_blocking(rfd, 0), os.get_blocking(rfd), os.get_blocking(wfd))
    try:
        os.read(rfd, 1)
    except BlockingIOError as error:
        print("empty_read", error.errno == errno.EAGAIN)
    os.set_blocking(rfd, [1])
    print("blocking_again", os.get_blocking(rfd))
finally:
    os.close(rfd)
    os.close(wfd)
for call in (lambda: os.get_blocking(rfd), lambda: os.set_blocking(rfd, True)):
    try:
        call()
    except OSError as error:
        print("closed", error.errno == errno.EBADF)
