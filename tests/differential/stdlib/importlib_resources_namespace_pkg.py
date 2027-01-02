# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-1634 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20opcode.py%0AAttributeError:%20module%20'_opcode'%20has%20no%20attribute%20'has_arg'
# MOLT_ENV: PYTHONPATH=src:tests/differential/stdlib MOLT_CAPABILITIES=fs.read,env.read
"""Purpose: differential coverage for importlib resources namespace pkg."""

import importlib.resources as resources

root = resources.files("res_parent.ns_pkg")
print(root.is_dir(), [p.name for p in root.iterdir() if p.name == "data.txt"])
print(root.joinpath("data.txt").read_text())
