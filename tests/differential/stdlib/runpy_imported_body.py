# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1546 expect_molt_returncode=1 expect_molt_stdout_sha256=57117369813b5df2383cc792fb3bac7fc4ad7ae76604719b11fed222c4587539
"""A private execution of an ordinary import owns its own global bindings."""

import runpy
import runpy_compiled_package.__main__ as public


print(public.name_seen, public.entry)
private = runpy.run_path(public.__file__, run_name="guest")
print(private["name_seen"], private["entry"])
print(public.name_seen, public.entry)
