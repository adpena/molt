# MOLT_META: include_modules=runpy_compiled_fixture,runpy_compiled_namespace.__main__,runpy_compiled_package.__main__,runpy_compiled_package_no_main expect_fail=molt expect_fail_reason=open_finding finding=HF-1645 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20_get_module_details%20in%20runpy.py%0AImportError:%20a%20compiled%20program%20has%20no%20code%20object%20for%20module%20'runpy_compiled_fixture'%0A%0AThe%20above%20exception%20was%20the%20direct%20cause%20of%20the%20following%20exception:%0A%0Aat%20_get_module_details%20in%20runpy.py%0AImportError:%20a%20compiled%20program%20has%20no%20code%20object%20for%20module%20'runpy_compiled_fixture'
"""Purpose: runpy.run_module executes compiler-admitted modules and package mains."""

import runpy
import sys


ns = runpy.run_module("runpy_compiled_fixture")
print(ns["value"])
print(ns["name_seen"])
print(ns["package_seen"])
print(getattr(ns["spec_seen"], "name", None))
print(ns["loader_seen"] is not None)
print(ns["loader_seen"] is getattr(ns["spec_seen"], "loader", None))
print(ns["cached_present"], ns["cached_seen"] == getattr(ns["spec_seen"], "cached", None))

alias = runpy.run_module(
    "runpy_compiled_fixture",
    run_name="alias.runner",
    init_globals={"seed": 9, "__cached__": "caller-owned"},
)
print(alias["seed_seen"])
print(alias["cached_present"], alias["cached_seen"] == "caller-owned")
print(alias["name_seen"])
print(alias["package_seen"])
print(getattr(alias["spec_seen"], "name", None))

package = runpy.run_module("runpy_compiled_package")
print(package["entry"])
print(package["name_seen"])
print(package["package_seen"])
print(getattr(package["spec_seen"], "name", None))

namespace = runpy.run_module("runpy_compiled_namespace")
print(namespace["entry"])
print(namespace["name_seen"])
print(namespace["package_seen"])
print(getattr(namespace["spec_seen"], "name", None))
print("runpy_compiled_fixture" in sys.modules)

try:
    runpy.run_module("runpy_compiled_package_no_main")
except ImportError as exc:
    print("cannot be directly executed" in str(exc))
