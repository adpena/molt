"""Bind named, projected observations from real differential fixtures to Lean."""

import ast
import json
from pathlib import Path
import struct
import sys
import tempfile
import tomllib

from check_python_expr_spec import expression_evidence_sources, flow_expression, literal
from conformance_evidence import (
    BinaryWitness,
    CapturedWitness,
    compare_rows,
    read_reply,
    record_reference_pass,
)

HERE = Path(__file__).resolve()
ROOT = HERE.parents[2]
INDEX = HERE.parents[1] / "python_spec_observations.toml"
SPECS = HERE.parents[1] / "lean/MoltPython/Spec"
BOOL = "expression.bool_flow"
TRANSLATE = "str.translate_custody"
PARTITION = "str.partition_custody"
AFFIX = "bytes.affix_buffer_admission"
DICT_MISSING = "dict.missing"


class FixtureReplay:
    """One invocation's exact fixtures, with declaration and digest checked each time."""

    def __init__(self, index, oracle):
        self._oracle = oracle
        self._entries = tomllib.loads(index.source.decode())["fixtures"]
        self._outputs: dict[CapturedWitness, tuple[str, ...]] = {}

    def output(self, path, operation, observation_id):
        entries = [entry for entry in self._entries if entry["path"] == path]
        if (
            len(entries) != 1
            or sum(
                row["id"] == observation_id
                and row.get("reference_operation") == operation
                and row.get("reference_projection") is True
                for row in entries[0]["observations"]
            )
            != 1
        ):
            raise RuntimeError(f"missing uniquely declared fixture observation: {path}")
        captured = CapturedWitness.read(ROOT / path)
        if captured.digest != entries[0]["sha256"]:
            raise RuntimeError(
                f"fixture bytes changed, requalify the projection: {path}"
            )
        if captured not in self._outputs:
            self._outputs[captured] = execute_fixture(captured, self._oracle)
        return captured, self._outputs[captured]


def execute_fixture(captured, oracle):
    run = oracle.run(
        ["-I", "-"],
        input=captured.source,
        capture_output=True,
        timeout=20,
        check=True,
    )
    if run.stderr:
        raise RuntimeError(f"unexpected CPython fixture stderr: {captured.path}")
    return tuple(run.stdout.decode().splitlines())


def unique_suffix(lines, prefix):
    matches = [line[len(prefix) :] for line in lines if line.startswith(prefix)]
    if len(matches) != 1:
        raise RuntimeError(f"missing or duplicated fixture observation: {prefix!r}")
    return matches[0]


def boolean_projection(replay):
    key = "boolean.flow-demand-and-truth-callback-projection"
    fixture, lines = replay.output(
        "tests/differential/basic/condition_flow_truth_custody.py", BOOL, key
    )
    configurations = (
        ("and-value", "value", ("and", 0, 1, 2), [[False, True], [True], [True]]),
        ("or-value", "value", ("or", 0, 1, 2), [[True, False], [False], [False]]),
        ("and-condition", "condition", ("and", 0, 1, 2), [[False], [True], [True]]),
        ("or-condition", "condition", ("or", 0, 1, 2), [[True], [False], [False]]),
        (
            "nested-value",
            "value",
            ("or", ("and", 0, 1), 2),
            [[False, True], [True], [True]],
        ),
        (
            "nested-condition",
            "condition",
            ("or", ("and", 0, 1), 2),
            [[False, True], [True], [True]],
        ),
        (
            "opposite-nested-value",
            "value",
            ("and", ("or", 0, 1), 2),
            [[True, False], [True], [True]],
        ),
    )
    inputs, expected, names = [], [], []
    for name, mode, tree, scripts in configurations:
        names.append(name)
        inputs.append(
            dict(
                tree=flow_expression(tree)[0],
                python_minor=sys.version_info.minor,
                mode=mode,
                operands=[
                    dict(label=label, value=literal(i), truth_script=scripts[i])
                    for i, label in enumerate("abc")
                ],
            )
        )
        result, events = unique_suffix(lines, name + " ").split(" ", 1)
        if result not in (("True", "False") if mode == "condition" else tuple("abc")):
            raise RuntimeError(f"invalid result in fixture observation: {name}")
        calls = ast.literal_eval(events)
        if type(calls) is not list or any(
            type(label) is not str or label not in "abc" or len(label) != 1
            for label in calls
        ):
            raise RuntimeError(f"invalid Boolean callback trace: {name}")
        expected.append(
            {
                "result": result == "True" if mode == "condition" else result,
                "truth_calls": calls,
            }
        )

    def project(row, request):
        outcome, effects = row["outcome"], row["effects"]
        if type(effects) is not list or any(type(item) is not str for item in effects):
            raise RuntimeError("model Boolean effects must be a string list")
        field = "return" if request["mode"] == "condition" else "selected"
        return {
            "result": outcome[field],
            "truth_calls": [
                item.removeprefix("truth:")
                for item in effects
                if item.startswith("truth:")
            ],
        }

    return (
        fixture,
        BOOL,
        key,
        "ExpressionProtocol.lean",
        names,
        inputs,
        expected,
        project,
    )


