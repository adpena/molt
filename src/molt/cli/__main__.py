"""The ``molt`` compiler process: ``python -m molt.cli``, which the native
launcher runs in an environment (``-P -m molt.cli``) and the bundle bootstrap
runs through ``runpy``."""

import sys

from molt.host_python import unsupported_frontend_python

# Name an unsupported interpreter before an unrelated import fails (HF-759).
_UNSUPPORTED = unsupported_frontend_python()
if _UNSUPPORTED is not None:
    print(f"molt: error: {_UNSUPPORTED}", file=sys.stderr)
    raise SystemExit(2)

from molt import build_record_handoff  # noqa: E402
from molt.cli.env_overrides import take_launcher_handoff  # noqa: E402

# The preflight above cannot start a child. Consume launcher transport before
# importing the compiler or starting any child (HF-250, invariant I7).
build_record_handoff.accept(*take_launcher_handoff())

from typing import NoReturn  # noqa: E402

from molt import compiler_process  # noqa: E402


def run() -> NoReturn:
    """Run one command in a compiler process, then end that process."""
    compiler_process.configure()
    try:
        from molt.cli.entrypoint import main

        code: object = main()
    except SystemExit as exc:
        code = exc.code
    compiler_process.exit_process(code)


if __name__ == "__main__":
    run()
