asked = []


def __getattr__(name):
    asked.append(name)
    raise AttributeError(name)