def translation_projection(replay):
    key = "str.translate-missing-key-output-projection"
    fixture, lines = replay.output(
        "tests/differential/basic/exception_control_flow.py", TRANSLATE, key
    )
    result = unique_suffix(lines, "translation-lookup ")
    inputs = [dict(text=list(map(ord, "abc")), scripts=[])]
    yield (
        fixture,
        TRANSLATE,
        key,
        "StringTranslate.lean",
        ["translation-lookup"],
        inputs,
        [{"text": list(map(ord, result))}],
        lambda row, _: row["result"],
    )

    key = "str.translate-simple-table-output-projection"
    fixture, lines = replay.output(
        "tests/differential/basic/parity_strings.py", TRANSLATE, key
    )
    # This section contains the result of the translate call, not the maketrans table.
    starts = [
        i for i, line in enumerate(lines) if line == "=== Maketrans / translate ==="
    ]
    if len(starts) != 1 or lines[starts[0] + 2 : starts[0] + 3] != (
        "=== Multiplication edge cases ===",
    ):
        raise RuntimeError("unexpected translate fixture output shape")
    result = lines[starts[0] + 1]
    inputs = [
        dict(
            text=list(map(ord, "hello world")),
            scripts=[
                dict(key=ord(c), replies=[dict(kind="code", value=ord(mapped))])
                for c, mapped in zip("aeiou", "12345", strict=True)
            ],
        )
    ]
    yield (
        fixture,
        TRANSLATE,
        key,
        "StringTranslate.lean",
        ["maketrans-translate-result"],
        inputs,
        [{"text": list(map(ord, result))}],
        lambda row, _: row["result"],
    )


def partition_projection(replay):
    key = "str.partition-selected-value-projection"
    fixture, lines = replay.output(
        "tests/differential/basic/parity_strings.py", PARTITION, key
    )
    markers = [i for i, line in enumerate(lines) if line == "=== Partition ==="]
    if len(markers) != 1 or lines[markers[0] + 5 : markers[0] + 6] != (
        "=== Maketrans / translate ===",
    ):
        raise RuntimeError("unexpected partition fixture output shape")
    names, inputs, expected = [], [], []
    for index, (source, op) in enumerate(
        (source, op)
        for source in ("hello-world-foo", "hello")
        for op in ("partition", "rpartition")
    ):
        names.append(("found" if index < 2 else "missing") + "-" + op)
        inputs.append(
            dict(
                source=list(map(ord, source)),
                separator_kind="str",
                separator=[ord("-")],
                op=op,
                receiver_subclass=False,
                separator_subclass=False,
            )
        )
        value = ast.literal_eval(lines[markers[0] + 1 + index])
        if (
            type(value) is not tuple
            or len(value) != 3
            or any(type(piece) is not str for piece in value)
        ):
            raise RuntimeError("expected a printed partition triplet")
        expected.append({"values": [list(map(ord, part)) for part in value]})
    return (
        fixture,
        PARTITION,
        key,
        "StringPartition.lean",
        names,
        inputs,
        expected,
        lambda row, _: {"values": row["values"]},
    )


