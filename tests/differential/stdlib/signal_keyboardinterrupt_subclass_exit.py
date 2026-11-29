"""Purpose: an escaping KeyboardInterrupt subclass exits the way the target
version's CPython exits.

CPython 3.12 and 3.13 mark an unhandled keyboard interrupt only when the
escaping exception's type is exactly KeyboardInterrupt (Python/pythonrun.c
`run_eval_code_obj`), so a subclass takes the ordinary uncaught-exception exit
(status 1). CPython 3.14 and later mark any instance
(`_Py_HandleSystemExitAndKeyboardInterrupt`, `PyErr_ExceptionMatches`), so the
process re-delivers SIGINT at exit (Modules/main.c `exit_sigint`, status -2).
"""


class Interrupted(KeyboardInterrupt):
    pass


print("raising", issubclass(Interrupted, KeyboardInterrupt))
raise Interrupted("subclass")
