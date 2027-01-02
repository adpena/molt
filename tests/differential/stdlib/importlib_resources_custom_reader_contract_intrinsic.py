# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1634 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20opcode.py%0AAttributeError:%20module%20'_opcode'%20has%20no%20attribute%20'has_arg'
"""Purpose: validate importlib.resources custom ResourceReader contract parity."""

import importlib.resources
import io
import os
import tempfile
import types


root = tempfile.mkdtemp(prefix="molt_resources_custom_reader_")
resource_path = os.path.join(root, "data.txt")
with open(resource_path, "w", encoding="utf-8") as handle:
    handle.write("reader-main\n")


class _Reader:
    def __init__(self, path: str) -> None:
        self._path = path
        self._resources = {
            "data.txt": b"reader-main\n",
            "inner.txt": b"reader-inner\n",
            "sub/leaf.txt": b"reader-sub\n",
        }

    def contents(self):
        return list(self._resources)

    def is_resource(self, name: str) -> bool:
        return name in self._resources

    def open_resource(self, name: str):
        if name not in self._resources:
            raise FileNotFoundError(name)
        return io.BytesIO(self._resources[name])

    def resource_path(self, name: str) -> str:
        if name == "data.txt":
            return self._path
        raise FileNotFoundError(name)


class _Loader:
    def __init__(self, reader: _Reader) -> None:
        self._reader = reader

    def get_resource_reader(self, fullname: str):
        if fullname == "readerpkg":
            return self._reader
        return None


module = types.ModuleType("readerpkg")
module.__name__ = "readerpkg"
module.__package__ = "readerpkg"
module.__file__ = "<readerpkg>"
module.__spec__ = types.SimpleNamespace(
    name="readerpkg",
    loader=_Loader(_Reader(resource_path)),
    submodule_search_locations=[],
)

traversable = importlib.resources.files(module)
entry_names = sorted(entry.name for entry in traversable.iterdir())
main_text = traversable.joinpath("data.txt").read_text().strip()
inner_text = traversable.joinpath("inner.txt").read_text().strip()
sub_text = traversable.joinpath("sub/leaf.txt").read_text().strip()
# A ResourceReader is flat: "sub" holds nothing, and a path below it is an orphan.
sub = traversable.joinpath("sub")
sub_names = [entry.name for entry in sub.iterdir()]
try:
    orphan = sub.joinpath("leaf.txt").read_text()
except FileNotFoundError as exc:
    orphan = f"{type(exc).__name__}: {exc}"
with importlib.resources.path(module, "data.txt") as path:
    path_text = path.read_text(encoding="utf-8").strip()

print(entry_names)
print(main_text == "reader-main")
print(inner_text == "reader-inner")
print(sub_text == "reader-sub")
print(sub.is_dir(), sub_names)
print(orphan)
print(path_text == "reader-main")
print(importlib.resources.is_resource(module, "data.txt"))
print(not importlib.resources.is_resource(module, "missing.txt"))
