"""Support: retain a successful side-effect import when this module fails."""
import sys

from import_redirect_support import control, counter

token = object()
counter.bump()
if control.fail_next:
    control.fail_next = False
    control.failed_module = sys.modules[__name__]
    control.side_effect = counter
    raise control.failure
