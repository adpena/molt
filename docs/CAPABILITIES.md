# Molt Capability System

Molt uses capability gating to control host access and to keep native and WASM
policy behavior aligned. Capability grants are policy; linker symbols, typed
WASM imports, effects, and target support facts are evidence used to validate an
artifact, never alternate ways to grant authority.

## Authorities

The capability stack has one owner at each layer:

| Layer | Authority | Responsibility |
| --- | --- | --- |
| Built-in grant families | `runtime/host_capabilities.toml` | CLI profiles, runtime tiers, inheritance, and the base that each program starts from |
| Generated projections | `src/molt/_host_capabilities_generated.py`, Rust runtime projection, browser projection | Byte-exact Python/native/WASM consumers; never edited by hand |
| Policy algebra and CLI input | `src/molt/capability_policy.py` | Profiles, token syntax, inline/list/file loading, allow/deny resolution, and per-package intersection |
| Manifest envelope | `src/molt/capability_manifest.py` | Strict versioned TOML/JSON/YAML loading, integrity digest, resources, I/O, and audit policy |
| Runtime checks | `src/molt/capabilities.py` plus runtime intrinsics | Query and require the resolved runtime grant set |

Do not add capability profiles, runtime tiers, package-scope parsing, or allow/deny semantics to
artifact manifests, linker closure, WASM import inspection, a backend, or a host
adapter. Those consumers submit facts to the policy authority; they do not
reinterpret policy.

`runtime/python_effects.toml` uses the word *capability* for compile-time proofs
such as `cannot_raise`. Those monotone effect projections are not host
permissions and cannot grant I/O; the two algebras stay deliberately distinct.

## The Principle

