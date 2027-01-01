"""A second module whose warnings carry their own location and registry."""

import os
import warnings


def warn_here():
    warnings.warn("support level one", UserWarning)


def warn_caller():
    warnings.warn("support level two", UserWarning, stacklevel=2)


def deprecated_here():
    warnings.warn("support deprecated", DeprecationWarning)


def deprecated_caller():
    warnings.warn("caller deprecated", DeprecationWarning, stacklevel=2)


def warn_skipping(prefixes, stacklevel=1):
    warnings.warn("skipping", stacklevel=stacklevel, skip_file_prefixes=prefixes)


def warn_nested(prefixes):
    warn_skipping(prefixes)


def warn_outside():
    # The library names its own directory, as zipfile does.
    warn_nested((os.path.dirname(__file__),))
