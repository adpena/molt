"""Purpose: differential coverage for multiprocessing start-method selection."""

import multiprocessing as mp


def main():
    methods = mp.get_all_start_methods()
    # Compare the supported common operation. No test covers Molt's refusal of
    # fork and forkserver (HF-1540).
    print("spawn available", "spawn" in methods)
    ctx = mp.get_context("spawn")
    print("ctx", ctx.get_start_method())
    default = mp.get_start_method(allow_none=True)
    print("default", default)
    mp.set_start_method("spawn")
    print("selected", mp.get_start_method())


if __name__ == "__main__":
    main()
