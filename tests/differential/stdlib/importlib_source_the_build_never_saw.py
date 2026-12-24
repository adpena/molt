# MOLT_ENV: MOLT_CAPABILITIES=fs.read,fs.write,env.read,os.getpid
"""Purpose: a file that appears after the build is a module that does not exist.

CPython runs such a file. Molt refuses it with ModuleNotFoundError, for source
and for bytecode. Each file raises that same error itself, so the two agree on
the class, the text and the `name` attribute.
"""

import importlib
import importlib._bootstrap_external as external
import importlib.util
import os
import sys

print(type(vars(external._LoaderBasics)["exec_module"]).__name__)
print(external.SourceFileLoader.exec_module is external._LoaderBasics.exec_module)

# tempfile does not import on Molt yet (HF-1408).
base = os.environ.get("TMPDIR", "/tmp")
if not os.path.isdir(base):
    base = os.getcwd()  # a WASI program sees no host temp directory
root = os.path.join(base, f"late_source_{os.getpid()}")
package = os.path.join(root, "late_package")
os.mkdir(root)
os.mkdir(package)
sys.dont_write_bytecode = True
try:
    texts = {}
    for name in ("late_source", "late_bytecode", "late_package", "late_direct"):
        texts[name] = (
            f"raise ModuleNotFoundError(\"No module named '{name}'\", name='{name}')\n"
        )
    with open(os.path.join(root, "late_source.py"), "w") as handle:
        handle.write(texts["late_source"])
    try:
        code = compile(texts["late_bytecode"], "late_bytecode.py", "exec")
        data = external._code_to_timestamp_pyc(code)
    except (TypeError, ValueError):
        data = external.MAGIC_NUMBER + bytes(12)
    with open(os.path.join(root, "late_bytecode.pyc"), "wb") as handle:
        handle.write(data)
    with open(os.path.join(package, "__init__.py"), "w") as handle:
        handle.write(texts["late_package"])
    direct = os.path.join(root, "late_direct.py")
    with open(direct, "w") as handle:
        handle.write(texts["late_direct"])

    sys.path.insert(0, root)
    importlib.invalidate_caches()
    for name in ("late_source", "late_bytecode", "late_package"):
        for load in (importlib.import_module, __import__):
            try:
                load(name)
            except Exception as error:
                print(type(error).__name__, error, getattr(error, "name", None))
            print(name in sys.modules)

    loader = external.SourceFileLoader("late_direct", direct)
    spec = importlib.util.spec_from_file_location("late_direct", direct, loader=loader)
    module = importlib.util.module_from_spec(spec)
    try:
        loader.exec_module(module)
    except Exception as error:
        print(type(error).__name__, error, getattr(error, "name", None))
finally:
    for folder in (package, root):
        for name in os.listdir(folder):
            os.remove(os.path.join(folder, name))
        os.rmdir(folder)
