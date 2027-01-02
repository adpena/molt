from __future__ import annotations

import hashlib
import json
from collections.abc import Mapping
from pathlib import Path

import pytest

from molt.capability_manifest import (
    CapabilityManifest,
    PackageCapabilities,
    load_manifest,
)
from molt.capability_policy import (
    CapabilityPolicy,
    allowed_capabilities_for_package,
    allowed_effects_for_package,
    missing_package_capabilities,
    parse_capability_input,
    parse_capability_policy,
    received_capability_input,
    resolve_capability_policy,
)
from molt._host_capabilities_generated import (
    CAPABILITY_PROFILES,
    CAPABILITY_TIERS,
    EXPLICIT_CAPABILITY_TIER,
    MAXIMUM_BUILTIN_CAPABILITY_TIER,
    capabilities_for_tier,
)


def test_manifest_and_cli_share_package_policy_types_and_resolution() -> None:
    data = {
        "capabilities": {
            "allow": ["fs", "future.transport.quic"],
            "deny": ["fs.write"],
            "effects": ["read", "network"],
            "packages": {
                "reader": {
                    "allow": ["fs.read"],
                    "effects": ["read"],
                }
            },
        }
    }

    spec = parse_capability_input(data)
    assert spec.errors == ()
    assert spec.capabilities == ("fs.read", "future.transport.quic")
    assert isinstance(spec.policy, CapabilityPolicy)
    assert isinstance(spec.policy.packages["reader"], PackageCapabilities)

    policy, errors = parse_capability_policy(data)
    assert errors == []
    assert policy == spec.policy
    manifest = CapabilityManifest(
        allow=policy.allow,
        deny=policy.deny,
        effects=policy.effects,
        packages=policy.packages,
    )
    assert manifest.effective_capabilities() == {
        "fs.read",
        "future.transport.quic",
    }


def test_manifest_file_and_cli_file_adapter_share_policy_parser(
    tmp_path: Path,
) -> None:
    path = tmp_path / "capabilities.toml"
    path.write_text(
        """
[manifest]
version = "2.0"

[capabilities]
allow = ["fs"]
deny = ["fs.write"]
effects = ["read"]

[capabilities.packages.reader]
allow = ["fs.read"]
effects = ["read"]
""".strip()
        + "\n",
        encoding="utf-8",
    )

    manifest = load_manifest(path)
    spec = parse_capability_input(str(path))
    assert spec.errors == ()
    assert spec.capabilities == ("fs.read",)
    assert spec.policy is not None
    assert spec.policy.allow == manifest.allow
    assert spec.policy.deny == manifest.deny
    assert spec.policy.effects == manifest.effects
    assert spec.policy.packages == manifest.packages


def test_absent_effect_policy_stays_unconstrained_across_manifest_and_cli(
    tmp_path: Path,
) -> None:
    path = tmp_path / "capabilities.toml"
    path.write_text(
        '[manifest]\nversion = "2.0"\n\n[capabilities]\nallow = []\n',
        encoding="utf-8",
    )
    manifest = load_manifest(path)
    spec = parse_capability_input(str(path))
    assert manifest.effects is None
    assert spec.policy is not None and spec.policy.effects is None
    assert allowed_effects_for_package(manifest, None) is None
    assert manifest.to_env_vars() == {
        "MOLT_CAPABILITIES": "os.getpid,random,time.wall",
        "MOLT_CAPABILITY_TIER": EXPLICIT_CAPABILITY_TIER,
        "MOLT_CAPABILITY_POLICY_DIGEST": manifest.resolved_policy_digest(),
    }