def affix_buffer_projection(replay):
    key = "bytes.affix-simple-buffer-projection"
    fixture, lines = replay.output(
        "tests/differential/basic/bytes_ranges.py", AFFIX, key
    )
    selected = [
        line
        for line in lines
        if line.startswith(
            (
                "byte-argument-protocol removeprefix ",
                "byte-argument-protocol removesuffix ",
            )
        )
    ]
    if len(selected) != 4:
        raise RuntimeError("expected four binary affix fixture rows")
    names, inputs, expected = [], [], []
    for line, (receiver, edge) in zip(
        selected,
        ((r, e) for r in ("bytes", "bytearray") for e in ("prefix", "suffix")),
        strict=True,
    ):
        marker = f"byte-argument-protocol remove{edge} "
        if not line.startswith(marker):
            raise RuntimeError("changed affix observation order")
        payload, trace = line[len(marker) :].split(" [", 1)
        if receiver == "bytearray":
            if not payload.startswith("bytearray(") or not payload.endswith(")"):
                raise RuntimeError("expected bytearray")
            payload = payload[len("bytearray(") : -1]
        value = ast.literal_eval(payload)
        if type(value) is not bytes:
            raise RuntimeError("expected a binary affix result")
        events = [list(event) for event in ast.literal_eval("[" + trace)]
        names.append(f"{receiver}-{edge}")
        inputs.append(
            dict(
                receiver=receiver,
                edge=edge,
                hay=list(b"babb"),
                affix=list(b"b"),
                source="hook-view",
            )
        )
        expected.append({"events": events, "type": receiver, "payload": list(value)})
    return (
        fixture,
        AFFIX,
        key,
        "BinaryAffix.lean",
        names,
        inputs,
        expected,
        lambda row, _: {
            "events": row[0],
            "type": row[1]["type"],
            "payload": row[1]["payload"],
        },
    )


def dict_missing_projection(replay):
    key = "dict.inherited-missing-selected-dispatch"
    fixture, lines = replay.output(
        "tests/differential/basic/dict_subclass_missing_live.py", DICT_MISSING, key
    )
    cases = (
        ("after-hit", "getitem", "descriptor-attribute-error", []),
        (
            "get-bypass",
            "get",
            "descriptor-attribute-error",
            ["query hash", "resident equality"],
        ),
        (
            "after-equality",
            "getitem",
            "descriptor-attribute-error",
            ["query hash", "resident equality"],
        ),
        ("after-deletion", "getitem", "absent", ["deleting hash"]),
    )
    labels = [
        line.split(" ", 2)[1] for line in lines if line.startswith("live-missing ")
    ]
    if labels != [name for name, *_ in cases]:
        raise RuntimeError("missing, duplicated, or reordered dictionary observation")
    names, inputs, expected = [], [], []
    for name, op, hook, key_events in cases:
        observed = ast.literal_eval(unique_suffix(lines, f"live-missing {name} "))
        if not isinstance(observed, tuple) or len(observed) not in (3, 4):
            raise RuntimeError("invalid dictionary observation")
        trace, outcome, *result = observed
        if not isinstance(trace, list) or trace[: len(key_events)] != key_events:
            raise RuntimeError("changed key callback prefix")
        if (
            name == "after-deletion"
            and (outcome, result) != ("error", ["KeyError"])
            or name == "get-bypass"
            and (outcome, result) != ("return", ["fallback"])
            or name in ("after-hit", "after-equality")
            and (outcome, result) != ("error", ["AttributeError", True])
        ):
            raise RuntimeError("changed dictionary outcome")
        names.append(name)
        inputs.append(dict(operation=op, hook=hook, present=False))
        expected.append(
            {"trace": trace[len(key_events) :], "outcome": [outcome, *result]}
        )

    def project(row, req):
        trace, result, _entries = row
        # The old key object is asserted by the executable fixture, not modeled here.
        outcome = result[:2] if req["hook"] == "absent" else result
        return {"trace": trace, "outcome": outcome}

    return (
        fixture,
        DICT_MISSING,
        key,
        "DictKeyIdentity.lean",
        names,
        inputs,
        expected,
        project,
    )


