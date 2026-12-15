from __future__ import annotations

import json
import re
from pathlib import Path
from typing import Any


def load_diff_summary(path: Path) -> dict[str, Any]:
    return json.loads(path.read_text(encoding="utf-8"))


def final_tir_changes(
    before: dict[str, Any], after: dict[str, Any]
) -> dict[str, list[str]]:
    """Compare only completed observations on the same selected cells."""

    def index(summary: dict[str, Any]) -> dict[str, dict[str, str]]:
        meta = summary.get("tir")
        rows = summary.get("item_results")
        if (
            not isinstance(meta, dict)
            or meta.get("scope") != "final"
            or not isinstance(rows, list)
        ):
            raise ValueError("comparison requires two final TIR summaries")
        selected = set(meta["targets"])
        result: dict[str, dict[str, str]] = {}
        for row in rows:
            path = row["path"]
            values = row["tir"]["fingerprints"]
            if not isinstance(path, str) or not path or path in result:
                raise ValueError("missing or duplicate TIR program identity")
            if (
                not isinstance(values, dict)
                or set(values) - selected
                or not all(
                    isinstance(v, str) and re.fullmatch("[a-f0-9]{64}", v)
                    for v in values.values()
                )
            ):
                raise ValueError(f"invalid observation for {path}")
            result[path] = values
        if len(result) != meta["selected"]:
            raise ValueError("incomplete TIR summary")
        return result

    left, right = index(before), index(after)
    targets = set(before["tir"]["targets"])
    if (
        not targets
        or targets != set(after["tir"]["targets"])
        or left.keys() != right.keys()
    ):
        raise ValueError("TIR selections differ")
    for key in ("compiler_target_python", "build_profile", "stdlib_profile"):
        if before["config"][key] != after["config"][key]:
            raise ValueError(f"TIR comparison differs in {key}")
    changed, unresolved = [], []
    for path in sorted(left):
        common = left[path].keys() & right[path].keys()
        if any(left[path][k] != right[path][k] for k in common):
            changed.append(path)
        if common != targets:
            unresolved.append(path)
    return {"changed": changed, "unresolved": unresolved}


def load_failure_queue(path: Path) -> list[str]:
    if not path.exists():
        return []
    failures: list[str] = []
    for line in path.read_text(encoding="utf-8").splitlines():
        text = line.strip()
        if not text or text.startswith("#"):
            continue
        failures.append(text.split()[0])
    return failures


def build_diff_summary_payload(
    summary: dict[str, Any], *, failures: list[str] | None = None
) -> dict[str, Any]:
    return {
        "run_id": summary.get("run_id"),
        "jobs": summary.get("jobs"),
        "counts": {
            "discovered": summary.get("discovered", 0),
            "total": summary.get("total", 0),
            "passed": summary.get("passed", 0),
            "failed": summary.get("failed", 0),
            "skipped": summary.get("skipped", 0),
            "oom": summary.get("oom", 0),
        },
        "config": dict(summary.get("config", {})),
        "failed_files": list(summary.get("failed_files", [])),
        "failure_queue": list(failures or []),
    }


def render_diff_text(summary: dict[str, Any]) -> str:
    counts = summary.get("counts", {})
    failed_files = summary.get("failed_files", [])
    failure_queue = summary.get("failure_queue", [])
    lines = [
        "Molt Debug Diff",
        f"Run ID: {summary.get('run_id') or 'unknown'}",
        f"Jobs: {summary.get('jobs') or 0}",
        (
            "Counts: "
            f"discovered={counts.get('discovered', 0)} "
            f"total={counts.get('total', 0)} "
            f"passed={counts.get('passed', 0)} "
            f"failed={counts.get('failed', 0)} "
            f"skipped={counts.get('skipped', 0)} "
            f"oom={counts.get('oom', 0)}"
        ),
        f"Failed Files: {len(failed_files)}",
        f"Failure Queue: {len(failure_queue)}",
    ]
    config = summary.get("config")
    if isinstance(config, dict) and config:
        config_bits = [f"{key}={config[key]}" for key in sorted(config)]
        lines.append("Config: " + ", ".join(config_bits))
    return "\n".join(lines) + "\n"
