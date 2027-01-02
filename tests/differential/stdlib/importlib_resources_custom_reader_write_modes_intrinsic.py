# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1634 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20opcode.py%0AAttributeError:%20module%20'_opcode'%20has%20no%20attribute%20'has_arg'
"""Purpose: validate importlib.resources custom-reader write/read mode parity."""

import importlib.resources
import io
import os
import tempfile
import types


root = tempfile.mkdtemp(prefix="molt_resources_custom_reader_write_")
disk_path = os.path.join(root, "disk.txt")
with open(disk_path, "w", encoding="utf-8") as handle:
    handle.write("disk-old\n")


class _Reader:
    def __init__(self, path: str) -> None:
        self._path = path
        self._virtual = {"virtual.txt": b"virtual-data\n"}

    def contents(self):
        return ["disk.txt", "virtual.txt"]

    def is_resource(self, name: str) -> bool:
        return name in {"disk.txt", "virtual.txt"}

    def open_resource(self, name: str):
        if name == "disk.txt":
            with open(self._path, "rb") as handle:
                return io.BytesIO(handle.read())
        if name == "virtual.txt":
            return io.BytesIO(self._virtual[name])
        raise FileNotFoundError(name)

    def resource_path(self, name: str) -> str:
        if name == "disk.txt":
            return self._path
        raise FileNotFoundError(name)


class _Loader:
    def __init__(self, reader: _Reader) -> None:
        self._reader = reader

    def get_resource_reader(self, fullname: str):
        if fullname == "readerpkg_write":
            return self._reader
        return None


module = types.ModuleType("readerpkg_write")
module.__name__ = "readerpkg_write"
module.__package__ = "readerpkg_write"
module.__file__ = "<readerpkg_write>"
module.__spec__ = types.SimpleNamespace(
    name="readerpkg_write",
    loader=_Loader(_Reader(disk_path)),
    submodule_search_locations=[],
)

root_view = importlib.resources.files(module)
disk_entry = root_view.joinpath("disk.txt")
virtual_entry = root_view.joinpath("virtual.txt")

for entry in (disk_entry, virtual_entry):
    # CPython reads through a ResourceReader and never writes, even where it has a path.
    for mode in ("w", "wb", "a"):
        try:
            entry.open(mode)
        except ValueError as exc:
            print(entry.name, type(exc).__name__, exc)
    with entry.open("r", encoding="utf-8") as handle:
        print(entry.name, repr(handle.read()))
    with entry.open("rb") as handle:
        print(entry.name, handle.read())
