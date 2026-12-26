# MOLT_ENV: MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: the default finders and hooks work in a program without `import importlib`."""

import sys

finder = sys.path_hooks[1](".")
print(type(finder).__name__, finder.find_spec("hooks_absent"))
# The directory itself differs: a WASI program starts in "/".
print(finder.path[:1], sys.path_hooks[1](finder.path).path == finder.path)
try:
    sys.path_hooks[0](".")
except ImportError as error:
    print("not an archive", error.name)
print([getattr(item, "__name__", item) for item in sys.meta_path])
print(sys.meta_path[-1].find_spec("hooks_absent", ["."]))
print(sys.meta_path[-1].invalidate_caches())
for importer in sys.meta_path[:2]:
    try:
        print(importer.is_package("sys"))
    except ImportError as error:
        print(type(error).__name__, error, error.name)
