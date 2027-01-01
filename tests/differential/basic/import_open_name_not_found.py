"""Purpose: an import whose name the build cannot know misses as in CPython.

No statement here names an absent module, so only the computed name makes the
program need the module search of the run time.
"""

try:
    __import__("_".join(["molt", "no", "such", "module"]))
except ModuleNotFoundError as error:
    print(error.msg, error.name, error.path)
print(__import__("".join(["s", "ys"])).__name__)
