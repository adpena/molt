from . import show

show(globals())
original = __spec__
__file__ = "chosen"
__spec__ = None
__package__ = "elsewhere"
