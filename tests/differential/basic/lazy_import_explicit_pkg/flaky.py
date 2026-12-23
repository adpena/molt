# MOLT_ENV: PYTHONPATH=src:tests/differential/basic
# MOLT_META: stderr=exception_signature
from lazy_import_explicit_pkg import counter
counter.attempts += 1
print("executed flaky", counter.attempts)
if counter.attempts == 1:
    raise RuntimeError("first execution fails")
value = "flaky ok"
