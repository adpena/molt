# MOLT_META: verified_subset_scope=dynamic_execution_policy expect_fail=molt expect_fail_reason=too_dynamic_policy expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20code_replace_execution_policy.py%0ATypeError:%20code.replace()%20cannot%20change%20co_stacksize:%20compiled%20code%20has%20no%20CPython%20bytecode%20or%20interpreter%20frame%3B%20dynamic%20execution%20is%20unsupported%20(spec%200216)
"""Changing CPython frame layout requires interpreter execution (spec 0216)."""

def sample():
    return 1

# CPython accepts a larger interpreter stack; Molt must refuse before cloning.
changed = sample.__code__.replace(co_stacksize=sample.__code__.co_stacksize + 1)
print(changed.co_stacksize)
