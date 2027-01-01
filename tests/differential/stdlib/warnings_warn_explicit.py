"""Purpose: differential coverage for warnings warn explicit."""

import warnings


with warnings.catch_warnings(record=True) as rec:
    warnings.warn_explicit("hi", UserWarning, "file.py", 10)
    print(len(rec))
    print(rec[0].filename, rec[0].lineno)
    warnings.warn_explicit("named", UserWarning, "file.py", 10, "package.module")
    warnings.warn("frame", UserWarning)
    # Only the record of 3.15 has the module, and only one that is known.
    print([getattr(record, "module", "no attribute") for record in rec])
