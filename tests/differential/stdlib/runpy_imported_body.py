"""A private execution of an ordinary import owns its own global bindings."""

import runpy
import runpy_compiled_package.__main__ as public


print(public.name_seen, public.entry)
private = runpy.run_path(public.__file__, run_name="guest")
print(private["name_seen"], private["entry"])
print(public.name_seen, public.entry)
