# MOLT_META: expect_fail=molt expect_fail_reason=open_finding finding=HF-383 expect_molt_returncode=1 expect_molt_stdout_sha256=e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855 expect_molt_error=at%20<module>%20in%20opcode.py%0AAttributeError:%20module%20'_opcode'%20has%20no%20attribute%20'has_arg'
"""Purpose: differential coverage for importlib.resources read_* errors."""

from importlib import resources


def main():
    try:
        resources.read_text("importlib", "missing.txt")
        print("read_text", "missed")
    except Exception as exc:
        print("read_text", type(exc).__name__)

    try:
        resources.read_binary("importlib", "missing.bin")
        print("read_binary", "missed")
    except Exception as exc:
        print("read_binary", type(exc).__name__)


if __name__ == "__main__":
    main()
