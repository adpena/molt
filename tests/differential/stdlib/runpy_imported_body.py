# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1546 expect_molt_returncode=1 expect_molt_stdout_sha256=57117369813b5df2383cc792fb3bac7fc4ad7ae76604719b11fed222c4587539 expect_molt_error=at%20_run_code%20in%20runpy.py%0ANotImplementedError:%20MOLT_COMPAT_ERROR:%20exec()%20is%20unsupported%20in%20compiled%20Molt%20binaries%3B%20dynamic%20code%20execution%20is%20outside%20the%20verified%20subset.%20The%20source%20is%20not%20an%20exact%20str.%20Use%20static%20modules%20or%20pre-generated%20code%20paths%20instead.
"""A private execution of an ordinary import owns its own global bindings."""

import runpy
import runpy_compiled_package.__main__ as public


print(public.name_seen, public.entry)
private = runpy.run_path(public.__file__, run_name="guest")
print(private["name_seen"], private["entry"])
print(public.name_seen, public.entry)
