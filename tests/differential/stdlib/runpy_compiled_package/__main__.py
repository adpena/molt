"""Compiler-admitted package entry point for runpy differentials."""

import sys


entry = 42
name_seen = __name__
package_seen = __package__
spec_seen = __spec__
argv0_seen = sys.argv[0]
# run_path inserts its container. Direct execution has no container.
path0_seen = sys.path[0] if sys.path else None
sys_modules_seen = __name__ in sys.modules
