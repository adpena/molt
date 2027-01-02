"""Purpose: differential coverage for exec with explicit locals mapping."""
# MOLT_META: verified_subset_scope=dynamic_execution_policy expect_fail=molt expect_fail_reason=too_dynamic_policy expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20main%20in%20exec_locals_mapping.py%0ANotImplementedError:%20MOLT_COMPAT_ERROR:%20exec()%20is%20unsupported%20in%20compiled%20Molt%20binaries%3B%20dynamic%20code%20execution%20is%20outside%20the%20verified%20subset.%20The%20call%20has%20locals%20of%20its%20own.%20Use%20static%20modules%20or%20pre-generated%20code%20paths%20instead.


def main():
    globals_ns = {"x": 1}
    locals_ns = {}
    exec("y = x + 2", globals_ns, locals_ns)
    print("globals", globals_ns.get("y"))
    print("locals", locals_ns.get("y"))


if __name__ == "__main__":
    main()
