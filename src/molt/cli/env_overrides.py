"""The CLI's one sanctioned writer of the process environment.

A value the CLI resolves (a flag, a configuration entry, a backend choice)
never travels through ``os.environ``: it flows as a typed parameter, and a child
process receives it in an environment mapping built for that child.

This helper serves a narrower case. An in-process stand-in for a separate
``molt build`` process must see that process's complete ambient environment,
because a build reads its ambient inputs (module roots, capability and cache
settings, and hundreds more) from ``os.environ``. Two callers do this: the batch
build server, which applies each request's client-supplied environment, and a
wrapper build, which predicts its child's module graph under the child's own
mapping. Each overlay covers one serial operation and is restored afterwards. It
is process-global and not safe while another thread builds. Removing it needs
an explicit environment parameter through every ambient reader of a build.
The process entrypoint also consumes its private launcher handoff here before
starting a child. That value is transport, not a resolved CLI parameter; it is
never restored.
``tests/cli/test_cli_environment_custody.py`` keeps every other CLI write out.
"""

from __future__ import annotations

from collections.abc import Generator, Mapping
from contextlib import contextmanager
import os
import tempfile


@contextmanager
def temporary_env_overrides(overrides: Mapping[str, str]) -> Generator[None]:
    previous_tempdir = tempfile.tempdir
    previous = {name: os.environ.get(name) for name in overrides}
    try:
        for name, value in overrides.items():
            os.environ[name] = value
        # tempfile caches its first lookup across requests. A guest directory
        # dies with that request, even when the compiler stays alive.
        if any(name in overrides for name in ("TMPDIR", "TEMP", "TMP")):
            tempfile.tempdir = None
        yield
    finally:
        tempfile.tempdir = previous_tempdir
        for name, old_value in previous.items():
            if old_value is None:
                os.environ.pop(name, None)
            else:
                os.environ[name] = old_value


def take_launcher_handoff() -> tuple[str | None, str | None, str | None]:
    """Consume process-entry transport before any compiler child can inherit it."""
    from molt.build_record_handoff import (
        HANDOFF_VARIABLE,
        NATIVE_RUN_CHANNEL_VARIABLE,
        PUBLICATION_VARIABLE,
    )

    handoff, publication, channel = (
        os.environ.pop(name, None)
        for name in (
            HANDOFF_VARIABLE,
            PUBLICATION_VARIABLE,
            NATIVE_RUN_CHANNEL_VARIABLE,
        )
    )
    return handoff, publication, channel
