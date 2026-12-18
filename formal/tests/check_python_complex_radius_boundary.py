"""Compare radius observations on the measured GNU/Linux binary64 kernel profile."""

from contextlib import redirect_stdout
import cmath
import ctypes
from hashlib import sha256
from io import StringIO
import json
import math
from pathlib import Path
import platform
import random
import struct
import sys
import tempfile

from conformance_evidence import (
    BinaryWitness, CapturedWitness, compare_rows, read_reply, record_reference_pass, require_equal,
)

OPERATION = "cmath.complex_radius_boundary"
OBSERVATION = "complex.checked-radius-post-conversion"


def word(value):
    return struct.unpack(">Q", struct.pack(">d", value))[0]


def real(value):
    return struct.unpack(">d", struct.pack(">Q", value))[0]


def input_pairs():
    words = (
        0, 1, 0x8000000000000000, 0x8000000000000001, 0x3FF0000000000000,
        0x7FEFFFFFFFFFFFFF, 0xFFEFFFFFFFFFFFFF, 0x7FF0000000000000,
        0xFFF0000000000000, 0x7FF8000000000000, 0xFFF8000000000042,
        0x7FE6A09E667F3BCB,
    )
    yield from ((a, b) for a in words for b in words)
    yield word(3.0), word(4.0)
    yield word(3.0), word(float("nan"))
    rand = random.Random(20261218)
    for _ in range(384):
        yield tuple((rand.randrange(0, 0x7FF) << 52) | rand.getrandbits(52)
                    | (rand.randrange(2) << 63) for _ in range(2))
    center = 0x7FE6A09E667F3BCB
    yield from ((center + a, center + b) for a in range(-12, 13) for b in range(-12, 13))


def host_hypot():
    if sys.platform != "linux" or platform.machine() != "x86_64":
        raise SystemExit("this kernel replay requires the measured GNU/Linux x86-64 profile")
    libm = ctypes.CDLL("libm.so.6")
    libc = ctypes.CDLL("libc.so.6")
    libc.gnu_get_libc_version.restype = ctypes.c_char_p
    if libc.gnu_get_libc_version() != b"2.41":
        raise SystemExit("this kernel replay is scoped to glibc 2.41")
    libm.hypot.argtypes = (ctypes.c_double, ctypes.c_double)
    libm.hypot.restype = ctypes.c_double
    return libm.hypot


def observations():
    hypot = host_hypot()
    for a, b in input_pairs():
        re, im = real(a), real(b)
        z = complex(re, im)
        kern = word(hypot(re, im)) if math.isfinite(re) and math.isfinite(im) else 0
        for consumer in ("abs", "polar"):
            row = {"consumer": consumer, "real": a, "imag": b, "finite_kernel_report": kern}
            try:
                value = abs(z) if consumer == "abs" else cmath.polar(z)[0]
            except OverflowError as exc:
                wanted = ["OverflowError", str(exc)]
            else:
                if math.isnan(value):
                    wanted = ["nan"]
                elif value == math.inf:
                    wanted = ["positive_infinity"]
                elif value == -math.inf:
                    wanted = ["negative_infinity"]
                else:
                    wanted = ["finite", word(value)]
            yield row, wanted


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit("usage: check_python_complex_radius_boundary.py /path/to/python_spec")
    script = Path(__file__).resolve()
    root = script.parents[2]
    model_path = root / "formal/lean/MoltPython/Spec"
    fixture = root / "tests/differential/stdlib/complex_radius_overflow.py"
    captured = CapturedWitness.read(fixture)
    with redirect_stdout(StringIO()) as stdout:
        captured.namespace()
    fixture_hash = sha256(stdout.getvalue().encode()).hexdigest()
    exe = Path(sys.argv[1]).resolve(strict=True)
    require_equal(exe, OPERATION, "public fixture output",
                  "4bb8c239a13fefc46840faf45e71fe2f05cece0137649b6ba07d8e7aae4f2fd0", fixture_hash)
    model, oracle = BinaryWitness.read(exe), BinaryWitness.read(sys.executable)
    rows, expected = map(list, zip(*observations(), strict=True))
    require_equal(exe, OPERATION, "row count", 2310, len(rows))
    basic = {"consumer": "abs", "real": 1, "imag": 1, "finite_kernel_report": 1}
    malformed = [
        {**basic, "consumer": "unknown"},
        {**basic, "imag": 1 << 64},
        {**basic, "imag": 0x7FF0000000000001},
        {**basic, "real": 0, "imag": 0},
        *({**basic, "finite_kernel_report": n}
          for n in (0x8000000000000000, 0xFFF0000000000000, 0x7FF8000000000000, 1 << 64)),
        {k: v for k, v in basic.items() if k != "finite_kernel_report"},
    ]
    with tempfile.TemporaryDirectory(prefix="molt-complex-radius-") as directory:
        request = Path(directory) / "request.json"

        def run(batch):
            request.write_text(json.dumps({"version": 1, "operation": OPERATION, "inputs": batch}),
                               encoding="utf-8")
            return model.run([request], capture_output=True, text=True, timeout=30)

        actual = []
        for off in range(0, len(rows), 256):
            batch = rows[off:off + 256]
            actual.extend(read_reply(exe, OPERATION, run(batch), len(batch)))
        compare_rows(exe, OPERATION, rows, expected, actual)
        for bad in malformed:
            reject = run([bad])
            require_equal(exe, OPERATION, bad, 2, reject.returncode, kind="protocol_error")
            require_equal(exe, OPERATION, bad, "", reject.stdout, kind="protocol_output")
    record_reference_pass(exe, OPERATION, rows, expected, actual,
                          [script, script.with_name("conformance_evidence.py"), fixture,
                           model_path / "Main.lean", model_path / "ComplexRadius.lean",
                           model_path / "FloatSignClass.lean", model_path / "FloatFmod.lean"],
                          executed_fixture=fixture, executed_fixture_sha256=captured.digest,
                          fixture_observation_id=OBSERVATION, validated_sources=(captured,),
                          executable_witnesses=(model, oracle))
    print(f"{len(rows)} complex radius observations matched CPython {sys.version.split()[0]}; "
          f"{len(malformed)} invalid requests rejected")


if __name__ == "__main__":
    main()
