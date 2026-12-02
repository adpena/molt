"""An import body failure removes only the failed module's cache entry."""
import json
import sys

import import_redirect_support as package
from import_redirect_support import control


def observe(preloaded, retry):
    key = "import_redirect_support.flaky_rollback"
    dependency = "import_redirect_support.counter"
    ambient = LookupError("ambient")
    control.failure = ValueError("body did not finish")
    control.fail_next = True
    if preloaded:
        import import_redirect_support.counter as warm

        warm.bump()
    trace = [["initially-cold", key not in sys.modules, dependency not in sys.modules]]
    try:
        raise ambient
    except LookupError:
        try:
            import import_redirect_support.flaky_rollback as attempt
        except ValueError as error:
            trace.append(["failure", error is control.failure, error.__context__ is ambient,
                          key not in sys.modules, not hasattr(package, "flaky_rollback")])
        trace.append(["survives", sys.modules[dependency] is control.side_effect,
                      package.counter is control.side_effect, control.side_effect.counter])
        trace.append(["ambient", sys.exception() is ambient])
    if not retry:
        return trace

    import import_redirect_support.flaky_rollback as attempt

    trace.append(["retry", attempt is sys.modules[key], attempt is package.flaky_rollback,
                  attempt is not control.failed_module, attempt.token is not control.failed_module.token,
                  attempt.counter is control.side_effect, attempt.counter.counter])
    import import_redirect_support.flaky_rollback as again

    trace.append(["cache-hit", again is attempt, again.counter.counter])
    return trace


if __name__ == "__main__":
    print(json.dumps(observe("preloaded" in sys.argv, "stop" not in sys.argv)))