def tuple_slice_projection(replay):
    op, key = "tuple.slice_identity", "tuple.slice-receiver-and-callback-order"
    fixture, lines = replay.output(
        "tests/differential/basic/tuple_slice_empty_identity.py", op, key
    )
    selected = (
        ("empty-reverse", True, 0, None, None, -1, "none"),
        ("empty-stride", True, 0, -100, 100, 2, "none"),
        ("subclass-empty", False, 0, 0, 3, -1, "none"),
        ("exact-nonempty", True, 3, -100, 100, 1, "none"),
        ("subclass-full", False, 3, -100, 100, 1, "none"),
        ("nonempty-to-empty", True, 3, 0, 0, 1, "none"),
        ("empty-zero-step", True, 0, 0, 3, 0, "none"),
        ("empty-index-error", True, 0, 0, 3, -1, "start"),
    )
    if tuple(line.split(" ", 2)[0:2] for line in lines) != tuple(
        ["tuple-slice", case[0]] for case in selected
    ):
        raise RuntimeError("tuple slice observation coverage or order changed")
    names, inputs, expected = [], [], []
    for label, exact, size, start, stop, step, fault in selected:
        names.append(label)
        inputs.append(
            dict(
                exact=exact,
                size=size,
                start=start,
                stop=stop,
                step=step,
                wrapped=True,
                fault=fault,
            )
        )
        trace, state = ast.literal_eval(unique_suffix(lines, f"tuple-slice {label} "))
        expected.append({"trace": trace, "result": state})

    def project(row, _):
        trace, result = row
        return {"trace": trace, "result": result}

    return fixture, op, key, "SequenceMatch.lean", names, inputs, expected, project


def surrogatepass_projection(replay):
    op, key = "text.surrogatepass_encoding", "unicode.surrogatepass-linked-byte-stream"
    fixture, lines = replay.output(
        "tests/differential/basic/unicode_surrogate_handling.py", op, key
    )
    mixed = [65, 233, 29483, 55357, 56832, 128512, 0, 55296, 57343]
    names, inputs, expected = [], [], []

    def observe(label, points, observed):
        if type(observed) is not bytes:
            raise RuntimeError("surrogate-pass fixture did not return bytes")
        names.append(label)
        inputs.append({"points": points})
        expected.append({"bytes": list(observed)})

    if lines[:1] != ("UnicodeEncodeError",):
        raise RuntimeError("strict lone-surrogate control changed")
    observe("lone-surrogate", [55296], ast.literal_eval(lines[1]))
    for i in (0, 1, 3, 4, -1):
        label = f"short index {i}"
        literal_text, ordinal_text = unique_suffix(lines, label + " ").rsplit(" ", 1)
        if int(ordinal_text) != mixed[i]:
            raise RuntimeError("fixture code point disagrees with selected ordinal")
        observe(label, [mixed[i]], ast.literal_eval(literal_text))
    for label, points in (
        ("short slice None None 1", mixed),
        ("short slice None None -1", mixed[::-1]),
        ("short slice None None 2", mixed[::2]),
        ("empty slice None None 1", []),
    ):
        length, checksum, first, last = ast.literal_eval(
            unique_suffix(lines, label + " ")
        )
        expected_checksum = 0
        for cp in points:
            expected_checksum = (expected_checksum * 131 + cp) % 1000000007
        if (
            type(length) is not int
            or length != len(points)
            or type(checksum) is not int
            or checksum != expected_checksum
        ):
            raise RuntimeError(
                "fixture slice controls disagree with selected code points"
            )
        observe(label + " first", points[:6], first)
        observe(label + " last", points[-6:], last)
    return (
        fixture,
        op,
        key,
        "SurrogatePassWords.lean",
        names,
        inputs,
        expected,
        lambda row, _: {"bytes": row},
    )