Sandboxed and manifest-custodied artifacts are default-deny: a host operation is
available only when the host grants its exact capability. Three capabilities are
in the base of each program: `time.wall` (the clock), `random` (random bytes) and
`os.getpid` (the program's own process ID). They read no data of the user and
change nothing on the host. A policy can deny them. Each other grant must be:

1. **Declared** through the capability policy (`molt.toml`, a capability
   manifest, or CLI input).
2. **Validated** before build, package admission, or execution.
3. **Enforced** at the native/WASM host boundary.

The runtime's `safe`, `standard`, and `full` tiers are explicit convenience
grant sets, not extra policy models. `molt build` and `molt run` both start from
the generated `base` tier. Files, network, environment variables, processes and
each other host operation need a tier, a capability list, or a capability
manifest that grants them. The grants of a list or a manifest join the base
before `deny` is applied. The program then receives the complete list with the
empty `none` tier, so no tier can return what the policy denied. `--trusted` with a
denied capability gives the program the maximum list without that capability, and
the program is then not a trusted one: `molt.capabilities.trusted()` is false. Browser hosts
follow the same rule unless the embedding host explicitly supplies a tier.

This follows the useful boundary in
[Monty's security model](https://github.com/pydantic/monty/blob/main/docs/security.md):
the guest cannot manufacture host authority; host callbacks remain as powerful
as the host makes them; filesystem confinement belongs at the mount/descriptor
boundary; worker messages and snapshots are untrusted inputs; and resource
limits need host-level backstops. Molt keeps its existing compiler/runtime
policy and AOT extension/ABI model rather than embedding or duplicating Monty's
interpreter implementation.

## Execution lanes never grant authority

An execution strategy is not a capability. A future interpreter lane (for
example, one built on Monty's interpreter and sandbox ideas) or a tier-up from
interpreted to compiled code consumes the same resolved policy and generated
operation IDs as AOT code. It adds no second grant registry, manifest parser or
compatibility token. If tier selection becomes a product feature, it gets its
own typed execution-plan authority that references the immutable
resolved-policy digest. A runtime audit wire format (for example, a protobuf
schema through Buffa) is one checked-in schema with a lossless conversion from
the runtime audit event; measured size, encode/decode time and allocations
choose the shipped sink. Before such a lane ships, it proves the same policy
digest and the same denial behavior on every host it claims: native, WASI,
browser and Cloudflare Workers.

## Generated registry

The exact built-in capability IDs, profile expansions, runtime tiers,
operation-to-capability requirements, and target/platform/architecture gates
are generated together in
[`host_capabilities.generated.md`](spec/areas/security/host_capabilities.generated.md).
Edit only `runtime/host_capabilities.toml`; the generator updates the Python,
Rust, browser, tests, and human-readable projections together.

An operation's `PermissionError` lists every required capability that is missing,
in registry order, before the operation performs host work. Already granted
capabilities are omitted. Requirements follow the selected operation and branch:
a default executor needs CPU information and thread authority; an explicitly
sized executor needs only thread authority. ZIP archive operations do not require
permission to launch the external process used by other archive formats.

Compound operations declare `requires` references to earlier operations in the
same registry. Generation flattens and deduplicates their grants and intersects
their target restrictions; unknown references and empty target intersections are
errors. Emitted binaries use the generated flat requirements, with no registry
parsing or dependency traversal. Target availability is checked separately from
permissions. The runtime does not predict requirements of arbitrary future
callbacks or request capabilities for branches that will not execute.

Import argument validation and `importlib.util.resolve_name` need no filesystem
grant. Cached modules, compiled providers and in-memory finders can likewise
complete without host search. A valid request such as
`importlib.import_module('.', 'pkg')` resolves to `pkg`; if its selected finder
must search host paths, that search requires `fs.read`. A denied search is an
audit decision, and the import reports a missing module, as CPython does for a
directory that it may not read. CPython
equivalence tests grant the required authority; separate policy tests exercise
no grant and explicit deny. The owning
[import contract](spec/areas/compat/contracts/import_system_contract.md) records
the finder and loader boundary, and how a user sees the denial.

File opening normalizes arguments and the path before selecting permissions.
The selected route combines mode requirements with its virtual mount's read and
write grants in one check, before invoking an opener or accessing a backend.
Path-normalization callbacks execute as user code and retain their own host
permission checks. File descriptors and custom openers do not acquire unrelated
virtual-mount requirements. Bundle payloads are loaded only on authorized bundle
access; mount selection itself performs no host file access.

Filesystem metadata uses the same selected-route boundary. `stat`, `lstat`,
path predicates and `readlink` require `fs.read` together with the selected
mount's read grant before consulting metadata. A mounted miss stays a mounted
miss; it must never retry the host filesystem. Predicates may suppress ordinary
filesystem errors according to the Python contract, but must propagate an
authorization refusal. Descriptor metadata borrows the descriptor and does not
acquire an unrelated mount grant. Python facades delegate this admission to the
runtime so the exception can report the complete missing grant set in one call.
The [filesystem design](design/foundation/19_os-dir-fd-intrinsic-design.md)
records ownership, costs and the remaining conformance obligations.

The native printer shows a line of the program's own source without an
`fs.read` grant only if the bytes it read are those that the build compiled.
Otherwise it needs the grant. An explicit denial of `fs.read` wins.

## Using Capabilities in Code

In Molt-compiled code (or shims), you check for capabilities using the `molt.capabilities` module:

```python
from molt import capabilities


def my_handler():
    # Throws PermissionError if outbound connection authority is not granted.
    capabilities.require("net.connect")
    ...
```

## Build-Time Configuration

You grant capabilities during the `build` or `run` command:

```bash
# Granting network and environment access
molt build --capabilities net,env main.py
```

Alternatively, use a manifest file:

```json
{
  "allow": ["net", "time"],
  "deny": ["fs.write"],
  "effects": ["nondet"],
  "fs": {
    "read": ["/tmp/data"],
    "write": []
  },
  "packages": {
    "molt_test_pkg": {
      "allow": ["net"],
      "effects": ["nondet"]
    }
  }
}
```
`molt build --capabilities profile.json main.py`

Notes:
- `allow` accepts explicit capability tokens or built-in profiles (e.g. `net`, `fs`).
- Profiles expand first; `deny` then removes exact capabilities from the global allowlist.
- `effects` is an allowlist for package effect annotations.
- `packages` provides per-package allow/deny/effects. A package allowlist must be
  a subset of the resolved global allowlist; omission inherits the global set,
  while an explicit empty list grants none.
- Non-empty `fs.read`/`fs.write` entries request the corresponding broad
  permission. Path confinement is owned by virtual mounts and the host adapter;
  reducing a path list to a token does not itself create a filesystem sandbox.
- Capability tokens are namespace-extensible and syntax-validated so future
  platforms and ecosystem packages can add narrow tokens without editing a
  stale closed registry.

Tooling enforces capability/effect allowlists during `molt package` and `molt verify`.

## Memory and Resource Limits

A manifest's `[resources]` table describes memory, time, allocation, recursion
and operation-size settings. [`RESOURCE_CONTROLS.md`](RESOURCE_CONTROLS.md) owns
the schema, tracker behavior and enforcement limitations. The runtime environment
settings select that same configuration; they do not establish complete storage
coverage or one aggregate budget across threads.

Complete runtime enforcement is a V1.0 release blocker (V1-19). Native, WASM
and LLVM require evidence for their actual execution and host cells before
an enforcement or parity claim. Operating-system or engine limits must be
established independently for deployments that require hard bounds.

Developer/compiler RSS guards supervise build and test processes. Those guards
add no resource enforcement to the emitted program, and their measurements are
not evidence of a guest memory, time or recursion limit.

## Native vs WASM Parity

- **Native**: `molt-runtime` resolves the generated tier plus explicit grants and
  checks them at OS/runtime boundaries.
- **WASM**: the same generated tier identity and grants enter through the host
  environment; browser hosts default to the base tier. Target support
  and host-import admission remain separate from permission grants.

## Security & Verified Binaries

The capability manifest is canonically hashed and embedded into provenance.
Loading, semantic decoding, and digest verification use one immutable byte
snapshot, preventing a path mutation from mixing policy A with digest B. The
embedded `sha256:` field is an integrity checksum, not signer authentication;
artifact trust must come from the repository's signer/trust-policy authority.
