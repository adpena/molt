"""Purpose: differential coverage for exec/eval/compile capability errors."""
# MOLT_META: verified_subset_scope=dynamic_execution_policy expect_fail=molt expect_fail_reason=too_dynamic_policy expect_molt_returncode=0 expect_molt_stdout_sha256=0a484e8c271a914fbb786036d0c8769cd23443064e0ca52b6f9f7110a0a18105 expect_molt_error=none


def show(label: str, thunk) -> None:
    try:
        result = thunk()
        print(label, "ok", result)
    except Exception as exc:
        print(label, type(exc).__name__, exc)


show("eval", lambda: eval("1 + 2"))
show("exec", lambda: exec("x = 5"))
show("compile-eval", lambda: compile("1+1", "<string>", "eval"))
show("compile-exec", lambda: compile("x = 1", "<string>", "exec"))
