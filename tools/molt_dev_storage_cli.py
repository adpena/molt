"""The ``molt_dev.py storage`` CLI for checkout storage."""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import sys

from molt.dx import artifact_root
from tools.molt_dev_storage import (
    inventory,
    migrate,
    provision_hot_state,
    rebind_hot_state,
    trim,
)


def cmd_storage(args: argparse.Namespace) -> int:
    repo = Path(args.repo).resolve()
    if args.storage_command == "inventory":
        result = inventory(repo, os.environ)
    elif args.storage_command == "rebind":
        result = rebind_hot_state(
            artifact_root(repo, os.environ),
            args.home.resolve(),
            reserve_bytes=int(args.reserve_gb * 1024**3),
            apply=args.apply,
        )
    elif args.storage_command == "trim":
        result = provision_hot_state(artifact_root(repo, os.environ), apply=args.apply)
        result += trim(repo, os.environ, apply=args.apply)
    else:
        result = provision_hot_state(artifact_root(repo, os.environ), apply=args.apply)
        result += migrate(
            repo, os.environ, apply=args.apply, legacy_temp=args.legacy_temp_root
        )
    print(
        json.dumps(
            {
                "schema": "molt.storage.v1",
                "mode": "apply" if getattr(args, "apply", False) else "dry-run",
                "entries": result,
            },
            indent=2,
        )
    )
    refused = [row for row in result if row.get("error")]
    for row in refused:
        print(
            f"storage: {row.get('status', 'error')}: {row.get('source', row.get('path', '?'))}: "
            f"{row['error']}",
            file=sys.stderr,
        )
    return 1 if refused else 0


def add_arguments(subparsers: argparse._SubParsersAction) -> None:
    parser = subparsers.add_parser(
        "storage", help="typed storage inventory and explicit migration"
    )
    commands = parser.add_subparsers(dest="storage_command", required=True)
    for name in ("inventory", "migrate", "trim"):
        command = commands.add_parser(name)
        command.add_argument("--repo", default=".")
        if name == "migrate":
            command.add_argument("--legacy-temp-root", type=Path)
        if name != "inventory":
            modes = command.add_mutually_exclusive_group()
            modes.add_argument(
                "--apply",
                action="store_true",
                help="explicitly execute the reviewed migration",
            )
            modes.add_argument(
                "--dry-run", action="store_true", help="read-only plan (default)"
            )
        command.set_defaults(func=cmd_storage)
    rebind = commands.add_parser(
        "rebind",
        help="bind hot state to a dedicated build volume (dry run by default)",
    )
    rebind.add_argument("--repo", default=".")
    rebind.add_argument("--home", type=Path, required=True)
    rebind.add_argument(
        "--reserve-gb",
        type=float,
        required=True,
        help="free space the build volume keeps, in GiB",
    )
    rebind_modes = rebind.add_mutually_exclusive_group()
    rebind_modes.add_argument("--apply", action="store_true")
    rebind_modes.add_argument("--dry-run", action="store_true")
    rebind.set_defaults(func=cmd_storage)
