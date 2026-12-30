"""The differential result log reader and its outcome classes."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path

import pytest

from tools.compat import diff_results
from tools.compat.item_outcome import FirstRun


ABORT = {"signal": 6, "name": "SIGABRT", "conventional_shell_status": False}


def _test(path: str, resolved: str, **extra: object) -> dict[str, object]:
    return {
        "record_type": "test",
        "file": path,
        "raw_status": extra.pop("raw", resolved),
        "resolved_status": resolved,
        "reason_tag": extra.pop("tag", None),
        "duration_s": extra.pop("duration_s", 1.0),
        **extra,
    }


def _backend(path: str, **facts: object) -> dict[str, object]:
    return {"record_type": "backend", "file": path, "raw_status": "fail", **facts}


def test_outcomes_name_why_each_test_did_not_pass() -> None:
    rows = [
        _test("pass.py", "pass"),
        _test("xfail.py", "pass", raw="fail", tag="xfail"),
        _backend("mismatch.py", detail="stdout differs"),
        _test("mismatch.py", "fail"),
        _backend("build.py", build_failed=True, detail="link failed"),
        _test("build.py", "fail"),
        _backend("slow.py", timed_out=True),
        _test("slow.py", "fail"),
        _test("xpass.py", "fail", raw="pass", tag="xpass"),
        _test("oom.py", "oom"),
        _test("oracle.py", "uncalibrated", tag="no_oracle"),
        _test(
            "rejected.py",
            "uncalibrated",
            tag="no_oracle",
            cpython_returncode=1,
            cpython_stdout_sha256="0" * 64,
        ),
        _test("infra.py", "uncalibrated", tag="infrastructure_error"),
        # Only a CPython-vs-Molt difference may have the reason that runs again.
        _test("fork.py", "fail", tag="cross_backend_divergence"),
        _test("pin.py", "fail", tag="pinned_outcome_mismatch"),
        _test("absent.py", "uncalibrated"),
        # Load does not crash a correct program, so a crash never runs again.
        _backend("crash.py", exit_signal=ABORT),
        _test("crash.py", "fail"),
        _backend("both.py", exit_signal=ABORT),
        _test("both.py", "fail", cpython_exit_signal=ABORT),
        _backend("traceback.py", returncode=1, exit_signal=None),
        _test("traceback.py", "fail"),
        _test("skip.py", "skip", exclusion_reason="platform"),
    ]
    got = {
        path: (outcome.status, outcome.reason, outcome.detail)
        for path, outcome in diff_results.outcomes(rows).items()
    }
    assert got == {
        "pass.py": ("passed", "", ""),
        "xfail.py": ("passed", "", ""),
        "mismatch.py": ("failed", "mismatch", "stdout differs"),
        "build.py": ("failed", "build", "link failed"),
        "slow.py": ("failed", "timeout", ""),
        "xpass.py": ("failed", "xpass", ""),
        "oom.py": ("errors", "resources", ""),
        "oracle.py": ("errors", "no_oracle", ""),
        "rejected.py": ("errors", "oracle_exit", ""),
        "infra.py": ("errors", "infrastructure", ""),
        "fork.py": ("failed", "cross_backend_divergence", ""),
        "pin.py": ("failed", "pinned_outcome_mismatch", ""),
        "absent.py": ("errors", "unavailable", ""),
        "crash.py": ("failed", "crash", ""),
        "both.py": ("failed", "mismatch", ""),
        "traceback.py": ("failed", "mismatch", ""),
        "skip.py": ("skipped", "platform", ""),
    }


def test_a_retried_test_keeps_its_last_outcome() -> None:
    rows = [_test("retry.py", "oom"), _test("retry.py", "pass", duration_s=2.0)]
    outcome = diff_results.outcomes(rows)["retry.py"]
    assert (outcome.status, outcome.duration_s) == ("passed", 2.0)


@pytest.mark.parametrize(
    ("status", "tag", "expected"),
    [
        ("pass", None, ("passed", "", "second")),
        ("fail", None, ("failed", "mismatch", "second")),
        # A second run that compared nothing cannot clear the first result.
        ("fail", "timeout", ("failed", "mismatch", "first")),
        ("oom", None, ("failed", "mismatch", "first")),
        ("uncalibrated", "guard_interrupted", ("failed", "mismatch", "first")),
    ],
)
def test_one_run_of_a_program_decides(
    tmp_path: Path, status: str, tag: str | None, expected: tuple[str, str, str]
) -> None:
    """A second row per program is no complete corpus, and the backend rows of
    one run must not explain the result of the other."""
    first = FirstRun("fail", "mismatch", 5)
    again = _test("a.py", status, tag=tag, first_run=first.row())
    reason = None if status == "pass" else diff_results.failure_reason(again, [])
    again["decides"] = diff_results.decides(status, reason)
    rows = [
        _test("a.py", "fail"),
        _backend("a.py", detail="first"),
        _test("b.py", "pass"),
        again,
        _backend("a.py", detail="second"),
    ]
    log = tmp_path / "results.jsonl"
    log.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
    kept = diff_results.load_rows(log)
    assert sorted(str(row["file"]) for row in kept) == ["a.py", "a.py", "b.py"]
    outcome = diff_results.outcomes(kept)["a.py"]
    assert (outcome.status, outcome.reason, outcome.detail) == expected
    # The landing still sees what the first run did.
    assert outcome.first_run == (first if again["decides"] else None)


def test_load_rows_refuses_a_malformed_line(tmp_path: Path) -> None:
    log = tmp_path / "results.jsonl"
    log.write_text(
        json.dumps(_test("a.py", "pass")) + "\n\n{broken\n", encoding="utf-8"
    )
    with pytest.raises(ValueError, match="line 3 is invalid"):
        diff_results.load_rows(log)
    log.write_text(json.dumps(_test("a.py", "pass")) + "\n", encoding="utf-8")
    assert [row["file"] for row in diff_results.load_rows(log)] == ["a.py"]


def test_keyed_rows_hold_the_landing_rule(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """A key that passes on base may not fail on the candidate, and an
    expected-failure pin holds only where base fails."""
    from molt.cli.output import json_payload
    from tools import keyed_results, molt_dev_land_fast, molt_dev_queue
    from tools.molt_dev import Git
    from tools.molt_dev_gates import gate_logs
    from tools.molt_dev_policy import (
        FAST_LANDING_BUDGET,
        LandingMode,
        changed_differential_gate,
    )
    from tools.molt_dev_precheck import GateRun, PrecheckResult
    from tools.molt_dev_try_run import TryRunClock

    program = tmp_path / "p.py"
    program.write_text("print(1)\n", encoding="utf-8")
    observed = {
        "emission_origin": {"late_tir": {"digest": "ab" * 32}},
        "runtime": {"identity": {"sha256": "cd" * 32}},
    }
    stdout = json.dumps(
        json_payload("build", "ok", data={"observed_toolchain": observed})
    )
    assert keyed_results.build_identity(stdout, program) is None
    observed["link_fingerprint_sha256"] = "ef" * 32
    stdout = json.dumps(
        json_payload("build", "ok", data={"observed_toolchain": observed})
    )
    identity = keyed_results.build_identity(stdout, program)
    assert identity is not None
    assert identity["link_fingerprint_sha256"] == "ef" * 32
    assert keyed_results.build_identity("not json", program) is None

    def row(file: str, status: str, *, pin: bool = False) -> dict:
        cell = {
            "backend": "native",
            "compiler_target_python": "3.15",
            "build_profile": "dev",
            "stdlib_profile": "full",
        }
        built = {"file": file, "raw_status": status, "expect_molt_fail": pin}
        built |= {**identity, **cell}
        built["program_sha256"] = hashlib.sha256(file.encode()).hexdigest()
        return {**built, "key": keyed_results.row_key(built)}

    base = {r["key"]: r for r in (row("a.py", "pass"), row("b.py", "fail"))}
    candidate = {
        r["key"]: r
        for r in (
            row("a.py", "fail"),
            row("b.py", "fail", pin=True),
            row("c.py", "pass"),
        )
    }
    assert keyed_results.regressions(base, candidate) == [
        "a.py [native]: passes on base, fail here"
    ]
    pinned = {r["key"]: r for r in (row("a.py", "pass", pin=True),)}
    assert keyed_results.regressions(base, pinned) == [
        "a.py [native]: expected to fail, but it passes on base"
    ]
    assert keyed_results.summary(base.values()) == {
        "keys": 2,
        "must_pass": 1,
        "failing": 1,
    }

    # A resolved gate pass can hide a raw regression. Compare the final
    # attempt, and never ask the farm to repeat an unpinned pass.
    gate = changed_differential_gate(("a.py", "b.py", "c.py"), LandingMode.PRESUBMIT)
    run = GateRun("try-run", tmp_path, (gate,))
    precheck = PrecheckResult(
        (gate,),
        None,
        FAST_LANDING_BUDGET,
        (run,),
        toolchain_root=tmp_path,
        clock=TryRunClock("try", FAST_LANDING_BUDGET.seconds),
    )
    path = gate_logs(gate, run.log(gate))["results.jsonl"]
    path.write_text(
        "".join(
            json.dumps({"record_type": "backend", **r})
            + "\n"
            + json.dumps(_test(r["file"], "pass", raw=r["raw_status"]))
            + "\n"
            for r in candidate.values()
        ),
        encoding="utf-8",
    )

    paths = molt_dev_queue.QueuePaths(tmp_path, tmp_path, tmp_path)
    monkeypatch.setattr(molt_dev_queue, "queue_paths", lambda _: paths)
    source = tmp_path / "postsubmit.jsonl"
    source.write_text(
        "".join(
            json.dumps({"record_type": "backend", **r})
            + "\n"
            + json.dumps(_test(r["file"], r["raw_status"]))
            + "\n"
            for r in base.values()
        ),
        encoding="utf-8",
    )
    rows = source.read_text(encoding="utf-8").splitlines()
    backend = json.loads(rows[0])
    backend["key"] = None
    source.write_text(json.dumps(backend) + "\n" + rows[1] + "\n", encoding="utf-8")
    with pytest.raises(ValueError, match="invalid native"):
        keyed_results.native_results(source, {"a.py"})
    backend["build_failed"] = True
    source.write_text(json.dumps(backend) + "\n" + rows[1] + "\n", encoding="utf-8")
    assert keyed_results.native_results(source, {"a.py"}) == {}
    source.write_text("\n".join(rows) + "\n", encoding="utf-8")
    keyed_results.publish_base(
        source, paths.native_results, commit="upstream", programs={"a.py", "b.py"}
    )
    with pytest.raises(ValueError, match="incomplete"):
        keyed_results.publish_base(
            source,
            paths.native_results,
            commit="partial",
            programs={"a.py", "b.py", "c.py"},
        )
    assert molt_dev_land_fast._differential_regressions(
        Git(tmp_path), "upstream", precheck, added=frozenset()
    ) == ["a.py [native]: passes on base, fail here"]
    # A newly pinned pass has no prior key. An existing program in
    # the same batch still needs the full base comparison.
    assert molt_dev_land_fast._differential_regressions(
        Git(tmp_path), "upstream", precheck, added=frozenset({"b.py"})
    ) == ["a.py [native]: passes on base, fail here"]
    assert (
        molt_dev_land_fast._differential_regressions(
            Git(tmp_path),
            "unseen",
            precheck,
            added=frozenset(
                candidate_row["file"] for candidate_row in candidate.values()
            ),
        )
        == []
    )
    with pytest.raises(ValueError, match="did not pass"):
        keyed_results.native_results(source, {"a.py", "b.py"}, require_passes=True)
    with pytest.raises(keyed_results.LostPass, match="a.py"):
        keyed_results.publish_base(
            path,
            paths.native_results,
            commit="regressed",
            programs={"a.py", "b.py", "c.py"},
        )
    assert keyed_results.summary(keyed_results.load(paths.native_results).values()) == {
        "keys": 2,
        "must_pass": 1,
        "failing": 1,
    }
    path.write_text(
        path.read_text(encoding="utf-8").splitlines()[0] + "\n", encoding="utf-8"
    )
    with pytest.raises(ValueError, match="incomplete"):
        molt_dev_land_fast._differential_regressions(
            Git(tmp_path), "upstream", precheck, added=frozenset()
        )
