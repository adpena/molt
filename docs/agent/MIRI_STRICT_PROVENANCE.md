# Miri with strict provenance (HF-1649)

Status: the integrator accepted the object word on 2027-01-01. Its first slice, step 2
below, has not started. The cell is `rust.miri.strict-provenance` in
`tools/proof_plan.toml`.

The audit of 2026-07-10 called strict provenance inexpressible for Molt, because
an address that comes from C has no Rust pointer behind it. That is wrong. A C
pointer arrives as a pointer parameter, and it loses its provenance only when Molt
stores it as an integer. The cause is the storage type, and Molt owns that type.

## What is measured

On 56fe8345f1, ARM host, one test per process:

- `molt-lang-obj-model` passes 39 of 43 lib tests under strict and 42 of 43 under
  permissive provenance.
- Three strict failures are one line, `MoltObject::as_ptr`, the unboxing function.
- The fourth fails in both modes. It is a float test, not a pointer test:
  `2.0f64.powi(-24)` has no precision guarantee, and Miri adds an error on purpose.

Of the 3,880 exposed-provenance uses, 3,613 are one generated line: each attached
export turns its `__context: u64` into `&PyToken`. About 200 are written by hand.
The wider cost is not in those lines. About 9,600 lines declare object bits as `u64`,
and a `u64` cannot carry provenance from the box to the unbox.

## The recommended form

One type, `Word`, in `molt-codegen-abi`, replaces `u64` for an object word in Rust.
It is 8 bytes, aligned to 8, with the same bits as today.

| Pointer width | Inside | Box | Unbox |
| --- | --- | --- | --- |
| 64 | `*mut ()` | `map_addr` sets the tag | `map_addr` clears it |
| 32 (wasm32) | `u64`, as today | exposes the address | restores the pointer |

Floats and integers use `without_provenance`. The layout depends on the pointer
width, not on a target name. The constructors, `as_ptr` and `bits` are the only code
that sees it. Memory that compiled code reads does not change.

Strict provenance is therefore proven on 64-bit targets only. On 32-bit targets exactly
two functions use exposed provenance, box and unbox. A struct of two 32-bit halves would
carry the pointer there too, but it splits one `i64`: in a probe at `opt-level=s`, box grew
from 5 to 7 wasm instructions, unbox from 11 to 13 and a loop over integers from 49 to 57.

**One boundary, one rule.** A word enters or leaves Rust through its wire type:

- 64-bit: the wire type is `Word`. Compiled code passes an integer register, and the
  C ABIs Molt targets pass a pointer in the same register. No conversion exists.
- wasm32: the word is a `u64`, so the wire type is the word too.

Cross-language LTO joins both sides in one LLVM module, where compiled code declares
`i64` and Rust defines a pointer for the same parameter. LLVM does not inline through a
call whose type differs from the definition, so the two declarations are a second
fact. Compiled code gives way: its declarations come from the same export table, and
that table then says `ptr`. This holds before the first export with a `Word` lands.
Step 2 changes no export.

The context parameter is the same case. The export generator writes the wire type,
so its 3,613 lines stop being exposures on 64-bit targets in one edit.

Code that uses an address as a key calls `.addr()` and never turns it back. The maps of
the C-API bridge store `*mut PyObject`, not `usize`. A raw pointer is neither `Send`
nor `Sync`, so each type that holds a `Word` across threads must name its owner. Today
`u64` hides that question.
An atomic word is an `AtomicPtr` on 64-bit targets. wasm32 has no 64-bit atomic pointer
pair, and its free-threaded build is refused today, so a plain cell serves there.

### What Miri can then prove

On a 64-bit target, for each test it runs: no Rust read or write through a word leaves
its allocation, outlives it or breaks aliasing. Miri cannot prove compiled code, C code
or the two 32-bit functions.

### Cost

A probe with the real tag constants (rustc 1.100.0, `opt-level` 3 and s, static counts)
gives equal counts on aarch64 and x86-64 for box, tag test, unbox with a load and the loops
over a list, with two named gaps:

- **No stable pointer mask.** On aarch64 a lone unbox is 7 instructions, not 6.
  `map_addr` reaches LLVM as `p + (new - p)`. After the tag test LLVM adds a constant that
  aarch64 must load first, where `and` holds the 48-bit mask itself. A loop loads it once.
  `ptr::mask` is the exact operation and is not stable. When it is, unbox becomes
  `self.0.mask(POINTER_MASK as usize)`.
- **Two reads of one word.** An integer add that called `bits()` twice on a word grew by one
  instruction. Each call is a `ptrtoint`, and the second one stands between the two tag
  tests, so LLVM does not join them. Code reads `bits()` once per word, and the counts are
  equal: 17 on aarch64, 30 on x86-64.

