"""Independent arithmetic and failure controls for native ABI workload evidence."""

import pytest

from tools.benchmark_native_abi import Boundary, _require_output


@pytest.mark.parametrize(
    ("boundary", "results"),
    [
        (
            Boundary.CTYPES_CALL,
            {0: 0, 17: 2057, 65536: 2147450880, 1_000_000: 32729276320},
        ),
        (Boundary.C_API, {0: 0, 17: 2057, 65536: 2147450880, 1_000_000: 32729276320}),
        (
            Boundary.C_CALLBACK,
            {0: 0, 17: -7239671, 65536: 688128, 1_000_000: -5344518240},
        ),
        (
            Boundary.C_EMBEDDING,
            {0: 0, 17: 36028797018963960, 65536: 32768, 1_000_000: 500000},
        ),
    ],
)
def test_expected_output_matches_native_c_and_cpython_observations(
    boundary: Boundary, results: dict[int, int]
) -> None:
    for n, result in results.items():
        assert boundary.expected_output(n) == f"{result}\n"


@pytest.mark.parametrize(
    ("label", "actual", "expected"),
    [
        ("zero-returning stub", "0\n", Boundary.C_API.expected_output(17)),
        ("wrong-sign callback", "7239671\n", Boundary.C_CALLBACK.expected_output(17)),
        ("swallowed exception", "accepted\n", "rejected\n"),
    ],
)
def test_qualification_rejects_wrong_boundary_results(
    label: str, actual: str, expected: str
) -> None:
    with pytest.raises(RuntimeError, match=label):
        _require_output(label, actual, expected)