def slice_materialization_projection(replay):
    op = "sequence.fast_materialization_failures"
    key = "list.slice-materialization-error-custody"
    fixture, lines = replay.output(
        "tests/differential/basic/list_slice_materialization_failures.py", op, key
    )
    selected = (
        ("syntax", "first", "type", True),
        ("syntax", "first", "lookup", True),
        ("syntax", "second", "type", True),
        ("syntax", "hint", "type", False),
        ("syntax", "hint", "lookup", True),
        ("syntax", "next", "type", False),
        ("strided", "first", "type", True),
        ("strided", "hint", "type", True),
        ("strided", "next", "lookup", True),
    )
    names = [
        f"slice-failure {api} {stage} {error} {ambient}"
        for api, stage, error, ambient in selected
    ]
    if len(lines) != len(names) or any(
        not line.startswith(name + " ") for name, line in zip(names, lines, strict=True)
    ):
        raise RuntimeError("list-slice fixture changed projected row coverage or order")
    inputs = [
        dict(api=api, stage=stage, error=error, ambient=ambient)
        for api, stage, error, ambient in selected
    ]

    def project(row, _):
        events, typ, message, same, cause, ambient, replaced, suppress, target = row
        return {
            "events": events,
            "exception": typ,
            "message": message,
            "same": same,
            "explicit_cause": cause,
            "ambient_context": ambient,
            "original_context": replaced,
            "suppress_context": suppress,
            "target": target,
        }

    expected = [
        project(ast.literal_eval(unique_suffix(lines, name + " ")), None)
        for name in names
    ]
    return fixture, op, key, "SequenceMatch.lean", names, inputs, expected, project


def ordinal_projection(replay):
    op = "builtin.character_protocol"
    key = "builtin.chr-ord-values-and-exception-classes"
    fixture, lines = replay.output(
        "tests/differential/basic/builtin_chr_ord.py", op, key
    )
    # The digest pins the order and the caught exception clauses in the
    # original fixture. It does not expose callback traces or error identity.
    successful = (
        ("chr-ascii", {"op": "chr", "kind": "int", "value": 65}, "char"),
        ("chr-zero", {"op": "chr", "kind": "int", "value": 0}, "literal"),
        ("chr-maximum", {"op": "chr", "kind": "int", "value": 0x10FFFF}, "literal"),
        ("chr-index", {"op": "chr", "kind": "index", "value": 66}, "char"),
        ("ord-ascii", {"op": "ord", "kind": "str", "values": [65]}, "int"),
        ("ord-nonascii", {"op": "ord", "kind": "str", "values": [233]}, "int"),
        ("ord-bytes", {"op": "ord", "kind": "bytes", "values": [65]}, "int"),
        ("ord-bytearray", {"op": "ord", "kind": "bytearray", "values": [255]}, "int"),
    )
    failures = (
        ("chr-neg", {"op": "chr", "kind": "int", "value": -1}, "ValueError"),
        ("chr-range", {"op": "chr", "kind": "int", "value": 0x110000}, "ValueError"),
        (
            "chr-index-range",
            {"op": "chr", "kind": "index", "value": 0x110000},
            "ValueError",
        ),
        ("chr-type", {"op": "chr", "kind": "plain"}, "TypeError"),
        ("chr-badindex", {"op": "chr", "kind": "index_invalid"}, "TypeError"),
        ("ord-empty", {"op": "ord", "kind": "str", "values": []}, "TypeError"),
        ("ord-two", {"op": "ord", "kind": "str", "values": [97, 98]}, "TypeError"),
        ("ord-bytes-empty", {"op": "ord", "kind": "bytes", "values": []}, "TypeError"),
        (
            "ord-bytes-two",
            {"op": "ord", "kind": "bytes", "values": [97, 98]},
            "TypeError",
        ),
        ("ord-type", {"op": "ord", "kind": "plain"}, "TypeError"),
        ("ord-object", {"op": "ord", "kind": "plain"}, "TypeError"),
    )
    cases = successful + failures
    if len(lines) != len(cases):
        raise RuntimeError("ordinal fixture no longer emitted every expected observation")
    names, inputs, expected = [], [], []
    for pos, ((name, wire, form), line) in enumerate(zip(cases, lines, strict=True)):
        names.append(name)
        inputs.append(dict(wire, minor=sys.version_info.minor))
        if pos >= len(successful):
            if not line.startswith(name + ":") or not line[len(name) + 1:]:
                raise RuntimeError(f"missing ordinal exception observation: {name}")
            expected.append({"result": form, "value": None})
        elif form == "int":
            if not line.isascii() or not line.isdecimal() or line != str(int(line)):
                raise RuntimeError(f"invalid ordinal integer output: {name}")
            expected.append({"result": "int", "value": int(line)})
        else:
            value = ast.literal_eval(line) if form == "literal" else line
            if type(value) is not str or len(value) != 1:
                raise RuntimeError(f"invalid single-character output: {name}")
            expected.append({"result": "str", "value": ord(value)})

    return (
        fixture, op, key, "CharacterProtocol.lean", names, inputs, expected,
        lambda row, _: {"result": row["result"], "value": row["value"]},
    )


