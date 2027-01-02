# MOLT_META: include_modules=runpy_compiled_fixture expect_fail=molt expect_fail_reason=open_finding finding=HF-1645 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20_get_module_details%20in%20runpy.py%0AImportError:%20a%20compiled%20program%20has%20no%20code%20object%20for%20module%20'runpy_compiled_fixture'%0A%0AThe%20above%20exception%20was%20the%20direct%20cause%20of%20the%20following%20exception:%0A%0Aat%20_get_module_details%20in%20runpy.py%0AImportError:%20a%20compiled%20program%20has%20no%20code%20object%20for%20module%20'runpy_compiled_fixture'
"""Purpose: run_module alter_sys is transactional on success and exception."""

import runpy
import sys
import types


prior_argv0 = sys.argv[0]
sentinel = types.SimpleNamespace(name="sentinel")
sys.modules["alias.runner"] = sentinel
try:
    ns = runpy.run_module(
        "runpy_compiled_fixture",
        run_name="alias.runner",
        alter_sys=True,
    )
    print(ns["value"])
    print(ns["name_seen"])
    print(ns["sys_modules_seen"])
    print(str(ns["argv0_seen"]).endswith("runpy_compiled_fixture.py"))
    print(sys.modules.get("alias.runner") is sentinel)
    print(sys.argv[0] == prior_argv0)
    print("runpy_compiled_fixture" not in sys.modules)

    try:
        runpy.run_module(
            "runpy_compiled_fixture",
            init_globals={"raise_from_runpy": True},
            run_name="alias.runner",
            alter_sys=True,
        )
    except RuntimeError as exc:
        print(str(exc))
    print(sys.modules.get("alias.runner") is sentinel)
    print(sys.argv[0] == prior_argv0)
finally:
    sys.modules.pop("alias.runner", None)
    sys.modules.pop("runpy_compiled_fixture", None)