The first slice counts executed instructions in the crate on ARM with callgrind, before and
after. It stops if a loop gains one in an iteration, or if a runtime entry gains more than
the one constant.

## Alternatives

| Form | What Miri proves | Why not |
| --- | --- | --- |
| `u64` word, exposed at the one box, restored at the one unbox | Permissive only. Miri guesses which allocation an address means | Strict stops at the first unbox. The real defects stay hidden |
| `u64` inside, pointers only at the ABI edge | Nothing about stored objects | Objects live in lists, fields and dicts, so the integer is the storage |
| An index into a handle table | Everything | A load and a lookup on each object access |
| A zero pointer tag: the word of a pointer is the pointer, and floats carry an offset | The same as `Word`, and unbox is free | It changes the tag ABI: the object layout constants in `runtime/runtime_abi.toml`, the box, unbox and tag tests of both backends, and each C header that reads a word |
| A union of `f64`, `u64` and a pointer | The same as `Word` | It needs `unsafe` at each read and hides the 32-bit split |

## Sources (read 2027-01-01)

- Rust `std::ptr`, "Strict Provenance" (MIT or Apache-2.0): keep a tagged pointer as a
  pointer, use `map_addr`, and use `AtomicPtr` for an atomic one.
- Miri README (MIT or Apache-2.0): strict stops at an integer-to-pointer cast;
  permissive misses bugs; imprecise float operations get a random error.
- "Type-safe NaN boxing in Rust", craftspider.github.io, and the `boxing` crate 0.1.2
  (MIT or Apache-2.0): a NaN-box with a pointer field. The author reports pointer round
  trips that pass strict Miri. Design reference only.
- `kataan` 0.0.3 on docs.rs: a NaN-box that holds integer handles (license not checked).

## Growth order

A crate enters the cell when its lib tests pass strict. No `allow`, no permissive
run and no skipped test makes a crate green.

1. Leaf crates: the 11 that pass with no change, and `molt-text-storage`, whose test of every
   Unicode scalar takes each 97th scalar under Miri.
2. `molt-lang-obj-model`: `Word`, its registries and the float test. With it, the
   integer-to-pointer cast of `molt-runtime-core` at `src/lib.rs:110`.
3. The context wire type: the export generator and `PyToken` in `molt-runtime-core`.
4. The satellite crates, smallest first: stringprep, regex, text, ipaddress, math,
   path, serial.
5. `molt-lang-cpython-abi`: bridge maps hold pointers. Its C helper
   `molt_capi_calloc` also stops Miri in both modes.
6. `molt-runtime`, one module at a time, storage before its readers.

The run of 2027-01-01 at e8a57c6df7 on the ARM host left these out. None has a skip
list: a crate is in the cell or out of it.

- `molt-runtime-regex`: one test of a possessive repeat does not end in 20 minutes.
- `molt-runtime-resource`: one test calls a C function that Miri does not have.
- `molt-runtime-platform`: five tests start a C compiler.
- `molt-runtime-core`: one test starts a process, and one meets the cast above.
- `molt-lang-obj-model`: the four failures above.

`molt-scalar` is in the cell with no test, so it proves nothing yet. The sweeps of random
words in `molt-codegen-abi` judge arithmetic, so Miri runs 200 words of each sweep and
the native test run keeps all 20,000. On the ARM host that took the crate from 486 s to
354 s, in a cell of 442 s with a limit of 600 s. One test owned
264 s of the rest: it searched the whole table of size classes for each size. It now
walks the table once and checks the same sizes. At 418378b403 on the same host the crate
takes 85 s and the cell 187 s.

The weekly hosted job still runs `molt-lang-obj-model` permissive. Delete that job when
step 2 lands.

## The cell

`tools/runtime_safety.py miri PACKAGE...` sets the Miri flags itself and ignores the
caller's. It first runs a planted failure, `miri_canary` in `molt-codegen-abi`: a
live, exposed address read back out of a word. Permissive Miri and a plain test run
both accept it. The command stops unless Miri refuses it with the strict report
(HF-1163). The canary shows that Miri runs and that strict mode is on. It does not
plant an aliasing or use-after-free fault.

## Rules from the audit of 2026-07-10

The findings of that audit are fixed. Git holds the full text. Three rules remain.

- **A.** Memory that C also writes sits in an `UnsafeCell`. Take its pointer with
  `get()`, never from a fresh `&` or `&mut`.
- **C.** Box a descriptor first, then take interior pointers from the raw pointer. A
  reference taken earlier dies at `Box::into_raw` (`src/api/buffer.rs`).
- **F.** A struct with pointers into itself moves and travels only by raw pointer. A new
  `&mut` to it ends the stored pointers.
