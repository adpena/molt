"""A field ceases to be plain if class construction installs a descriptor."""


def read_value(obj):
    return obj.saved + 100


def write_value(obj, value):
    obj.saved = value


class Parent:
    def __init_subclass__(cls):
        cls.value = property(read_value, write_value)


class Child(Parent):
    def __init__(self, value):
        self.value = value

    def read(self):
        return self.value


class Installer:
    def __set_name__(self, owner, name):
        owner.value = property(read_value, write_value)


class Owner:
    install = Installer()

    def __init__(self, value):
        self.value = value

    def read(self):
        return self.value


def intercept(obj, name):
    if name == "value":
        return 900
    return object.__getattribute__(obj, name)


class Assigned:
    __getattribute__ = intercept

    def __init__(self, value):
        self.value = value

    def read(self):
        return self.value


def main():
    child = Child(1)
    owner = Owner(2)
    assigned = Assigned(3)
    print(child.read(), child.value)
    print(owner.read(), owner.value)
    print(assigned.read(), assigned.value)


main()
