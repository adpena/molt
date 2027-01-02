"""A noncanonical class builder is excluded by the static class model."""
# MOLT_META: verified_subset_scope=dynamic_execution_policy expect_fail=molt expect_fail_reason=too_dynamic_policy expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20class_replaced_build_class.py%0ATypeError:%20Molt's%20static%20class%20model%20requires%20the%20canonical%20__build_class__%3B%20replacing%20or%20directly%20calling%20the%20class%20builder%20would%20invalidate%20compiled%20class%20layouts%20and%20method%20resolution

import builtins


def replacement(*args, **kwargs):
    return 17


builtins.__build_class__ = replacement


class C:
    pass


print("class statement completed")
