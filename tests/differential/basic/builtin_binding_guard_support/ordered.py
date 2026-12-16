"""An imported initializer publishes functions under successive builtin bindings."""

x = 10


def local_class():
    class C:
        x = 1
        x += 2
        before = x
        del x

    return C.before, hasattr(C, "x")


print(local_class(), x)


class Marker:
    def __del__(self):
        print("drop")


def override(raise_error):
    try:
        return Marker()
    finally:
        print("cleanup")
        if raise_error:
            raise ValueError()
        return print("replacement")


def overrides():
    override(False)
    try:
        override(True)
    except ValueError:
        print("caught")


overrides()


class Hidden(Exception):
    @property
    def __traceback__(self):
        print("getter")
        return None


class Manager:
    def __enter__(self):
        pass

    def __exit__(self, typ, exc, tb):
        print(tb is None)
        return True


def suppress():
    with Manager():
        raise Hidden()


suppress()


def before_class_creation(read):
    try:
        return read()
    except NameError as error:
        return str(error)


class Early:
    def read():
        return __class__

    print(before_class_creation(read))


def run():
    try:
        return probe()
    except ImportError:
        return 93


globals().update(__builtins__={})


def probe():
    import sys

    return sys.version_info.major