def bytes_hex_projection(replay):
    op = "bytes.hex_protocol"
    key = "bytes.hex-grouping-and-zero-width"
    fixture, lines = replay.output(
        "tests/differential/basic/bytes_hex_fillchar_parity.py", op, key
    )
    selected = (
        ("hex_bps0_bytes", "bytes", 0),
        ("hex_bps0_ba", "bytearray", 0),
        ("hex_bps0_mv", "memoryview", 0),
        ("hex_2", "bytes", 2),
        ("hex_neg2", "bytes", -2),
        ("hex_plain", "bytes", None),
    )
    names, inputs, expected = [], [], []
    for name, receiver, width in selected:
        # The captured source hash pins these exact call arguments. The omitted
        # separator and width remain distinct from explicitly passing defaults.
        request = dict(
            receiver=receiver, input=list(b"abcd"), minor=sys.version_info.minor,
            ssize=struct.calcsize("n") * 8,
        )
        if width is None:
            request.update(sep="omitted", group="default")
        else:
            request.update(sep="str", units=[ord("-")], group="int", width=width)
        value = ast.literal_eval(unique_suffix(lines, name + " OK "))
        if type(value) is not str or not value.isascii():
            raise RuntimeError(f"invalid hex output in fixture observation: {name}")
        names.append(name)
        inputs.append(request)
        expected.append(
            dict(trace=[], error=None, output=list(map(ord, value)), same_error=False)
        )
    return (
        fixture, op, key, "BytesHexProtocol.lean", names, inputs, expected,
        lambda row, _: row,
    )


