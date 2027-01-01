# MOLT_ENV: MOLT_CAPABILITIES=fs.read,fs.write,env.read
# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-530 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20_random.py%0AImportError:%20cannot%20import%20name%20'Random'%20from%20partially%20initialized%20module%20'random'%20(most%20likely%20due%20to%20a%20circular%20import)%20(/__molt__/stdlib/random.py)
"""Purpose: exercise zipimport prefix handling and error-message shape edges."""

from __future__ import annotations

from pathlib import Path
import tempfile
import zipfile
import zipimport

with tempfile.TemporaryDirectory() as root:
    archive = Path(root) / "pkg.zip"
    with zipfile.ZipFile(archive, "w") as handle:
        handle.writestr("nested/m.py", "X = 7\n")

    importer = zipimport.zipimporter(f"{archive}/nested")
    print(importer.prefix == "nested/")
    print(importer.get_filename("m").endswith("nested/m.py"))
    print(importer.get_data("nested/m.py").strip() == b"X = 7")

    try:
        importer.get_data("m.py")
    except OSError as exc:
        text = str(exc)
        print(isinstance(exc, OSError))
        print(("No such" in text) or ("not found" in text) or ("can't" in text))

    try:
        importer.get_code("missing")
    except zipimport.ZipImportError as exc:
        print("can't find module" in str(exc))

    print(importer.find_spec("missing") is None)

try:
    zipimport.zipimporter("")
except zipimport.ZipImportError as exc:
    print(isinstance(exc, zipimport.ZipImportError))
