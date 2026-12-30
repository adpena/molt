"""Purpose: differential coverage for os.pipe fd shape and the inheritable default of new descriptors."""

import os

rfd, wfd = os.pipe()
try:
    print("pipe_ints", isinstance(rfd, int), isinstance(wfd, int))
    print("pipe_distinct", rfd != wfd)
    print("pipe_inheritable", os.get_inheritable(rfd), os.get_inheritable(wfd))
    copy = os.dup(rfd)
    print("dup_inheritable", os.get_inheritable(copy))
    os.close(copy)
finally:
    os.close(rfd)
    os.close(wfd)
