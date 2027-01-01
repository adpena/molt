# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1408 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20namedtuple%20in%20__init__.py%0ANotImplementedError:%20MOLT_COMPAT_ERROR:%20eval()%20is%20unsupported%20in%20compiled%20Molt%20binaries%3B%20dynamic%20code%20execution%20is%20outside%20the%20verified%20subset.%20The%20build%20compiled%20no%20such%20text%20for%20the%20call%20at%20line%20447%2C%20columns%2014%20to%2035.%20Use%20static%20modules%20or%20pre-generated%20code%20paths%20instead.
"""Purpose: validate runtime-lowered metadata payload parsing (headers + entry points)."""

import importlib.metadata
import pathlib
import sys
import tempfile


with tempfile.TemporaryDirectory() as tmp:
    root = pathlib.Path(tmp)
    site = root / "site"
    site.mkdir()
    dist = site / "demo_payload-9.8.7.dist-info"
    dist.mkdir()
    (dist / "METADATA").write_text(
        "Name: demo-payload\n"
        "Version: 9.8.7\n"
        "Summary: head\n"
        " tail\n"
        "Requires-Python: >=3.12\n"
        "Requires-Dist: dep-one>=1\n"
        "Requires-Dist: dep-two; extra == \"dev\"\n"
        "Provides-Extra: dev\n",
        encoding="utf-8",
    )
    (dist / "entry_points.txt").write_text(
        "[console_scripts]\ndemo-payload-command = demo_payload:main\n[demo.group]\nvalue = demo_payload:value\n",
        encoding="utf-8",
    )

    original = list(sys.path)
    try:
        sys.path.insert(0, str(site))
        dist_obj = importlib.metadata.distribution("demo-payload")
        print("version", importlib.metadata.version("demo_payload"))
        print("name", dist_obj.metadata["Name"])
        print("summary_has_tail", "tail" in (dist_obj.metadata.get("Summary") or ""))
        print("requires_python", dist_obj.metadata.get("Requires-Python"))
        print("requires_all", dist_obj.metadata.get_all("Requires-Dist"))
        print("requires_prop", dist_obj.requires)
        print("extra_all", dist_obj.metadata.get_all("Provides-Extra"))
        entries = importlib.metadata.entry_points()
        print("select", hasattr(entries, "select"))
        eps = entries.select(group="console_scripts", name="demo-payload-command")
        print("console_scripts", len(eps))
        payload_eps = entries.select(group="demo.group")
        print("demo_group", len(payload_eps))
    finally:
        sys.path[:] = original