def fromhex_projection(replay):
    op, key = "bytes.fromhex_protocol", "bytes.fromhex-buffer-and-constructor"
    fixture, lines = replay.output(
        "tests/differential/basic/bytes_fromhex_buffer_custody.py", op, key
    )
    selected = (
        ("space-and-subclass-hooks", "B", "str_sub", [9, 65, 56, 11, 65, 98, 12], "S"),
        ("intrabyte-whitespace", "bytes", "str", [65, 9, 66], "str"),
        ("wide-before-grammar", "bytes", "str", [120, 233], "str"),
        ("dangling-nibble", "bytearray", "str", [65], "str"),
        ("bytes-admission", "bytes", "bytes", [49, 50], "bytes"),
        ("provider-before-constructor", "A", "provider", [65, 66], "Provider"),
        ("provider-after-bad-grammar", "A", "provider", [90, 90], "Provider"),
        ("provider-original-exception", "B", "provider_raises", [], "Provider"),
        ("constructor-original-exception", "raises", "str", [65, 66], "str"),
        (
            "noncontiguous-buffer",
            "bytes",
            "noncontiguous",
            [65, 48, 66, 48],
            "memoryview",
        ),
        ("released-buffer", "bytes", "released", [65, 66], "memoryview"),
    )
    names = [entry[0] for entry in selected]
    if len(lines) != len(names) or any(
        not line.startswith(name + " ") for name, line in zip(names, lines, strict=True)
    ):
        raise RuntimeError("fromhex fixture changed row coverage or order")

    minor = sys.version_info.minor
    inputs, expected = [], []
    for label, receiver, kind, units, argname in selected:
        geometry, trace, exc, msg, same, result, value = ast.literal_eval(
            unique_suffix(lines, label + " ")
        )
        if geometry != (receiver, kind, argname, tuple(units)):
            raise RuntimeError(f"unexpected fromhex fixture geometry: {label}")
        modeled_units = units[::2] if kind == "noncontiguous" else units
        inputs.append(
            {
                "minor": minor,
                "receiver": receiver,
                "input": kind,
                "units": modeled_units,
            }
        )
        error = None
        if same is True and exc == "RuntimeError" and msg == "buffer callback failed":
            error = {"kind": exc, "same": True}
        elif same is False and exc is not None:
            if exc == "ValueError" and isinstance(msg, str):
                prefix = "non-hexadecimal number found in fromhex() arg at position "
                offset = msg.removeprefix(prefix)
                if (
                    msg.startswith(prefix)
                    and offset.isascii()
                    and offset.isdecimal()
                    and offset == str(int(offset))
                ):
                    error = {"kind": "ValueError:position", "index": int(offset)}
                elif (
                    msg
                    == "fromhex() arg must contain an even number of hexadecimal digits"
                ):
                    error = {"kind": "ValueError:odd"}
                elif msg == "operation forbidden on released memoryview object":
                    error = {"kind": "ValueError:released"}
            elif exc == "TypeError":
                expected_type = (
                    "fromhex() argument must be str, not " + argname
                    if minor < 14
                    else "fromhex() argument must be str or bytes-like, not " + argname
                )
                if msg == expected_type:
                    error = {"kind": "TypeError:argument"}
            elif (
                exc == "BufferError"
                and msg == "memoryview: underlying buffer is not C-contiguous"
            ):
                error = {"kind": "BufferError:contiguity"}
        if (exc is not None and error is None) or (
            exc is None and (msg is not None or same is not False)
        ):
            raise RuntimeError(f"unexpected fromhex diagnostic: {label}: {exc}: {msg}")
        expected.append(
            {"trace": trace, "error": error, "result": result, "value": value}
        )
    return (
        fixture,
        op,
        key,
        "BytesFromHex.lean",
        names,
        inputs,
        expected,
        lambda row, _: row,
    )


def enumerate_reduction_projection(replay):
    op = "builtin.enumerate_reduction"
    key = "enumerate.reduce-shared-source-separate-cursors"
    fixture, lines = replay.output(
        "tests/differential/basic/enumerate_reduction_custody.py", op, key
    )
    alternate = [
        (True, ("item", 7)),
        (False, ("item", 8)),
        (True, ("item", 9)),
        (True, ("item", 10)),
    ]
    resume = [
        (False, ("stop", 42)),
        (True, ("fail", None)),
        (False, ("item", 7)),
        (True, ("item", 8)),
    ]
    mixed = [("item", 1), ("stop", 4), ("fail", None), ("item", 2)]
    selected = (
        ("exact-unaltered", 0, False, [], alternate),
        ("exact-signed-crossing", (1 << 63) - 2, False, [("item", 1)], alternate),
        ("derived-mixed-warmup", 700, True, mixed, resume),
        ("derived-positive-bigint", 1 << 100, True, [], resume),
        ("exact-negative-bigint", -(1 << 100), False, mixed, alternate),
        ("derived-stop-zero", 0, True, [("stop", 0)], resume),
    )
    names = [row[0] for row in selected]
    if len(lines) != len(names) or any(
        not line.startswith(name + " ") for name, line in zip(names, lines, strict=True)
    ):
        raise RuntimeError("enumerate reduction coverage or row order changed")

    def wire(event):
        kind, value = event
        return {"kind": kind} if kind == "fail" else {"kind": kind, "payload": value}

    inputs, expected = [], []
    for label, index, subclass, warm, schedule in selected:
        declared, result = ast.literal_eval(unique_suffix(lines, label + " "))
        canonical = (index, subclass, warm, schedule)
        if repr(declared) != repr(canonical):
            raise RuntimeError(f"unexpected enumerate reduction fixture input: {label}")
        inputs.append(
            {
                "minor": sys.version_info.minor,
                "index": index,
                "subclass": subclass,
                "warmup": [wire(event) for event in warm],
                "schedule": [
                    {"original": original, **wire(event)}
                    for original, event in schedule
                ],
            }
        )
        expected.append(result)
    return (
        fixture,
        op,
        key,
        "EnumerateProtocol.lean",
        names,
        inputs,
        expected,
        lambda row, _: row,
    )


