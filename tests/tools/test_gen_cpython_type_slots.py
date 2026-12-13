from __future__ import annotations

from pathlib import Path

from tools import gen_cpython_type_slots


ROOT = Path(__file__).resolve().parents[2]


def test_type_slot_authority_is_complete_and_generated_header_is_current() -> None:
    generator = gen_cpython_type_slots
    end, floor, slots = generator.load_slots()

    assert end == 0
    assert len(slots) == 81
    assert slots[:4] == (
        ("Py_bf_getbuffer", 1, 88),
        ("Py_bf_releasebuffer", 2, 89),
        ("Py_mp_ass_subscript", 3, 90),
        ("Py_mp_length", 4, 91),
    )
    assert slots[-1] == ("Py_am_send", 81, 81)
    assert generator.OUTPUT.read_text(encoding="utf-8") == generator.render(
        end, floor, slots
    )
    assert (
        generator.RUST.read_text(encoding="utf-8")
        == generator.generated_outputs()[generator.RUST]
    )
    assert generator.OUTPUT == ROOT / "include/molt/shared/_molt_typeslots.generated.h"
    shared_spec = (ROOT / "include/molt/shared/_type_spec_abi.h").read_text(
        encoding="utf-8"
    )
    assert '#include "_molt_typeslots.generated.h"' in shared_spec
    for header, include in (
        (ROOT / "include/molt/Python.h", '#include "shared/_type_spec_abi.h"'),
        (
            ROOT / "runtime/molt-cpython-abi/include/Python.h",
            "#include <_type_spec_abi.h>",
        ),
    ):
        text = header.read_text(encoding="utf-8")
        assert include in text
        assert "typedef struct PyType_Spec" not in text
        assert "#define Py_tp_" not in text
    assert not (
        ROOT / "runtime/molt-cpython-abi/include/_molt_typeslots.generated.h"
    ).exists()
