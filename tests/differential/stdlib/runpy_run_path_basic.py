# MOLT_META: include_modules=runpy_compiled_fixture,runpy_compiled_package.__main__ expect_fail=molt expect_fail_reason=open_finding finding=HF-1546 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20_run_code%20in%20runpy.py%0ANotImplementedError:%20MOLT_COMPAT_ERROR:%20exec()%20is%20unsupported%20in%20compiled%20Molt%20binaries%3B%20dynamic%20code%20execution%20is%20outside%20the%20verified%20subset.%20The%20source%20is%20not%20an%20exact%20str.%20Use%20static%20modules%20or%20pre-generated%20code%20paths%20instead.
"""Purpose: runpy.run_path executes a compiler-admitted source path transactionally."""

import os
import runpy
import sys


path = os.path.join(os.path.dirname(__file__), "runpy_compiled_fixture.py")
prior_argv0 = sys.argv[0]
ns = runpy.run_path(path)
print(ns["value"])
print(ns["name_seen"])
print(ns["file_seen"].endswith("runpy_compiled_fixture.py"))
print(ns["package_seen"])
print(ns["spec_seen"] is None)
print(ns["cached_present"], ns["cached_seen"] is None)
print(ns["loader_seen"] is None)
print(ns["sys_modules_seen"])
print(str(ns["argv0_seen"]).endswith("runpy_compiled_fixture.py"))
print(sys.argv[0] == prior_argv0)
print("<run_path>" not in sys.modules)

custom = runpy.run_path(path, init_globals={"seed": 99}, run_name="pkg.tool")
print(custom["seed_seen"])
print(custom["name_seen"])
print(custom["package_seen"])
print(custom["spec_seen"] is None)
print(custom["sys_modules_seen"])
print(sys.argv[0] == prior_argv0)

package_path = os.path.join(os.path.dirname(__file__), "runpy_compiled_package")
container = runpy.run_path(package_path)
print(container["entry"])
print(container["name_seen"])
print(container["package_seen"])
print(getattr(container["spec_seen"], "name", None))
print(container["sys_modules_seen"])
print(container["argv0_seen"] == package_path)
print(container["path0_seen"] == package_path)
print(sys.argv[0] == prior_argv0)