def main():
    if len(sys.argv) != 2 or sys.implementation.name != "cpython":
        raise SystemExit(
            "usage (CPython): check_python_linked_observations.py /path/to/python_spec"
        )
    executable = Path(sys.argv[1]).resolve(strict=True)
    model = BinaryWitness.read(executable)
    oracle = BinaryWitness.read(sys.executable)
    index = CapturedWitness.read(INDEX)
    replay = FixtureReplay(index, oracle)
    groups = [
        boolean_projection(replay),
        *translation_projection(replay),
        partition_projection(replay),
        affix_buffer_projection(replay),
        dict_missing_projection(replay),
        tuple_slice_projection(replay),
        surrogatepass_projection(replay),
        slice_materialization_projection(replay),
        ordinal_projection(replay),
        bytes_hex_projection(replay),
        fromhex_projection(replay),
        enumerate_reduction_projection(replay),
    ]
    with tempfile.TemporaryDirectory(prefix="molt-linked-observations-") as tmp:
        request = Path(tmp) / "request.json"
        for fixture, op, key, module, names, inputs, expected, project in groups:
            request.write_text(json.dumps(dict(version=1, operation=op, inputs=inputs)))
            result = model.run([request], capture_output=True, text=True, timeout=30)
            output = read_reply(executable, op, result, len(inputs))
            projected = [
                project(row, req) for row, req in zip(output, inputs, strict=True)
            ]
            labels = [
                {"case": name, "model_request": req, "projected_fields": sorted(row)}
                for name, req, row in zip(names, inputs, expected, strict=True)
            ]
            compare_rows(executable, op, labels, expected, projected)
            for source in (fixture, index):
                if CapturedWitness.read(source.path).digest != source.digest:
                    raise RuntimeError(
                        f"source changed during replay: {source.path.name}"
                    )
            dependencies = (
                expression_evidence_sources()
                if op == BOOL
                else [
                    HERE.with_name("conformance_evidence.py"),
                    SPECS / "Main.lean",
                    SPECS / module,
                ]
            )
            if op == AFFIX:
                dependencies.append(SPECS / "BufferCustody.lean")
            if op in {"tuple.slice_identity", "sequence.fast_materialization_failures"}:
                dependencies.append(SPECS / "SliceGeometry.lean")
            if op == "text.surrogatepass_encoding":
                dependencies.append(SPECS / "AlignedTextSearch.lean")
            record_reference_pass(
                executable,
                op,
                labels,
                expected,
                projected,
                [HERE, INDEX, fixture.path, *dependencies],
                executed_fixture=fixture.path,
                executed_fixture_sha256=fixture.digest,
                fixture_observation_id=key,
                validated_sources=(index, fixture),
                executable_witnesses=(model, oracle),
            )
    for invalid in ([], ["case one", "case two"]):
        try:
            unique_suffix(invalid, "case ")
        except RuntimeError:
            continue
        raise AssertionError("accepted invalid observation cardinality")
    count = sum(len(group[4]) for group in groups)
    print(
        f"{count} projected differential observations matched CPython {sys.version.split()[0]}"
    )


if __name__ == "__main__":
    main()
