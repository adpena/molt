# MOLT_META: stderr=exception_signature
ENTRY = list(globals())
import os  # noqa: E402 - the first statement reads the namespace.


def show(namespace):
    spec = namespace["__spec__"]
    print(
        namespace["__name__"],
        namespace["__package__"],
        os.path.basename(namespace["__file__"]),
        [os.path.basename(entry) for entry in namespace.get("__path__", ["none"])],
    )
    print(
        "spec",
        spec.name,
        spec.parent,
        spec.has_location,
        spec._initializing,
        spec.origin == namespace["__file__"],
        spec.loader is namespace["__loader__"],
        spec.submodule_search_locations is namespace.get("__path__"),
    )


print("package", ENTRY)
show(globals())
