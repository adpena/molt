"""Purpose: differential coverage for eval locals/globals scope."""
# MOLT_META: verified_subset_scope=dynamic_execution_policy expect_fail=molt expect_fail_reason=too_dynamic_policy expect_molt_returncode=1 expect_molt_stdout_sha256=b98c2d3a48f52a424350ca81763aeab3beaa71725abbdb948475c2369286b55b expect_molt_error=at%20main%20in%20eval_locals_scope.py%0ANotImplementedError:%20MOLT_COMPAT_ERROR:%20eval()%20is%20unsupported%20in%20compiled%20Molt%20binaries%3B%20dynamic%20code%20execution%20is%20outside%20the%20verified%20subset.%20The%20call%20has%20locals%20of%20its%20own.%20Use%20static%20modules%20or%20pre-generated%20code%20paths%20instead.


def main():
    ns = {"x": 5}
    print("eval", eval("x + 1", ns))

    locals_ns = {"x": 3}
    globals_ns = {"x": 10}
    print("locals", eval("x + 2", globals_ns, locals_ns))


if __name__ == "__main__":
    main()
