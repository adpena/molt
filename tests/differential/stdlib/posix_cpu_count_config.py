# MOLT_ENV: MOLT_CAPABILITIES=os.cpu_count,env.write PYTHON_CPU_COUNT=3
"""PYTHON_CPU_COUNT overrides posix.cpu_count from CPython 3.13 (HF-1357)."""

import posix
import sys

if sys.version_info >= (3, 13):
    posix.putenv("PYTHON_CPU_COUNT", "7")
    print(sys._get_cpu_count_config(), posix.cpu_count())
    print(sys._get_cpu_count_config.__name__, sys._get_cpu_count_config.__module__)
    try:
        sys._get_cpu_count_config(1)
    except TypeError as error:
        print(type(error).__name__)  # HF-842 owns the text
else:
    print(hasattr(sys, "_get_cpu_count_config"), posix.cpu_count() > 0)
