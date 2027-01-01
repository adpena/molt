"""Purpose: differential coverage for exec in class body."""
# MOLT_META: verified_subset_scope=dynamic_execution_policy expect_fail=molt expect_fail_reason=too_dynamic_policy expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20Demo%20in%20exec_class_scope.py%0ANotImplementedError:%20MOLT_COMPAT_ERROR:%20exec()%20is%20unsupported%20in%20compiled%20Molt%20binaries%3B%20dynamic%20code%20execution%20is%20outside%20the%20verified%20subset.%20The%20globals%20belong%20to%20a%20module.%20Use%20static%20modules%20or%20pre-generated%20code%20paths%20instead.


class Demo:
    exec("x = 1")
    exec("y = x + 1")


if __name__ == "__main__":
    print("attrs", Demo.x, Demo.y)