def test_the_toolchain_step_reads_what_the_compiler_sends_and_no_file(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    """The compiler sends the content, so the step cannot see another one."""
    from molt.cli.build_toolchain import _capability_policy, _CapabilityInputError

    def policy(**sent: object) -> object:
        content = json.dumps(sent).encode()
        digest = hashlib.sha256(content).hexdigest()
        return _capability_policy(received_capability_input(content, digest))

    toml = '[capabilities]\nallow = ["fs"]\n'
    held = [
        policy(names=["fs"]),
        policy(policy={"allow": ["fs"]}),
        policy(file={"text": toml, "json": False}),
        policy(file={"text": '{"allow": ["fs"]}', "json": True}),
    ]
    assert all(one == held[0] for one in held)
    # A file with the name of a capability is not one that the step reads.
    monkeypatch.chdir(tmp_path)
    (tmp_path / "fs").write_text("[", encoding="utf-8")
    assert policy(names=["fs"]) == held[0]
    nested = "[" * 100_000 + "]" * 100_000
    for wrong in (
        {"names": ["Fs"]},
        {"file": {"text": "[", "json": False}},
        {"file": {"text": nested, "json": True}},
    ):
        with pytest.raises(_CapabilityInputError):
            policy(**wrong)
    with pytest.raises(ValueError, match="sent no capability input"):
        policy(path="fs")
    with pytest.raises(ValueError, match="not the one of its digest"):
        received_capability_input(b'{"names": ["fs"]}', "0" * 64)


def test_a_directory_with_the_name_of_a_capability_hides_no_capability(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    (tmp_path / "fs.read").mkdir()
    monkeypatch.chdir(tmp_path)
    assert parse_capability_input("fs.read").capabilities == ("fs.read",)


def test_manifest_decode_and_integrity_check_share_one_byte_snapshot(
    tmp_path: Path, monkeypatch
) -> None:
    from molt.capability_manifest import sign_manifest

    path = tmp_path / "capabilities.json"
    unsigned = '{"capabilities":{"allow":["fs.read"]}}'
    path.write_text(unsigned, encoding="utf-8")
    signature = sign_manifest(path)
    snapshot_a = (
        '{"capabilities":{"allow":["fs.read"]},"signature":'
        + repr(signature).replace("'", '"')
        + "}"
    ).encode()
    snapshot_b = (
        b'{"capabilities":{"allow":["net"]},"signature":"sha256:' + b"0" * 64 + b'"}'
    )
    path.write_bytes(snapshot_a)

    original_read_bytes = Path.read_bytes
    reads = 0

    def mutate_after_snapshot(candidate: Path) -> bytes:
        nonlocal reads
        payload = original_read_bytes(candidate)
        if candidate == path:
            reads += 1
            path.write_bytes(snapshot_b)
        return payload

    monkeypatch.setattr(Path, "read_bytes", mutate_after_snapshot)
    manifest = load_manifest(path)
    assert reads == 1
    assert manifest.effective_capabilities() == {"fs.read"}


def test_run_cli_and_manifest_grants_form_one_explicit_runtime_policy(
    tmp_path: Path,
) -> None:
    from molt.cli.script_commands import _apply_run_capability_policy

    path = tmp_path / "capabilities.json"
    path.write_text('{"capabilities":{"allow":["fs.read"]}}', encoding="utf-8")
    env: dict[str, str] = {}
    error = _apply_run_capability_policy(
        env,
        capabilities=["net"],
        capability_manifest=str(path),
        require_signed_manifest=False,
    )
    assert error is None
    assert env["MOLT_CAPABILITY_TIER"] == EXPLICIT_CAPABILITY_TIER
    expected = sorted(
        {"fs.read", "os.getpid", "random", "time.wall", *CAPABILITY_PROFILES["net"]}
    )
    assert env["MOLT_CAPABILITIES"] == ",".join(expected)


@pytest.mark.parametrize("denied", CAPABILITY_TIERS["base"])
@pytest.mark.parametrize("tier", ["base", "safe", "standard", "full"])
def test_no_tier_returns_a_denied_capability(tier: str, denied: str) -> None:
    """The runtime adds the grants of the tier to the list, so the list of a
    resolved policy goes with the empty tier, also after a second resolution."""
    from molt.capability_manifest import resolve_runtime_policy_from_env

    policy = CapabilityManifest(deny=[denied])
    env = policy.to_env_vars(tier=tier)
    again = resolve_runtime_policy_from_env(env).to_env_vars()
    for sent in (env, again):
        grants = capabilities_for_tier(sent["MOLT_CAPABILITY_TIER"])
        assert grants is not None
        seen = {*grants, *sent["MOLT_CAPABILITIES"].split(",")}
        assert seen & set(CAPABILITY_TIERS["base"]) == {
            name for name in CAPABILITY_TIERS["base"] if name != denied
        }


@pytest.mark.parametrize("command", ["run", "run-wasm", "compare"])
@pytest.mark.parametrize("tier", [None, "safe"])
def test_the_build_of_a_run_starts_from_the_grants_of_the_caller(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path, command: str, tier: str | None
) -> None:
    """`run` gave its build the resolved tier `none` and the policy flag too, so
    the built program had the flag alone: no clock, and no tier of the caller."""
    from types import SimpleNamespace

    from molt.cli import script_commands
    from molt.compilation_target import admit_target

    for name in ("MOLT_CAPABILITY_TIER", "MOLT_CAPABILITIES"):
        monkeypatch.delenv(name, raising=False)
    if tier is not None:
        monkeypatch.setenv("MOLT_CAPABILITY_TIER", tier)
    source = tmp_path / "program.py"
    source.write_text("pass\n", encoding="utf-8")
    manifest = tmp_path / "policy.toml"
    manifest.write_text('[capabilities]\nallow = ["env.read"]\n', encoding="utf-8")
    seen: dict[str, object] = {}

    def wrapper(**kwargs: object) -> tuple[None, float, int]:
        seen.update(kwargs)
        return None, 0.0, 71

    def timed(build: list[str], **kwargs: object) -> object:
        seen.update(kwargs, build_args=build)
        return SimpleNamespace(returncode=71, stdout="", stderr="", elapsed_s=0.0)

    monkeypatch.setattr(script_commands, "_run_wrapper_build", wrapper)
    monkeypatch.setattr(script_commands, "_run_command_timed", timed)
    monkeypatch.setattr(
        script_commands,
        "resolve_node_runtime",
        lambda **_kwargs: SimpleNamespace(path=Path("node")),
    )
    flags = {
        "capabilities": ["net.connect"],
        "capability_manifest": str(manifest),
        "audit_log": "jsonl:stderr",
        "io_mode": "virtual",
    }
    if command == "run":
        assert script_commands.run_script(str(source), None, [], **flags) == 71
    elif command == "run-wasm":
        status = script_commands._run_script_cross(
            admit_target("wasm"), str(source), None, [], **flags
        )
        assert status == 71
    else:
        script_commands.compare(
            str(source), None, None, [], capabilities=["net.connect"]
        )
    env, args = seen["env"], seen["build_args"]
    assert isinstance(env, Mapping) and isinstance(args, list)
    assert env["MOLT_CAPABILITY_TIER"] == (tier or "base")
    assert env["MOLT_CAPABILITIES"] == ""
    assert args[args.index("--capabilities") + 1] == "net.connect"
    if command != "compare":
        assert args[args.index("--capability-manifest") + 1] == str(manifest)
        assert args[args.index("--audit-log") + 1] == "jsonl:stderr"
        assert args[args.index("--io-mode") + 1] == "virtual"


def test_the_io_mode_flag_wins_over_the_environment() -> None:
    from molt.cli.script_commands import _apply_run_capability_policy

    env = {"MOLT_IO_MODE": "virtual"}
    error = _apply_run_capability_policy(
        env,
        capabilities=["net"],
        capability_manifest=None,
        require_signed_manifest=False,
        io_mode="real",
    )
    assert error is None
    assert env["MOLT_IO_MODE"] == "real"


def test_trusted_tier_composes_with_explicit_grants_and_policy_overrides() -> None:
    from molt.cli.script_commands import _apply_run_capability_policy

    env = {"MOLT_CAPABILITY_TIER": MAXIMUM_BUILTIN_CAPABILITY_TIER}
    error = _apply_run_capability_policy(
        env,
        capabilities=["future.transport.quic"],
        capability_manifest=None,
        require_signed_manifest=False,
        audit_log="jsonl:stderr",
        io_mode="virtual",
    )

    assert error is None
    assert env["MOLT_CAPABILITY_TIER"] == MAXIMUM_BUILTIN_CAPABILITY_TIER
    full_grants = capabilities_for_tier(MAXIMUM_BUILTIN_CAPABILITY_TIER)
    assert full_grants is not None
    assert set(full_grants) < set(env["MOLT_CAPABILITIES"].split(","))
    assert "future.transport.quic" in env["MOLT_CAPABILITIES"].split(",")
    assert env["MOLT_AUDIT_ENABLED"] == "1"
    assert env["MOLT_AUDIT_SINK"] == "jsonl"
    assert env["MOLT_IO_MODE"] == "virtual"
    assert env["MOLT_CAPABILITY_POLICY_DIGEST"].startswith("sha256:")


def test_run_policy_digest_changes_with_cli_runtime_override() -> None:
    from molt.cli.script_commands import _apply_run_capability_policy

    stderr_env: dict[str, str] = {}
    stdout_env: dict[str, str] = {}
    for env, audit_log in (
        (stderr_env, "jsonl:stderr"),
        (stdout_env, "jsonl:stdout"),
    ):
        error = _apply_run_capability_policy(
            env,
            capabilities=["fs.read"],
            capability_manifest=None,
            require_signed_manifest=False,
            audit_log=audit_log,
        )
        assert error is None

    assert (
        stderr_env["MOLT_CAPABILITY_POLICY_DIGEST"]
        != stdout_env["MOLT_CAPABILITY_POLICY_DIGEST"]
    )


def test_omitted_package_allow_inherits_but_empty_allow_denies_all() -> None:
    policy, errors = parse_capability_policy(
        {
            "allow": ["fs"],
            "packages": {
                "inherited": {"deny": ["fs.write"]},
                "isolated": {"allow": []},
            },
        }
    )
    assert errors == []
    assert policy is not None
    resolution = resolve_capability_policy(policy)
    assert resolution.errors == ()
    assert allowed_capabilities_for_package(
        resolution.capabilities, policy, "inherited"
    ) == {"fs.read"}
    assert (
        allowed_capabilities_for_package(resolution.capabilities, policy, "isolated")
        == set()
    )


def test_required_profiles_expand_before_the_package_allowlist_check() -> None:
    policy, errors = parse_capability_policy(
        {
            "allow": ["net", "fs.read"],
            "packages": {
                "client": {"allow": ["net"], "deny": ["net.bind"]},
                "sockets_only": {"allow": ["net.socket"]},
            },
        }
    )
    assert errors == []
    assert policy is not None
    resolution = resolve_capability_policy(policy)
    assert resolution.errors == ()
    grants = resolution.capabilities

    assert missing_package_capabilities(["net"], grants, policy, None) == []
    assert missing_package_capabilities(["net", "fs.read"], grants, policy, "x") == []
    assert missing_package_capabilities(["net"], grants, policy, "client") == [
        "net.bind"
    ]
    sockets_only = missing_package_capabilities(["net"], grants, policy, "sockets_only")
    assert "net.socket" not in sockets_only
    assert {"net.bind", "net.connect", "net.listen"} <= set(sockets_only)
    assert missing_package_capabilities(["fs.write"], grants, policy, None) == [
        "fs.write"
    ]


def test_effect_scoping_intersects_global_and_package_policy() -> None:
    policy, errors = parse_capability_policy(
        {
            "allow": [],
            "effects": ["read", "write"],
            "packages": {
                "reader": {"effects": ["read"]},
                "unscoped": {},
            },
        }
    )
    assert errors == []
    assert policy is not None
    assert allowed_effects_for_package(policy, "reader") == {"read"}
    assert allowed_effects_for_package(policy, "unscoped") == {"read", "write"}


def test_invalid_tokens_and_package_escalation_fail_closed() -> None:
    spec = parse_capability_input(
        {
            "allow": ["fs.read", "INVALID TOKEN"],
            "packages": {"escape": {"allow": ["fs.write"]}},
        }
    )
    assert spec.capabilities is None
    assert "invalid capability token in allow: INVALID TOKEN" in spec.errors
    assert (
        "packages.escape.allow includes capabilities not in global allowlist: fs.write"
        in spec.errors
    )


def test_package_policy_merge_preserves_first_use_order() -> None:
    left = PackageCapabilities(
        name="pkg",
        allow=["fs.read"],
        deny=["net"],
        effects=["read"],
    )
    right = PackageCapabilities(
        name="pkg",
        allow=["fs.read", "env.read"],
        deny=["net", "time.wall"],
        effects=["read", "env"],
    )
    assert left.merged(right) == PackageCapabilities(
        name="pkg",
        allow=["fs.read", "env.read"],
        deny=["net", "time.wall"],
        effects=["read", "env"],
    )


def test_resolved_policy_digest_binds_effects_packages_resources_and_mounts() -> None:
    from molt.capability_manifest import IoConfig, ResourceLimits, VirtualMount

    base = CapabilityManifest(
        allow=["fs"],
        deny=["fs.write"],
        effects=["read", "write"],
        packages={
            "reader": PackageCapabilities(
                name="reader",
                allow=["fs.read"],
                effects=["read"],
            )
        },
        resources=ResourceLimits(max_memory=1024),
        io=IoConfig(
            mode="virtual",
            virtual_mounts=[VirtualMount(path="/tmp", type="memory", max_size=512)],
        ),
    )
    same_semantics = CapabilityManifest(
        allow=["fs.write", "fs.read"],
        deny=["fs.write"],
        effects=["write", "read"],
        packages={
            "reader": PackageCapabilities(
                name="reader",
                allow=["fs.read"],
                effects=["read"],
            )
        },
        resources=ResourceLimits(max_memory=1024),
        io=IoConfig(
            mode="virtual",
            virtual_mounts=[VirtualMount(path="/tmp", type="memory", max_size=512)],
        ),
    )
    assert base.resolved_policy_digest() == same_semantics.resolved_policy_digest()

    changed = CapabilityManifest(
        allow=["fs"],
        deny=["fs.write"],
        effects=["read", "write"],
        packages=base.packages,
        resources=ResourceLimits(max_memory=2048),
        io=base.io,
    )
    assert base.resolved_policy_digest() != changed.resolved_policy_digest()
