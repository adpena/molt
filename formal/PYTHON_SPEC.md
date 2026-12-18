# Molt executable Python specification

The [verified subset contract](../docs/spec/areas/compat/contracts/verified_subset_contract.md)
defines scope. This is an executable, growing specification of that contract,
not a new scope policy and not an implementation of unsupported Python. The
protocol exposes exact-integer divmod, pure expressions, and one typed cleanup rule. Unmodeled
behavior remains a spec or engineering obligation, not permission to reject
a program.

| Area | Semantic authority | Executed evidence on this branch | Not established |
| --- | --- | --- | --- |
| Exact integer floor division and remainder | [IntDivMod.lean](lean/MoltPython/Spec/IntDivMod.lean), [Python reference](https://docs.python.org/3.15/reference/expressions.html#binary-arithmetic-operations) | Signed quotient/remainder law, explicit zero divisor, CPython differential, proof that source and TIR models agree with the specification's projections, production SCCP constant-fold differential | Production dynamic lowering and runtime correspondence, exception message and timing, overloaded dispatch, floats |
| Exact binary64 `math.frexp` | [FloatFrexp.lean](lean/MoltPython/Spec/FloatFrexp.lean), [CPython `math_frexp_impl`](https://github.com/python/cpython/blob/v3.15.2/Modules/mathmodule.c), [differential witness](../tests/differential/stdlib/math_frexp_binary64.py) | Normalize normal and subnormal significands with the integer width rule. Check subnormal width bounds, signed zero and nonfinite passthrough, and exact binary64 mantissa and exponent against four CPython versions. | No conversion protocol or native/Wasm correspondence. Quiet NaN payloads are observed on the pinned host; signaling NaN is outside the wire observation. |
| Unordered `set.pop` | [SetPop.lean](lean/MoltPython/Spec/SetPop.lean), [CPython set pop](https://github.com/python/cpython/blob/v3.15.2/Objects/setobject.c), [differential witness](../tests/differential/basic/set_pop_unordered_observation.py) | Any resident exact integer may be returned; exactly that member is removed. Empty sets raise the checked `KeyError`. Lean checks one-member removal without assigning order. | Bucket choice, returned object identity, subclass/callback behavior and compiled native/Wasm evidence are separate. |
| Exact binary `expandtabs` | [BinaryExpandTabs.lean](lean/MoltPython/Spec/BinaryExpandTabs.lean), [CPython stringlib](https://github.com/python/cpython/blob/v3.15.2/Objects/stringlib/transmogrify.h), [differential witness](../tests/differential/basic/binary_expandtabs_columns.py) | Expand tabs by byte columns; only LF and CR reset, and nonpositive sizes remove tabs. Differential checks result kind, receiver bytes, and exact output. | Exact bytes and bytearray inputs, bounded explicit integer sizes only. Default and index dispatch, overflow, allocation/identity, and compiled native/Wasm evidence are separate. |
| Exact integer bit measures | [IntBitMeasures.lean](lean/MoltPython/Spec/IntBitMeasures.lean), [CPython integer methods](https://github.com/python/cpython/blob/v3.15.2/Objects/longobject.c), [differential witness](../tests/differential/basic/int_bit_measures.py) | Exact `int.bit_length()` and `int.bit_count()` from one magnitude traversal. Lean checks zero, sign invariance, count bounds and the minimal width law. | Subclass and descriptor admission, boolean receivers, and compiled native/Wasm evidence are separate. The reference wire limit is 256 bits; the arithmetic has no such bound. |
| Bounded exact integer factorial | [Factorial.lean](lean/MoltPython/Spec/Factorial.lean), [CPython factorial](https://github.com/python/cpython/blob/v3.15.2/Modules/mathintegermodule.c#L691-L727), [bounded witness](../tests/differential/stdlib/math_factorial_exact_bounded.py) | Lean checks zero, recurrence and positivity; CPython differential checks exact results through 256, negative errors, and separate LP64 positive overflow. | Object admission, large successful inputs, runtime width and native/Wasm correspondence are separate. |
| Exact integer ternary power | [ModularPower.lean](lean/MoltPython/Spec/ModularPower.lean), [CPython long_pow](https://github.com/python/cpython/blob/v3.15.2/Objects/longobject.c), [exact differential witness](../tests/differential/basic/modular_pow_arbitrary_precision.py) | Terminating executable reference for exact integer powers and inverses; zero-modulus precedence, unit modulus, inverse existence and Bézout identity, repeated-squaring correctness, and signed residue bounds checked in Lean; CPython witness crosses the machine-word boundary and covers boxed operands. The JSON adapter bounds each operand magnitude to 256 bits for reference tests. | No object dispatch or runtime correspondence proof; native and Wasm guest evidence pending |
| Python-defined power dispatch | [NumericDispatch.lean](lean/MoltPython/Spec/NumericDispatch.lean), [checker](tests/check_python_power_dispatch.py), [CPython data model](https://docs.python.org/3.14/reference/datamodel.html#object.__rpow__) | Plain-method binary and ternary invocation order, operand and modulus identity, return and exception identity; the ternary reflected route opens in Python 3.14 | Descriptors, reentrant mutation, mixed native slots, in-place power and compiled guest replay remain separate |
| Reflected class priority for Python numeric slots | [NumericDispatch.lean](lean/MoltPython/Spec/NumericDispatch.lean), [checker](tests/check_python_reflected_class_priority.py), [CPython slot wrapper](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c) | Shared optional class lookup, preference, nonboolean comparison result and owned lookup-reference cleanup; versioned true-ternary gate; identity-labeled callback-trace projection | Runtime correspondence, native and Wasm execution, visibility and identity across live slot mutation, mixed native slots |
| Reflected arithmetic after forward dispatch | [NumericDispatch.lean](lean/MoltPython/Spec/NumericDispatch.lean), [checker](tests/check_python_reflected_after_forward.py), [CPython slot wrapper](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c) | Entry admission plus live type equality after a decline, one reflected attempt, and terminal forward success or error; exact CPython traces and continuation decision | Runtime correspondence, mixed native slots and compiled native/Wasm results |
| Binary affix removal | [BinaryAffix.lean](lean/MoltPython/Spec/BinaryAffix.lean), [CPython bytes implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/bytesobject.c#L2432-L2502) | After argument admission, exact bytes reuse their receiver only on a no-op; subclasses return base values and bytearray copies. The model checks rejection before return, classification and result length. The [simple-buffer submodel](lean/MoltPython/Spec/BufferCustody.lean) additionally checks the request flags, modeled rejections and original exception identity, and release notification after accepted Python exporters. | Generic descriptor/exporter dispatch, reentrant lifetime, and compiled native/Wasm correspondence. |
| Pure expressions | Existing [source evaluator](lean/MoltPython/Semantics/EvalExpr.lean) exposed through a JSON adapter | CPython fixtures separated into behavior families; source-level only | Effects, actual exception classes for general expressions, production lowering |
| Discovery replay | [Discovery assurance](DISCOVERY_ASSURANCE.md) | Lean reachability and certificate theorem, native checker, CPython fixture graphs, Quint transition tests | Rust resolver correspondence or full Python import behavior |

Source semantics own externally observable outcomes. Typed IR semantics
consume the same definitions when the op has the same meaning; a
lowering theorem checks the boundary. ConstFold and SCCP already consume
the TIR evaluator, so they do not get independent integer rounding rules.
The older Option-valued models still erase the exception identity. Do not
use this agreement theorem as proof of the runtime exception path.

Quint owns protocol/state transitions and counterexamples, not copies of
the arithmetic. Its bounded cache model is not a second implementation
of the Lean reachability theorem: it tests edits and reuse across steps.
The CPython test harness is an independent oracle on controlled inputs,
not another semantic definition. Coverage claims must link these evidence
layers without claiming that one substitutes for another.

## Run the first slice

From `formal/lean`:

```sh
lake build python_spec
printf '%s\n' '{"version":1,"operation":"int.divmod","inputs":[[7,-3],[-7,3],[6,-3],[7,0]]}' > request.json
.lake/build/bin/python_spec request.json
python3 ../tests/check_python_spec.py .lake/build/bin/python_spec
```

Outputs are ordered like the inputs. Each is either a quotient/remainder
pair or the exception class. Invalid protocol versions, malformed requests,
and unmodeled operations are rejected as request errors, not Python exceptions.
This executable is for independent checking and development, not the
compiler's hot path.

The pinned [Broyojo model of CPython 3.15.2](https://github.com/Broyojo/python-formalization/blob/2f9a201ce72037e0fd374f21d588e81e46e99a28/lean/PyLean/LongObj/DivOps.lean)
is a useful comparison for digit-level division. This language-level model
uses Lean's standard integer lemmas rather than copying CPython's digit
representation or importing the upstream repository. The next useful
boundary is the real Rust constant and dynamic dispatch path, including
arbitrary-precision integers and zero-divisor behavior. Record the exact
Rust/backend revisions and keep proof checks separate from measured runtime
and compile-time improvements.

## Check the production constant-folding path

From the repository root, with the pinned Lean and Rust toolchains:

```sh
(cd formal/lean && lake build python_spec)
cargo build --locked -p molt-passes --example python_spec_sccp
python3 formal/tests/check_python_spec.py formal/lean/.lake/build/bin/python_spec \
  --sccp target/debug/examples/python_spec_sccp
```

The adapter invokes the same Rust SCCP pass the compiler uses, on a small
typed IR function per pair. It does not reimplement division or modify the
compiler. The differential first compares the reference executable with
CPython, then checks the Rust pass at its narrower i64 boundary. A zero
divisor must leave the operation in place, as must a quotient beyond i64.
The modulo result may still fold when representable. Deferral is not proof
that either backend raises the right exception at runtime. This additional
differential is opt-in and adds no work to production builds.

## Full-surface tracking

The scope and required release coordinates come from contract 0215 and
`config/verified_subset.toml`, not this status page. Its basic and stdlib
differential suites are the starting inventory of executable requirements;
a missing case is a test gap, not a scope exclusion. Map each admitted
behavior and version delta to a semantic rule and evidence. Keep these levels
separate: specified, executable, CPython-observed, checked through an actual
compiler stage, and verified on a built target. Multiple inputs against one
rule do not increase surface coverage.

| Family | Implemented here | Next assurance boundary |
| --- | --- | --- |
| Literals, truthiness, operators and comparisons | Pure expressions, exact built-ins on the exercised scalar cases | Mixed types, floating-point values, dispatch, exception taxonomy and timing |
| Conditions, boolean operators, chained comparisons | Pure expressions, rich comparison value flow, and Boolean selection and truth testing | General expression effects, statements, loop and control transfers |
| Sequences and subscription | List and tuple values, selected concatenation and subscripts; exact-list alias, append and shallow copy | General slices, mappings and sets, equality, lifetime and more mutations |
| Bindings, calls and objects | Exact shared cell bindings, empty reads, writes and deletion | General scope resolution, call binding, classes, descriptors and callbacks |
| Exceptions and cleanup | Exact integer divmod class, terminal finally outcome, and selected exception identities and links | Exception propagation, finally, with, iteration and generators |
| Imports and modules | Independent graph replay evidence | End-to-end resolver semantics, package state, version-dependent import behavior |
| Standard library, ABI and platform behavior | Not established here | Split by admitted suite, target, backend, and certificate obligation |
| Concurrency and lifetime | Not established by the Python oracle | Explicit interleavings and runtime traces; keep language and protocol claims separate |

`expression.eval` accepts tagged AST values rather than raw Python source,
and reuses the same Lean source evaluator used by the lowering proofs.
Use `formal/tests/check_python_expr_spec.py` with the native spec executable
for reproducible tests by family. Unmodeled syntax is rejected as a protocol
request; legacy evaluation failures are reported as `unclassified` and
must not be counted as typed exception coverage. The existing formal
proof-plan invocation with `--build` runs the expression, divmod, and cleanup tests.


### Comparison operand order

The same Lean chain rule drives pure evaluation and the
`expression.compare_trace` probe. Each reached operand is evaluated once,
and the cached right value becomes the next comparison’s left value.
The probe records entry order for supplied callbacks, including the prefix
observed before a false comparison or a failed operand. The Lean fuel
monotonicity theorem still applies; chain steps and operand recursion each
have a fuel bound. The CPython differential exercises actual chained
expressions with instrumented callbacks.

This models operand entry and Boolean results for admitted built-in
comparisons. It does not interpret arbitrary callbacks, rich comparison
objects, or dispatch exceptions. No native or Wasm product claim follows.
See the [Python language reference](https://docs.python.org/3.15/reference/expressions.html#comparisons).

### Rich comparison value flow

`expression.rich_compare` uses the same chain as built-in comparisons.
It observes the order of operand evaluation, the comparison actions, and
the truth tests on intermediate results. The chain returns a false-y
intermediate result that stops it or the last result without coercing either
to a Boolean. Lean proves that the last result needs no chain-internal
truth test. Actual CPython rich comparison methods confirm selected object
identity; the model represents the returned object by its probe label.

The probe does not implement rich dispatch, reflected methods,
`NotImplemented`, typed exceptions, or an enclosing condition's truth
conversion. The existing corpus test
[`compare_rich_result_passthrough.py`](../tests/differential/basic/compare_rich_result_passthrough.py)
is the separate native and Wasm witness.

### Boolean operand selection

The source evaluator and `expression.bool_trace` share the short-circuit
rule. Operands can have observable evaluation and truth tests. The selected
operand is returned unchanged, the final operand does not need a truth test,
and the trace records what was reached before a short circuit or failure.
Lean proves the final-operand rule. The CPython checker runs real chains
using objects with an observable `__bool__` and checks which original object
was returned; the Lean probe represents that selection by the operand label.
It does not model arbitrary callbacks, Python object identity, or typed
exceptions.

### Nested Boolean flow by Python version

`expression.bool_flow` tests nested Boolean expressions in value position
and as syntactic conditions for Python 3.12 through 3.15. It shares the flat
rule's selector and distinguishes returning a value from passing truth to
an enclosing condition. A nested Boolean value tested by its parent can
trigger an extra truth callback before Python 3.14. Lean proves that the
version rule does not change the Boolean-only syntactic-condition
computation, including its callback effects. Direct CPython witnesses
exercise both modes and both sides of the version boundary.

The probes do not model general call semantics, explicit comparison or
conditional-expression boundaries, or compiled product conformance.

### Inventory and next effect witnesses

Run `python3 formal/tests/python_spec_inventory.py --json` from the root.
This uses the existing verified-subset suite selector and coordinate policy.
It emits source digests, scope and source role, suite membership, and admitted
and expected-failure coordinates. Build profiles are listed separately. The
generated inventory is deliberately not a conformance receipt: a fixture
may exercise many behaviors, and neither presence nor an expected failure
establishes a proof. Keep individual spec observations linked to exact
fixture bytes when promoting them in the coverage map.

The current inventory also reads `formal/python_spec_observations.toml`.
It attaches known coverage-index lanes without excluding unindexed files.
Named obligations within a fixture are independent: the lexical-cell
fixture's read/write and finalizer publication ordering rules link to a
checker. Supplied closure tuples and code replacement remain open. Changed
fixture bytes mark those associations stale. The source links are not
proof, CPython or product receipts; the projection cannot establish
completion. Use `unclassified_equivalence_programs` to find admitted
programs that still need named observations. Do not interpret that count
as the number of uncovered language behaviors.

Start extending the existing source semantics against these admitted witnesses:

| Fixture | Observable behavior to model |
| --- | --- |
| [Boolean evaluation order](../tests/differential/basic/bool_short_circuit_order.py) | Lean covers operand selection and effect order through probes; run this admitted fixture on compiled native and Wasm |
| [Exception and finally precedence](../tests/differential/basic/try_except_finally_precedence.py) | Lean covers terminal control and fresh exception links; run the fixture on compiled native and Wasm |
| [Assignment aliasing](../tests/differential/basic/assignment_aliasing_mutability.py) | Lean covers exact-list shared locations and shallow copy; run the admitted fixture on compiled native and Wasm |
| [Closure cell protocol](../tests/differential/basic/closure_cell_protocol.py) | Preserve empty versus None, the identity of shared bindings, and the error when an empty cell is read |

These are worklist anchors, not language exclusions or claims that the
effectful behavior has been formalized. Use one typed outcome and state
model for the source evaluator instead of adding a second interpreter.

### Terminal cleanup rule

`control.finally` accepts a pair of typed exit tokens for each case and
returns whether cleanup was entered and the resulting exit. It gives normal
cleanup and abrupt cleanup different semantics, preserving or replacing
return, raise, break, and continue. Lean proves preservation, replacement,
and non-entry after divergence. The CPython differential executes real
try/finally blocks across all combinations of the five terminal cases.

This is a reusable statement rule, not a second interpreter or a complete
statement evaluator. Diagnostic warnings, handler dispatch, suspending
finalizers, state mutations, and compiler lowering
are separate obligations. See the
[Python language reference](https://docs.python.org/3.15/reference/compound_stmts.html#the-finally-clause).

### Exception identity and links in cleanup

`control.finally_exception` extends the same terminal cleanup rule. A
pending exception is active in preference to an exception handled by an
outer block. For a fresh exception raised during cleanup, Lean proves that
implicit chaining, an explicit cause, and `from None` each retain the
active exception as context. Cause and suppression are separate fields.
Normal cleanup or bare re-raise can preserve the original identity.

The differential checks CPython identity using `is`, not exception name
or message, and checks active state, context, cause and suppression. The
protocol models distinct exception identities and one-hop links, not a
general exception heap, traceback, context cycles, or a bare raise without
an active exception. Native/Wasm and independent compiled observer
evidence remain separate obligations.

### Handled exception state across generator resumption

`control.handled_activation` distinguishes handlers the activation owns
from the current caller's handled exception. A suspension saves only the
owned levels. Resumption supplies a new caller, but does not rewrite the
exception's original context. Lean proves resumed local priority and that
exiting the last local handler restores the current caller. CPython
witnesses use distinct exceptions of one class, ordinary callback
observers, and both one and two local handler levels.

[PEP 255](https://peps.python.org/pep-0255/) and
[PEP 342](https://peps.python.org/pep-0342/) specify the generator
suspension interface. Pinned CPython [generator entry](https://github.com/python/cpython/blob/v3.15.2/Objects/genobject.c#L238-L265)
and [topmost exception lookup](https://github.com/python/cpython/blob/v3.15.2/Python/errors.c#L108-L122)
give the handled-state details. Molt's
[Local Exception Execution design](../docs/design/foundation/exception_execution/design.md)
has an optimization obligation at that same observer edge. This rule
does not establish compiled observer equivalence, deferred publication
soundness for Molt, or asynchronous scheduling behavior.

### Mutable exact lists and aliases

`state.exact_list` separates name bindings, stable list identities, and
container contents. Assignment aliases an existing identity; append
updates only that location; a full shallow slice allocates a new outer
list with the same element references. Lean proves fresh copy identity,
preservation of copied references, visibility through aliases, and
noninterference for a different container. The checker observes real
Python list objects using `is`, including rebinding and a cycle.

Pinned [CPython list slice and copy source](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c#L674-L695)
uses a fresh outer object and retains its element references; the
[append implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c#L1185-L1192)
updates the receiver. This exact-list model does not cover subclass
dispatch, slicing with bounds or steps, garbage collection, or native
and Wasm compilation. The value-only source evaluator remains suitable
for observations that ignore object identity and writes.

### Exact lexical cells

`state.closure_cell` represents already resolved cell identities and
distinguishes an empty cell from a cell holding Python `None`. It proves
that publishing to a cell is visible through every binding to that
location and cannot change another cell. The probe checks descriptor
`ValueError`, free-variable `NameError`, and owner-local
`UnboundLocalError` separately, plus real nonlocal writes through
a function using the same exact cell. Owner-local reads use a live
local cell initialized to the same contents.

[PEP 227](https://peps.python.org/pep-0227/) and
[PEP 3104](https://peps.python.org/pep-3104/) establish nested scopes
and nonlocal rebinding. Pinned CPython [dereference bytecode](https://github.com/python/cpython/blob/v3.15.2/Python/bytecodes.c#L2226-L2251)
and [cell descriptors](https://github.com/python/cpython/blob/v3.15.2/Objects/cellobject.c)
give the observation rules. Molt lowers reads and writes through its
[local binding helpers](../src/molt/frontend/lowering/local_bindings.py)
and [cell runtime](../runtime/molt-runtime/src/object/cells.rs).
When replacing the last owned value, the release callback sees the new
contents and its reentrant write remains visible through aliases. Lean
proves that release receives the published store and owns the returned
state. The CPython trace checks both descriptor and nonlocal replacement
of a finalizable value. [CPython's cell setter](https://github.com/python/cpython/blob/v3.15.2/Include/internal/pycore_cell.h#L14-L31)
likewise swaps the slot before releasing the old value; Molt's
`cell_replace_value` uses the same ordering.

This model begins at the release boundary. It does not determine
reference-count eligibility, GC or free-threaded scheduling. Symbol-table
analysis, cell rich comparison, closure tuple validation, code replacement,
and compiled native and Wasm conformance remain open.

### Function argument binding

`call.bind` takes an already evaluated positional list and an ordered,
unique-key keyword list, alongside a function's normalized parameter
metadata. It covers positional-only, positional-or-keyword, keyword-only,
positional and keyword defaults, and residual `*args` and `**kwargs`.
A positional-only name does not consume a keyword with the same spelling;
that keyword may remain in `**kwargs`. Lean proves this exclusion in the
keyword partition, and the checker calls real CPython functions rather
than treating a signature helper as the oracle.

[PEP 570](https://peps.python.org/pep-0570/#semantic-corner-case),
[PEP 3102](https://peps.python.org/pep-3102/#function-calling-behavior)
and [CPython's frame initializer](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L1738)
establish the binding rules. The corresponding Molt runtime owner is
[frame binding](../runtime/molt-runtime/src/call/bind/frame_binding.rs).
The adapter uses exact integers for distinct argument observations; the
Lean binder is value-polymorphic. It reports the exception class, not
diagnostic text, and does not model expansion, evaluation order, live
metadata mutation, descriptor dispatch, or compiled conformance.

### Keyword mapping expansion

`call.expand_keywords` observes a one-key mapping protocol before slot
binding. For an overlapping key, a call rejects the keyword before
reading its value, while a display reads and installs the replacement
([PEP 448](https://peps.python.org/pep-0448/#specification)). Both
policies share one trace model. The probe invokes actual `**` syntax
and observes key lookup, key enumeration, value retrieval, and whether
the target ran.

For the modeled `AttributeError` path, the pinned 3.12 through 3.14
interpreters report `TypeError`. In 3.15.2 both sites recheck `keys`:
absence produces `TypeError`, presence preserves the original exception
object, and a different failure during the recheck retains the original
as context. See [3.14 display](https://github.com/python/cpython/blob/v3.14.10/Python/bytecodes.c#L1939-L1952),
[3.15 display](https://github.com/python/cpython/blob/v3.15.2/Python/bytecodes.c#L2398-L2415)
and [3.15 call error formatting](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L3224-L3253).

Molt's [mapping traversal](../runtime/molt-runtime/src/object/mapping_merge.rs)
reports failure to the caller. Its [display consumer](../runtime/molt-runtime/src/object/ops_dict.rs)
currently uses the original merge outcome to decide conversion rather than
running a second lookup. This is an open product conformance check, not
an observed compiled failure. Key iteration, arbitrary equality and
hashing, partially built destinations, and finalizer custody are separate.

### Positional iterable expansion

`call.expand_positionals` traces `target(*source)` and
`target(99, *source)` for one generic iterable. Iterator acquisition
comes first. When size callbacks are used, they run on the original
source rather than its returned iterator. A successful length suppresses
the hint. The checker observes fallback, rejected hint values, failure
identity, the exact iteration count and whether the target ran.

In the pinned 3.12 and 3.13 sources, single-star tuple conversion uses
the length hint. In 3.14 and 3.15 it consumes the iterator without
calling either size method. The explicit leading argument exercises list
extension, which still runs the size protocol in all four versions.
See [PEP 448](https://peps.python.org/pep-0448/),
[3.13 tuple conversion](https://github.com/python/cpython/blob/v3.13.18/Objects/abstract.c#L1909-L1937),
[3.14 tuple conversion](https://github.com/python/cpython/blob/v3.14.10/Objects/abstract.c#L1867-L1900),
and [3.15 list extension](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c#L1228-L1244).

Molt [materializes the single-star tuple](../src/molt/frontend/visitors/call_runtime_helpers.py)
before generic star handling. Its [tuple length-hint policy](../runtime/molt-runtime/src/object/iterable.rs)
owns the minor-version decision; the generic star path alone is not
evidence of a mismatch. Multiple stars, exact builtin fast paths,
ownership, finalizer timing and compiled conformance remain separate.

### Scheduling both expansion phases

`call.expand_mixed` composes the positional and keyword callback
models. In `f(*source(), **mapping())`, the source expression runs
first, but the mapping is evaluated and merged before the source is
iterated. In `f(99, *source(), **mapping())`, iteration runs first.
The first failed phase prevents the second phase and the function
body from running. The probes use two distinct exceptions to check
that this ordering changes the observable winner.

[CPython's call code generator](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L4150-L4200)
and [Molt's argument planner](../src/molt/compiler_analysis/python_call_arguments.py)
separate evaluation from materialization. This model covers one
mapping and one generic star, with or without a single literal
prefix, not all argument expression forms or compiled execution.

### Observable process exit

`process.exit` distinguishes normal shutdown from immediate exit. The
normal model runs successful callbacks in reverse registration order,
then discharges known output obligations. An obligation can be created
by an exit callback, so an empty list **before** callbacks does not
justify skipping the drain. Lean proves that skipping the modeled output
drain agrees with running it exactly when its post-callback list is empty.
An immediate exit preserves already visible output and skips the modeled
callbacks and pending output.

The checker uses child processes so a finalizer, a suspended generator, or
a buffered file over descriptor 1 can emit after the main code returns.
It checks output lines, empty stderr and exit status for these cases. The
separate buffered file need not be flushed by the first standard-stream
flush. [CPython lifecycle](https://github.com/python/cpython/blob/v3.15.2/Python/pylifecycle.c#L2210-L2328),
[atexit rules](https://docs.python.org/3/library/atexit.html), and
[immediate exit](https://docs.python.org/3/library/os.html#os._exit) govern
the reference behavior. Molt's [runtime lifecycle](../runtime/molt-runtime/src/state/runtime_state.rs)
and [process teardown](../runtime/molt-runtime/src/state/lifecycle.rs)
own product transitions. The four [main branch witnesses](https://github.com/adpena/molt/commit/435dbac03250ef3214bb548349494b431724720d)
are separate from this source-level projection.

The pending list is a projection of already known output obligations
in their observed order. It does not establish an ordering for arbitrary
object finalizers or infer reachability. GC, worker shutdown and embedded teardown are not modeled.

`process.exit_result` checks the separate status and diagnostic boundary
for an uncaught `SystemExit`. No argument value gives status 0, a
bounded nonnegative integer gives that status, and a printable ASCII
message gives status 1 and a stderr line. An exit callback's exception is
reported without replacing the requested status or skipping the next
callback. A failing flush of either standard output stream changes the
parent-visible status to 120. The checker installs an explicit
`sys.unraisablehook`; its trace distinguishes a stdout flush failure
from the quiet stderr flush failure without asserting the format of the
default traceback. It checks all combinations, including a string
message preceding the cleanup error. Lean proves the exact condition
for changing a status other than 120.

See [top-level CPython exception handling](https://github.com/python/cpython/blob/v3.15.2/Python/pythonrun.c#L564-L635),
[the lifecycle flush](https://github.com/python/cpython/blob/v3.15.2/Python/pylifecycle.c#L1887-L1918),
and [the sys.exit contract](https://docs.python.org/3.15/library/sys.html#sys.exit).
This checks a bounded Linux subprocess projection, not general
exception rendering or arbitrary payloads, an interpreter embedding,
or runtime behavior in a generated Molt program.

### Flagging a conformance difference

Use the relevant PEPs and the corresponding pinned CPython source to
establish Python behavior. Use Molt's own source, target policy and tests
to establish what Molt promises and does. If they differ, preserve the
version-specific evidence rather than treating an inferred result,
downstream article, or expected failure as the language contract.

The executable formal checks fail on the first differing observation
and emit a `MOLT_CONFORMANCE_DIVERGENCE` JSON line. Set
`MOLT_CONFORMANCE_EVIDENCE_DIR` to also retain an atomic JSON receipt per
difference and `MOLT_CONFORMANCE_REVISION` to the verified candidate
commit in the run. The receipt identifies the CPython version, candidate
binary hash, operation, exact case, and expected and observed outcomes.
A protocol error or nonzero child exit is not reported as a semantic
mismatch. Classify `lean_spec` and `rust_sccp` separately; success or
failure in either does not establish compiled target conformance.

For compiled Molt, use the current guarded `tests/molt_diff.py` with
`--evidence-dir` to retain its existing summary, JSONL and process log.
Triage the first wrong result using the fixture bytes, target, backend,
revision and CPython version; a build failure before output supplies no
observed semantic result. Keep the evidence with the regression or
tracked issue; do not suppress a mismatch to make a gate green.

### Bounded materialized comprehension effects

`comprehension.materialized` projects a synchronous list, set or dictionary
comprehension with one loop, an observable filter, and an assignment expression
in the value. It observes the outer iterable expression using the enclosing
binding, the iteration and filter callbacks, dictionary key before value,
the enclosing binding after normal or exceptional exit, and the most recent
successful assignment expression. The bounded custom iterator observes two
acquisitions on CPython 3.13, one on 3.12, 3.14 and 3.15, and a separate failure
at the second acquisition on 3.13. The pinned [3.13.18 compiler](https://github.com/python/cpython/blob/v3.13.18/Python/compile.c#L5500-L5509)
acquires before pushing the comprehension state, and its
[generator emitter](https://github.com/python/cpython/blob/v3.13.18/Python/compile.c#L5103-L5107)
acquires again before entering the loop. A callback failure preserves the exception
object, skips later callbacks and does not undo earlier assignments. Result
values in this finite model are unique exact integers; it does not model
hashing, equality, duplicate dictionary keys, or insertion failure.

[PEP 709](https://peps.python.org/pep-0709/) gives the enclosing-frame and
temporary-binding boundary. The Lean model separates the saved home from the
temporary slot and published effects, and proves that the value step cannot run
after a failing dictionary key within that model. The independent checker
executes real comprehension expressions, with instrumented iterator, filter,
key and value callbacks, against the pinned CPython minors. The observed
filter-failure projection maps to the existing differential fixture; generator
expressions in that fixture are a distinct open obligation.

The Molt frontend's `_emit_materialized_comprehension` obtains the outer
iterator before `_comprehension_scope`; `_emit_comprehension_generators`
assigns the temporary loop slot before filters, and the closing path in
`local_bindings.py` restores frame homes. This is a source-level linkage, not
a lowering theorem or compiled conformance result. Nested binding cells,
unbound outer locals, async suspension and destruction timing remain separate.

`comprehension.generator` instead separates construction from resumption.
The outer iterable and the first custom iterator acquisition run eagerly.
On pinned CPython 3.13, the second acquisition occurs on the first resume,
not at construction or after a close before first resume. The model covers
an empty or single-item iterator, filter and value effects, close before or
after first resume, and repeated exhaustion. It distinguishes true iterator
exhaustion from a filter's `StopIteration`, which reaches the caller as
`RuntimeError` with the original exception as cause
([PEP 479](https://peps.python.org/pep-0479/)). Lean checks that resuming the
closed state cannot perform any callback. Throw/send, external mutation,
destruction, async protocols, and arbitrary nested loops are outside this
projection. No generated native or Wasm behavior is established here.

For the generic generator-expression witness, Molt's frontend emits
`ITER_NEW` in the enclosing function and resumes the saved iterator with
`ITER_NEXT` in the poll function. The iteration runtime's generic advance
uses the `__next__` slot, not a reacquisition of the iterator. The observed
frontend shape therefore lacks the second acquisition on the 3.13 route.
This is a source/IR lead for a version-specific product check, not a report
that an emitted program was executed.

`comprehension.chain` extends the observation to a bounded two-clause
list, generator expression or mixed async generator expression. On pinned
CPython 3.13 each generic synchronous comprehension clause reacquires its
prepared iterator before stepping. It consumes the returned iterator, which
need not be the initial iterator. An async outer clause does not repeat
`__aiter__`, even when its synchronous inner clause reacquires. The checker
separately observes successful identity-preserving and replacement acquisitions,
the original exception object, and values already yielded before an inner
failure. A failed materialization returns no collection. The version rule is
shared with the single-clause models. See CPython 3.13's
[generic synchronous clause](https://github.com/python/cpython/blob/v3.13.18/Python/compile.c#L5066-L5107)
and [async clause](https://github.com/python/cpython/blob/v3.13.18/Python/compile.c#L5182-L5204).
The syntactically optimized singleton clause, arbitrary nesting, mixed async
materialization, cancellation and frame-local identity are not part of this
operation. Reference tests do not establish compiled behavior.

### Synchronous generator control

`generator.control` models a bounded generator activation with two yields,
a return payload, a finally suite, and three `GeneratorExit` handlers. It
checks `next`, `send(None)`, `send(value)`, throw of an existing exception
instance, and close, across input sequences and final exhaustion. Rejecting
a non-None first send leaves the activation unstarted. A yielded value from
a close handler does not escape: close raises `RuntimeError`, with the
generator still suspended. A subsequent resume may finish normally. Lean
checks that closed activations never execute additional body effects. A return
from a handler is the public close result starting in Python 3.13; Python
3.12 returns None. See [CPython's close method](https://docs.python.org/3.13/reference/expressions.html#generator.close).
The Molt runtime already branches by target version for that return result.
This source observation and reference replay do not establish compiled
parity. Delegation, async control, reentry and finalizer lifetime are separate.

### Delegation to generic iterators

`generator.delegation` projects a bounded synchronous `yield from` over a
non-generator iterator. It observes one iterator acquisition, `next` versus
`send(None)` versus `send(value)`, optional `send`, `throw` and `close`
methods, yielded and returned values, forwarding of the original exception,
and finally order. Exhaustion resumes the outer generator with the payload
from the delegate's `StopIteration`. An absent `send` raises AttributeError;
an absent `throw` propagates the original injected exception. A delegate's
`close` return is discarded; its error is not. The theorem constrains the
projection after delegation ends, not arbitrary iterator or compiler code.

Authoritative references: [PEP 380](https://peps.python.org/pep-0380/) and
[CPython delegation tests](https://github.com/python/cpython/blob/v3.15.2/Lib/test/test_yield_from.py).
A non-None send to a generic iterator first resolves its ordinary `send`
attribute. A descriptor can bind the method, finish delegation by raising
`StopIteration(value)`, or supply a failure before any call. A noncallable
result is a TypeError. `send(None)` instead uses `next` without resolving
`send`, and a completed delegate is not reentered. The executable checker
projects these effects in the existing delegation machine. Chained
delegates and subgenerator finalization remain separate.

The [current frontend](https://github.com/adpena/molt/blob/e328f6519751ad15dd76b046d282c0d9b2fa4259/src/molt/frontend/visitors/async_gen.py#L690-L712)
still emits a TypeError for every non-None send to a non-generator in this
lowering. This is a source and emitted-IR finding, not an end-to-end guest
result. Run `check_python_delegation.py` with each supported CPython minor
to reproduce the reference checks.

### Async generator awaitable ownership

`generator.async_awaitable` distinguishes constructing a protocol awaitable
from driving it, and the generator's state from the separately spent
awaitable. Within a bounded two-yield body, `__anext__`, `asend`, `athrow`
and `aclose` each construct without running the body. The first drive
delivers its value, exception or cleanup effects. Reusing the same
awaitable raises the corresponding RuntimeError without touching the
generator. A fresh non-None `asend` spends its awaitable but leaves its
generator unstarted. Closing an already closed generator and throwing
into it are separate from iteration exhaustion.

The Lean theorem constrains spent awaitables in this projection, and
the CPython checker compares callbacks, exception identity, completion,
and frame closure. [PEP 525](https://peps.python.org/pep-0525/) and
[CPython's generator implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/genobject.c)
ground the distinction. This projection omits an internal `await` with
pending work, concurrent ownership, scheduling and shutdown hooks.

[The Quint custody model](quint/molt_async_generator_custody.qnt) adds
competition across an internal suspension without duplicating the Lean
Python outcomes. Its owner/spent invariants are checked by the normal
Quint gate. The deterministic trace parks one awaitable, refuses a
competing awaitable, resumes the owner and checks that its rival stays
spent even after release. Reproduce the independent CPython comparison
from the repository root:

```sh
quint run formal/quint/molt_async_generator_custody.qnt \
  --step=contendedStep --invariant=Inv --max-steps=4 --max-samples=1 \
  --n-threads=1 --seed=1 --backend=rust --out-itf=/tmp/custody-{seq}.itf.json
python3 formal/tests/check_async_generator_custody.py /tmp/custody-0.itf.json
```

The checker observes all four competing awaitable constructors. This
bounded projection does not establish compiled runtime or scheduler
conformance, cancellation, or asynchronous generator finalization.

`generator.async_cancellation` observes delivery of one
[task cancellation](https://docs.python.org/3.15/library/asyncio-task.html#asyncio.Task.cancel)
while an async generator's child coroutine awaits a pending Future.
Child cleanup precedes the generator's handler. The handler may
propagate the same exception, yield a recovery value, or raise a new
exception with the cancellation as its context. The checker compares
the cancelled flags, frame state, cancellation message payload and
the order of cleanup. The theorem checks that the projected generator
cleanup runs once across delivery and explicit close. This projection
does not model concurrent cancellation, shielding, event-loop
scheduling choices or shutdown hooks.

`generator.async_finalization` distinguishes creating an awaitable
from running the generator body. All four constructors initialize
the hooks once, retain the original finalizer (including an absent
finalizer), and propagate the original exception if the firstiter
callback raises. Replacing thread hooks later does not change the
captured finalizer. Explicitly closed or exhausted generators do not
invoke it at destruction. The checker compares fresh and suspended
destruction, synchronous cleanup by the test finalizer or by default,
and the original receiver identity. The Lean theorem excludes drop
effects after either terminal outcome within this projection.

Authorities: [PEP 525](https://peps.python.org/pep-0525/) and
[CPython's generator implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/genobject.c).
This does not specify unawaited-method warnings, interpreter shutdown,
resurrection, event-loop finalizer scheduling, or collection of cycles.

### Exception group partitioning

`exception.group_partition` models `split` and `subgroup` on bounded
nested trees of exact built-in exception groups. A class selector or a
simple observable predicate may match the whole subtree. Otherwise the
model keeps the members in order, prunes empty branches, and chooses
`ExceptionGroup` whenever a derived group has only ordinary exceptions.
It distinguishes a reused group from a derived group and preserves
individual leaf identities. The Lean proofs rule out empty derived
groups and visiting children after a complete match, within the modeled
projection. The CPython checker additionally tests the exact traceback,
cause and context objects and equal, separately copied notes on derived
groups. See [PEP 654](https://peps.python.org/pep-0654/) and the
[built-in exception group reference](https://docs.python.org/3.15/library/exceptions.html#exception-groups).

This does not cover custom `derive` methods, selectors that throw or
mutate state, traceback construction, or `except*` reintegration.

`exception.group_reintegration` reuses the same tree partitioner for
two ordered `except*` clauses. A naked reraise and an unhandled leaf
are projected back into their original tree positions. An explicit
raise of the matched subgroup is a separate branch, as is a new
exception raised by a handler. New branches are in handler order
before the original residual. The checker observes subgroup identity
for explicit raises, original leaf identity, and a new exception's
context. This bounded model does not specify arbitrary changes to
traceback, cause or context, custom group subclasses, or naked inputs
that were not originally exception groups. See
[PEP 654, raising and reraising](https://peps.python.org/pep-0654/#raising-and-reraising-exceptions-in-an-except-block).

`exception.group_naked` covers a single exception that was not an
exception group before `except*`. A matching clause sees an anonymous
one-member group retaining the original leaf; bare and explicit raises
in this case propagate the same wrapper. A missed clause propagates the
original unchanged. A group class as a selector is rejected and the
TypeError retains the original as context. A new handler exception
retains the wrapper as context instead. The checker compares exact built-in
ordinary and base-only branches, not arbitrary subclass matching.

`exception.group_split_dispatch` covers the boundary between a whole-group
`except*` match and a partial match that invokes the group's `split` override.
A whole match preserves the group and bypasses the override. In a partial
match the original group is active inside the callback and the matched group
is active inside the handler. The bounded model delegates partitioning back to
the shared tree fold. It accepts exact tuples with at least two items,
ignores extra items, and rejects short tuples, non-tuples and tuple subclasses.
Callback exceptions and result-validation errors retain the original group
as context. The proof obligations cover bypass on whole matches and ignoring
extra tuple items. See [CPython 3.15.2's dispatch](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L2144-L2222).

The reference witness is
`formal/tests/exceptiongroup_except_star_split_override.py`.
It remains outside the product differential corpus until the product
dispatch is verified. Source inspection found a direct tree partition at
Molt's runtime match boundary, without the virtual call; that is not by
itself an observed compiled mismatch. Arbitrary overridden branch results,
custom `derive` behavior and traceback construction remain open.

`exception.group_selector_custody` models two ordered selectors on bounded
naked, flat, and nested exception trees. The original is active during the
first selector. A matching handler installs its group as active; later
selectors observe the most recent match even when the residual is empty.
A later selector still runs and validates with no residual, but a valid
selector then enters no handler. Rejected selector values and raised
selector exceptions terminate dispatch with the active exception as
context. The model reuses the shared partition operation and does not
specify arbitrary dynamic matcher code or asynchronous frame switching.
The checker records observable selector/handler order, active and raised
identity, and residual leaf labels. See [CPython's CHECK_EG_MATCH](https://github.com/python/cpython/blob/v3.15.2/Python/bytecodes.c#L3137-L3159).

### Synchronous context-manager lifecycle

`context.manager_lifecycle` models a single synchronous `with` with an
attribute target. Both type-bound special-method lookups happen before
calling enter: pinned CPython 3.12 and 3.13 look up enter first; 3.14 and
3.15 look up exit first. A failed lookup or enter call does not call exit.
Once entered, failures in target binding and the body reach the saved exit
with the same exception, type, traceback and active-exception identity.
Rebinding the exit method during entry does not replace the saved callback.
Normal and return exits receive three Nones and do not test the truth of
the result. Exceptional exits test truth only after a successful exit
call; replacement errors from either call keep the original as context.
See [PEP 343](https://peps.python.org/pep-0343/) for the underlying
protected-region and cleanup rules; the executable checker pins the
version-specific observable lookup order.

The model proves that an already-failing first lookup stops lookup and
that normal exit never consults a throwing truth conversion. It leaves
multi-manager unwind, async enter/exit, break/continue, and generalized
descriptor semantics to separate observations. These reference traces do
not claim native or Wasm conformance.

`context.manager_stack` composes the same exit disposition with a stack of
two synchronous managers. Acquire outer first, admit the manager only after
successful entry, and bind its target inside protection. Unwind inner first
and pass the actual pending value to each outer exit. Suppressing an inner
failure leaves no pending exception for the outer callback; replacing it
passes the new identity and keeps its context chain. The checker observes
callback order, triples, active state and two-level context identity. The
model proves a failing entry never adds the failed manager to the unwind
stack. Independent manager expression evaluation and asynchronous cleanup
are not modeled here.

`context.async_manager_lifecycle` reuses context lookup order and exit
decisions for a single async manager. It checks type-only descriptor
lookup even when instance attributes shadow the names, and whether
entry completes before target binding or admission to cleanup. A failure
while calling or awaiting entry does not call exit. Target/body failure
uses the cached exit callback, and the actual exception remains active
while awaiting exit. Only the awaited result of a successful exceptional
exit is truth-tested; ordinary return is not suppressed. The checker
manually drives one real suspension at each modeled await boundary.
Task cancellation, competing event-loop work and nested async acquisition
remain distinct cases. See [PEP 492](https://peps.python.org/pep-0492/#asynchronous-context-managers-and-async-with).

`context.async_cancel` checks one manually injected cancellation at a
suspended async entry, body, or exit. Cancellation during entry never
acquires cleanup; cancellation in the body reaches exit as the same
exception and may be suppressed or replaced using the shared exit rule.
Cancellation inside exit skips truth testing and escapes with the
previous failure as its context, even though the newly thrown value
has no context yet at delivery to the suspended awaitable. The model
proves that cancelled entry or exit does not consult the exit result.
The oracle drives a real CPython coroutine with `throw` on the desired
suspension. This is not a scheduler, repeated cancellation, or
`asyncio.Task.cancel` conformance claim.

`asyncio.cancelled_observers` covers sequential observations of a completed
cancelled Task or Future from outside any exception handler. A Task
hands the original propagated cancellation to its first observer
(`await`, `result()`, or `exception()`) exactly once. After that it
creates a new exception without a message on each observation. A cancelled
plain Future creates fresh exceptions on every read, retaining its original
message, including false-valued messages that are not None. Lean proves
that transfer clears the stored error and no observer can recover it
from the fallback state. The reference uses the real CPython event loop
and all four-observer orders. It does not cover simultaneous observers,
repeated requests, uncancel, or cancellation during normal task return.
See [CPython cancellation ownership](https://github.com/python/cpython/blob/v3.15.2/Modules/_asynciomodule.c#L672-L689).

`context.async_task_cancel` drives the same cleanup transitions through
one actual CPython event-loop `Task.cancel("cancel")` instead of manual
coroutine injection. Each entry, body, or exit checkpoint waits on an
explicit future gate. The checker observes request acceptance, delivered
message and identity, context, and terminal task counters. A suppressed
body cancellation can finish normally but still records one request;
only an escaping cancellation marks this task cancelled. This models
one accepted request around these gates, not arbitrary event-loop
scheduling, repeated requests, or uncancel.

`state.context_token` models exact `ContextVar.set` and `reset` with two
distinct context and variable identities. A token records the previous
binding (including its absence); resetting it restores that binding
rather than unwinding a stack. A rejected ownership check neither
consumes the token nor mutates its context. The used check takes
precedence over both ownership checks. The oracle observes the old
value, exact variable identity, each attempted reset, and the mappings
after every operation. Lean proves rejection is inert and a successful
write leaves all other contexts unchanged. Scheduler leases remain a separate surface.
See [PEP 567](https://peps.python.org/pep-0567/#contextvars-token) and
[CPython's reset implementation](https://github.com/python/cpython/blob/v3.15.2/Python/context.c#L390-L423).

The same `state.context_token` state also admits a fresh copy of one
of the contexts. The copy inherits the bindings at capture time, but
subsequent writes and resets act on its own identity. Tokens from
neither side can reset the other, even while the mappings are equal.
Lean proves the copy captures the source binding and cannot move
token ownership. This does not specify persistent trie layout,
physical iterator root lifetimes, or runtime costs.

The same state exposes `iter(context)`, `keys()`, `values()` and
`items()` at a saved snapshot. Replacing or removing a binding, or
copying a context, does not revise the bindings an existing iterator
will consume. Repeated full drains stay empty. The checker ignores
hash traversal order and uses distinct variable identities, not their
equal names. The proofs establish that writes and copies leave saved
logical observers intact, not that a runtime allocation is kept alive
or released at a particular point. Iterator partial advancement and
reentrant equality remain distinct.
See [CPython context mapping accessors](https://github.com/python/cpython/blob/v3.15.2/Python/context.c#L553-L729).

`state.context_token_manager` applies the existing single-use reset to
the Token context-manager API. Python 3.12 and 3.13 reject `with token`
before the body. On 3.14 and 3.15, entry returns the same token, even
for a used token or one from a different context. The body executes
before those failures can occur at cleanup. Successful exit restores
the old binding and never suppresses a body exception. An invalid
exit replaces a body exception and keeps it as context; a wrong-context
exit leaves the original token available to its owner. The oracle
uses actual `with` syntax and compares exception identity, context,
bindings and a subsequent reset. Molt's native method registration
gates these two methods on a target minor of at least 14 and delegates
exit to its existing reset implementation.
See [CPython's token methods](https://github.com/python/cpython/blob/v3.15.2/Python/context.c#L1224-L1266).

`state.context_run` covers nested single-threaded Context activation.
Reentry rejects any still-active Context, not just the current one,
before calling the submitted callback. The caller's Context is
restored whether the callback returns or raises, and former
activations can be entered again. Lean proves rejection and
predecessor restoration for arbitrary stacks. The executable oracle
observes actual sentinels, argument and return identity, exception
identity and context, and whether switching Context preserves a
caller-handled exception. It does not model concurrent entry,
allocation failure, callback binding errors, or scheduler leases.
See [PEP 567](https://peps.python.org/pep-0567/#contextvars-context)
and [CPython's Context.run](https://github.com/python/cpython/blob/v3.15.2/Python/context.c#L737-L761).

`object.descriptor_read` models generic instance reads, not arbitrary
`__getattribute__` overrides or reads on the class object. The nearest
class definition is selected before looking at descriptor slots. A
definition with a getter and a set or delete slot precedes the
instance dictionary; a descriptor without read power cannot preempt
that dictionary. A failing getter can reach `__getattr__` only for an
`AttributeError`. The oracle checks actual receiver and owner identity
and changes the descriptor type's set slot between reads, so a stale
classification fails observably. Lean proves first-definition
selection and the two precedence rules. This is not a claim that
every dynamic mutation is admitted by Molt, or a proof of its caches.
See [CPython generic lookup](https://github.com/python/cpython/blob/v3.15.2/Objects/object.c)
and [CPython attribute fallback](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c).

`compiler.field_receipt` is a conservative candidate contract for
Molt's inferred instance-field read, not a new Python operation.
A receipt names the class lifetime identity, actual field name,
layout slot, and the relevant facts for every class in MRO order.
It requires the default getattribute, no getattr, and no class
binding of the field. An actual instance dictionary, an unset
word or an absent offset still falls through. Lean proves agreement
with the modeled generic direct-read path for admitted receipts,
and that an unrelated namespace edit preserves the projected key.
Synthetic controls compare the candidate with an epoch-only
invalidation rule and reject changes to relevant ancestors, address
reuse, custom hooks, field name, shape or layout. No production
epoch was removed. A runtime implementation would need cheap
mutation-side dependency maintenance; reproducing the MRO walks
on each hit would defeat the purpose.
See [Molt's inferred field cache](https://github.com/adpena/molt/blob/bee2b730831203868292da9c68bd6e9ea7e3da2f/runtime/molt-runtime/src/builtins/attributes/field_sites.rs).

`object.class_descriptor_read` extends the same descriptor decision
and fallback model to reads on a class. A metaclass data descriptor
takes priority over the class hierarchy. Otherwise the nearest
definition in the class hierarchy takes priority over the metaclass.
A getter found in the class hierarchy receives `None` and the actual
requested class, even when it was inherited. A metaclass getter
receives the requested class and its metaclass. Lean proves both
precedence rules; the oracle checks actual receiver and owner identity
and distinguishes missing attributes from descriptor failures.
This does not model writes, explicit metaclass getattribute
overrides, `super`, or namespace lookups during class creation.
See [CPython class attribute reads](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L6184-L6283).

`object.descriptor_write` shares descriptor ownership and nearest-class
selection with the read model. Generic instance assignment and deletion
ask the owning descriptor first, even if the instance dictionary already
holds the key. A descriptor that owns mutations but lacks the requested
setter or deleter raises instead of falling back. An admitted callback
may explicitly update the dictionary; that side effect survives even
if the callback raises. The oracle calls the actual generic
`object.__setattr__` and `object.__delattr__` methods and checks callback
receiver/value identity, the returned result, and the underlying
dictionary. Custom mutation hooks, metaclass writes, and object release
order are outside this model.
See [CPython generic mutation](https://github.com/python/cpython/blob/v3.15.2/Objects/object.c#L1893-L1994).

`object.class_hooks` covers the default class constructor's
`__set_name__`, `__init_subclass__` and decorator order. The
`__set_name__` traversal sees its original ordered snapshot, even
when a callback adds, replaces or removes a live class attribute.
An instance-only decoy does not become a special method. A failing
name hook stops the remaining hooks and adds a note to the same
exception; a failing subclass hook stops decoration and does not
add the name-hook note. The oracle checks exact owner and keyword
identity and confirms that setting a descriptor on an already
created class is not another automatic name hook. Lean proves the
snapshot fold stops at its first failing callback. Custom metaclass
construction and arbitrary namespace mappings are separate.
See [PEP 487](https://peps.python.org/pep-0487/) and
[CPython's name hook traversal](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L11609-L11642).

`object.class_bases` observes PEP 560 base replacement before class
namespace preparation. Actual types do not call an entries hook.
Non-type bases look up the hook on the object, including an instance
binding, and each hook sees the same original tuple. Empty tuples omit
a base, and a non-tuple result or a raising hook prevents later hooks,
namespace preparation, and the body. The selected metaclass sees the
resolved tuple; when it differs from the original, the original
tuple is made available at namespace publication. Lean proves
that failure stops later replacement work and that an actual type
adds no hook effects. The oracle checks the identity of both tuples
at their observation boundaries. Metaclass conflicts, a non-type
without an entries hook, and non-type results within a tuple are
not modeled.
See [PEP 560](https://peps.python.org/pep-0560/#mro-entries)
and [CPython class building](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c#L25-L233).

`object.class_cell` observes the prepared namespace and compiler-created
`__class__` cell. A raising prepare hook or a non-mapping result stops
before the body; a raising body stops before metaclass construction.
A successful body writes the original cell through the namespace,
and the method closure observes that same object. Returning a class
with the original cell empty is a `RuntimeError`, even if a different
cell was populated. Filling the original with another class is a
`TypeError`. The oracle checks a real dict subclass and actual class
syntax with and without a closure requirement. Lean proves replacement
cannot satisfy the original-cell check. Arbitrary mapping objects,
class namespace cells distinct from `__classcell__`, and general
`super` dispatch are omitted.
See [PEP 3135](https://peps.python.org/pep-3135/)
and [CPython class construction](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c#L173-L228).

The same class cell operation also covers an explicit metaclass
return that is not a type. It binds that object as the class
statement's result without requiring the original cell to be
populated. A failure from returning a real type with an empty
original cell remains distinct. This check describes the class
body boundary, not the behavior of decorators taking that object.

`object.class_annotations` separates eager class annotations on Python
3.12 and 3.13 from deferred evaluation on 3.14 and 3.15. For the
annotated assignment in this model, forwarding the original class
dictionary cell makes the evaluator see the final class namespace.
Dropping or replacing that cell leaves the original evaluator attached
to the prepared mapping instead. Changing one mapping does not act
like changing the other. The first successful ordinary annotation
read retains its dictionary; direct `__annotate__(1)` calls see the
current binding and do not establish that cached identity. A lookup
error before a successful read leaves evaluation retryable. The
oracle distinguishes mapping identity, value, exceptions and cache
identity. This does not cover annotation formats other than value,
stored descriptors, type alias scopes, or cache setter/deleter effects.
See [PEP 649](https://peps.python.org/pep-0649/) and
[PEP 749](https://peps.python.org/pep-0749/).

`stdlib.bisect_protocol` checks generic sequences and fixed integer
ordering for the four bisection operations. Through 3.14, the
negative lower bound is rejected after upper-bound conversion and,
for an insertion, after calling the needle's key. From 3.15 it is
rejected in the lower-bound converter. The length default and the
explicit `hi=-1` both ask for length. Sequence admission is still
required when the search window is empty; a negative upper bound
below `-1` does not ask for length. When length is requested, its
callback can install or remove the indexing slot before admission.
Item-only receivers can be searched with explicit bounds, an exact
dict and a mapping proxy do not supply the sequence slot, and a
Python dict subtype with an item method can supply it. The oracle
records actual index conversion, length, item, key, and insertion
calls and whether a failure is the original callback exception. The model
does not cover arbitrary comparison hooks or every native-width
bound, and no arbitrary-size binary-search proof is claimed.
See [CPython's bisection implementation](https://github.com/python/cpython/blob/v3.15.2/Modules/_bisectmodule.c).
Molt's [current sequence-slot regression](https://github.com/adpena/molt/blob/4af9132eb904544b641d4ecc52d4375293a3b5ae/tests/differential/stdlib/bisect_sequence_protocol.py)
is on a newer main than the inventory snapshot. Its landing records
native and LLVM results; this model does not supply Wasm results.

### Retained weak reference operations

`stdlib.weakref_observation` models a retained `weakref.ref` across direct
referent release. It keeps wrapper identity separate from referent identity:
live equality and inequality preserve the referent's actual rich comparison
result (or the original error), while comparison after either referent dies
uses only wrapper identity. Hashing caches the first successful result on the
wrapper; hashing failure does not fill that cache, and a first hash after death
raises `TypeError`. The executable cases observe the comparison and hash
callbacks, their results, and whether retained callbacks see an already
cleared reference. Lean proves that an already cached hash performs no callback
and does not depend on referent liveness, and that an initial failure leaves
the cache empty. The CPython source authority is `Objects/weakrefobject.c`
at the tested 3.12 through 3.15 patch tags.

This operation does not model proxy comparison, weak containers, reference
construction or reuse, cyclic collection, resurrection, re-entrant hooks, or
free-threaded scheduling. The source association covers only the hash
observation within the broader constructor fixture. No Rust or generated
native/Wasm conformance claim follows from this model.


### Observation value types

The differential comparator preserves wire value types recursively. A Boolean
is not an integer, an integer is not a float, and negative floating zero is
not positive floating zero. Dictionary key order is not part of the wire
format; any order that Python exposes must be encoded by the relevant
observation in a list. Comparisons against an incorrect value of another type
produce the same source and binary bound divergence receipt as other
behavioral mismatches.

### Reference comparison receipts in the inventory

The bisect and retained weak reference checkers can emit successful reference
comparison receipts into `MOLT_CONFORMANCE_EVIDENCE_DIR` after their semantic
and protocol controls pass. Each record carries the actual interpreter and
model executable digests, input and output batch digests, case count, and
source digests for the selected model, oracle, checker, and shared boundary.

Pass `--reference-evidence-dir DIR` to `formal/tests/python_spec_inventory.py`
to attach matching records. Only a current fixture association with an
explicitly named operation can receive the reference result. A changed fixture
blocks the association; a changed checker or model makes the reference receipt
stale. To be labeled `exact_fixture`, a receipt must explicitly identify
one executed fixture bound by its captured execution digest, verified at
receipt emission. Additional
differential sources can be dependencies, not extra executed fixtures.
Legacy and model-only receipts are labeled `model_only`; the coordinate
inventory reports fixture-bound references separately. These local records
are not signed artifacts, and do not establish compiled Molt behavior.
Proof, host runtime, and compiled target receipts remain distinct.

### Weak proxy comparison and hashing

`stdlib.weakref_proxy` extends the same weak reference model with mixed
reference/proxy observations. A direct reference's equality and inequality
slot can compare two live referents, returning the original rich result.
Infix comparison is directional: a dead proxy can return unequal for
`ref == proxy` without raising, while `proxy == ref` raises before invoking
the referent's comparison. The controls distinguish direct `__lt__` returning
`NotImplemented` from infix ordering fallback and its possible dead-proxy
error. These cases have distinct referents and one defined user comparison
per tested operator, not arbitrary reflected methods or subclass dispatch.

Neither ordinary nor callable weak proxies are hashable in the pinned
CPython implementations. The model never enters the target's hash hook,
including while the target is alive. The oracle verifies both proxy types
before and after referent death. Neither this model nor its exact CPython
comparison records verify compiled Molt. The existing proxy fixture is
linked only to the live plain field read and immediate bound method call.
The executable rule also covers expired proxies, which raise before
touching the referent. The fixture observes neither expired access, hashing,
nor mixed comparison. Retained bound methods and arbitrary descriptors are
outside this rule.

### Binary percent payload admission

The executable `expression.bytes_percent_payload` operation covers the
binary `%b` and `%s` conversion of stored bytes, `__bytes__` results, and
buffer fallback. Physical bytes or bytearray storage bypasses both hooks.
If `__bytes__` raises, the model preserves that exception and does not
acquire a fallback buffer. A successful fallback releases its buffer
even when precision is zero. This compares a bounded set of payload,
callback, exception identity, and output-container observations against
pinned CPython. Other conversions, diagnostics text, mapping, and advanced
buffer cases are not represented. No compiled Molt evidence is attached.

### Import-from missing-name diagnostics

`import.from_metadata` begins after a receiver has been selected. The CPython
oracle runs the actual `IMPORT_FROM` opcode against an authored receiver;
it supplies that receiver through an import hook to isolate loader traffic.
On 3.12 a string `__file__` supplies the path, and failures when probing the
initialization flag are cleared. On the tested 3.13 through 3.15 versions,
an absent `__spec__` differs from `__spec__ = None`. Location-bearing origin
metadata can precede the module file, and errors raised by metadata
callbacks propagate without losing identity.

The selected name and current module name are separate model values. Lean
proves that a metadata callback updating the latter cannot change the former.
A string subclass may affect diagnostic rendering while the original object
is retained in `ImportError.path`; the oracle verifies both, without calling
the formatting hook again to report the underlying string. The reports check
the exact diagnostic, typed fields, and callback order. Full import
resolution, shadowing, unusual name quoting and lone-surrogate storage are
separate. This is not whole-fixture or compiled native/Wasm evidence.

`import.from_resolution` checks the earlier lookup in the same formal owner.
A direct attribute or hook result short circuits the module-name fetch. An
`AttributeError` permits fallback, but a different hook error preserves the
original exception. A child cache entry of `None` is a present value, not an
absent entry. The checker covers string, absent, nonstring, and failing
`__name__` probes and observes that 3.12 clears a non-attribute name error
that later versions propagate. It does not model import search or arbitrary
`sys.modules` replacement as a supported Molt operation.

### Context manager special-method acquisition

`context.special_lookup` uses the existing context lifecycle model's
versioned lookup order. It adds the distinction between an absent method and
a descriptor that raises `AttributeError` (the original exception escapes),
a different descriptor exception, and a descriptor that returns a
noncallable. Both acquisitions finish before entry is called; a noncallable
exit is not attempted until after a successful body. A failing enter never
calls the retained exit. A class change in enter does not replace the exit
that was already bound. The oracle sets instance shadows and a metaclass
interceptor and confirms neither participates in this lookup.

The exact current main `with_special_lookup_order.py` fixture also observes
the order and missing-method messages. It is not on this formal branch at
the source pin, so this model does not claim a formal-to-fixture association
or a compiled target result. Exceptional body and nested unwind remain in
the existing lifecycle operations.

The same operation also accepts an asynchronous context manager scenario. It
uses the shared version rule and descriptor-binding path, substituting
`__aenter__` and `__aexit__` in the protocol. A truly missing async method
raises the context-protocol `TypeError`, not a generic attribute error. An
`AttributeError` raised inside an existing descriptor still escapes unchanged.
This admission check complements, rather than repeats, the await and
cancellation observations in the async lifecycle model.

### Finalized frame-home join receipts

`tir.frame_home_receipt` checks a proposed unowned scalar frame-home join
after the forward analysis has settled. It requires the exact ordered
structural edge identities, normal arrivals, one `I64`, `F64`, or `Bool`
type, and refcount-free facts for each binding. A joined predecessor must
already have that same qualified type. A pending, unknown, or unbound
arrival is not a publishable value. Ownership-bearing scalar representations
and exceptional edges remain outside this recipe.

Lean proves that a successful check preserves the exact original value IDs
and that indexing the recipe names the value carried on that edge. This
verifies receipt shape and replay, not the compiler's fixed point,
transitive custody of unverified predecessor receipts, dominance, layout,
or whether a new parameter is optimal or necessary. The source boundary
is `HomeBindings::analyze` and `join_witness` in the Molt TIR pass. Synthetic
controls distinguish normal and exceptional arrivals, incomplete or
duplicate edge identity, nested type disagreement, owned representations,
and order. No compiler output, runtime speedup or Python compatibility
claim follows from this checker, and it does not emit CPython receipts.

One retained integration replay consumes a recipe emitted by the actual
Rust host optimizer unit test on the versioned loop exit, not a Python
reimplementation of the planner. The two original incoming value IDs
are 10 and 20 in structural edge order. The recipe fixture records the
exact Rust source pin and test adapter digest; the Lean checks run its
retained bytes on every integrated spec check. It is a historical
test-only replay, not evidence for every build, a gate on production
inlining, a generated guest run, or a speed measurement.

### Exact dictionary key retention and insertion order

`dict.key_identity` observes actual exact dictionaries with two retained
entries and independent selected key probes. A replacement with an equal but
distinct key retains the original key object and its insertion position.
Deletion followed by another insertion appends the supplied key object, not
the removed original. Lean proves the modeled value update preserves every
entry identity and the order of the entries. The reference checks direct
assignment, indexing, `get`, `setdefault`, `pop`, and deletion followed by
insertion. It distinguishes key identity, equality, unequal hash collisions,
and an unrelated hash.

The hook trace is specific to the authored table shape and pinned CPython
implementations, not a promise about arbitrary collision layouts or hash
probe counts. For the pure failing hooks in these cases, the original
exception escapes and no new key or value is installed. A missing pop or
subscript carries the requested key in `KeyError.args[0]` by identity.
Callbacks which mutate the dictionary, subclass `__missing__`, resize races,
and general table behavior are outside this observation. The existing
plain-key fixture is associated only with insertion order, not all of these
key and hook observations. No compiled Molt target is claimed.

`dict.missing` shares the ordered dictionary model. Only an absent subscription
can consult the subclass's class-defined hook; a normal attribute lookup or
instance binding is not used. The hook may return without inserting, explicitly
insert a different value, or propagate the same exception. The four-version
CPython checker also distinguishes a noncallable descriptor and confirms that
`get`, `pop`, `setdefault`, and membership do not consult the hook. Lean proves
the dispatch guard; descriptor code and compiled Molt parity are separate.

`dict.reentrant` checks a controlled collision whose equality callback can
update the resident value, remove an unrelated or compared key, clear the
mapping, or install a different colliding key. A successful comparison of a
removed key is discarded without re-hashing the query. If the callback raises,
its original exception and completed mutations survive, with no outer write.
The probes do not establish behavior for arbitrary nested callbacks, resizing
or destruction. The authoritative CPython lookup checks the key storage and
compared key after rich comparison before accepting its result
(`Objects/dictobject.c`, including `compare_generic` in v3.15.2).

`dict.iterator` observes exact dicts and their keys, values and items views over
retained cursors, live value writes, deletes, insertion and controlled table
repacking. An observed size fault persists even across subsequent pulls;
ordinary retirement and the forward keys-changed failure make later pulls
stop. In the exact observed releases 3.13.18, 3.14.10 and 3.15.2, the reverse
path also rejects an extra remaining key and retires if a repack makes the
saved position invalid. The 3.12.16 reverse oracle preserves the older
behavior. These observations refer to those four pinned CPython patch
releases, not all maintenance versions. The model does not cover concurrent
free-threaded mutation, arbitrary table layouts, or hint overflow.

`buffer.custody` distinguishes an alias of a view, a separately releasable
slice/cast/clone of a shared backing, and a true export that holds a source
view live and blocks its release. Releasing one view does not release another
view's backing pin; a blocked release leaves all ownership untouched.
Concrete bytearray, array and BytesIO owners become growable after the last
active lease is gone. The probes cover explicit release, repeated release,
and retained value reads; [PEP 688](https://peps.python.org/pep-0688/) and
[pinned CPython](https://github.com/python/cpython/blob/v3.15.2/Objects/memoryobject.c#L1109-L1145)
provide the protocol and implementation reference. User-defined release
callbacks, tensor shape/stride math, and native export ABI remain separate.

`buffer.hooks` reuses the lease transitions to observe a [PEP 688](https://peps.python.org/pep-0688/)
exporter's actual acquisition and retirement. A callback is not eligible on a
blocked release or an already-retired state; after the final lease retires,
the callback sees that change and receives the same view the Python exporter
returned. The exact four CPython references report a raising release callback
through `sys.unraisablehook`, preserving exception identity while the release
returns normally. Independently retained exporter views keep their own pin.
See [memoryview retirement](https://github.com/python/cpython/blob/v3.15.2/Objects/memoryobject.c#L1109-L1145)
and [Python buffer release slot](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L11586-L11630).

`buffer.release_origin` covers the direct built-in `__release_buffer__` call,
independent of automatic Python callback notification. The receiver must
match the live buffer descriptor's exporter, not the most recently created
intermediate view. A retained slice/clone can share that exporter; cloning an
ordinary memoryview does not turn that view into an exporter. Wrong exporter,
already released, and non-view inputs never release another live view.
Probes cover concrete bytearray, array and memoryview on all four pins, not
arbitrary C-exported descriptors or user overrides of the method.
[CPython's built-in wrapper](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L10468-L10499)
is the source for receiver checking.

`buffer.acquire` observes construction with a Python exporter. A bound
descriptor sees the actual instance; an instance-only override or ordinary
attribute interception is not the protocol. CPython passes the full read-only
flags to the accepted method. A returned live view can acquire a lease;
a non-view or already released view fails without a release notification.
Exceptions raised by binding or acquisition retain their original identity.
The canonical differential fixture `memoryview_acquire_protocol.py` supplies
these observations to the checker and is also available to compiled parity
runs. The former separate reference helper is not needed. Only the
controlled cases are observed here; all flags, validation order for
extension descriptors, and read/write transfers are outside this operation.

`buffer.strided_write` separates one-dimensional byte geometry from lease
ownership. It normalizes signed bounds, composes slices by indices, snapshots
the source before assigning, and rejects a length mismatch without editing
the destination. Lean also checks that writing existing slots cannot alter
the backing extent. The reference compares overlapping and independent
sources, reverse and nonunit strides, empty and clipped bounds. It does not
cover other item formats, multidimensional indexing, C stride descriptors,
or zero-step error reporting. See [CPython's memoryview copy](https://github.com/python/cpython/blob/v3.15.2/Objects/memoryobject.c#L345-L475)
and [view assignment](https://github.com/python/cpython/blob/v3.15.2/Objects/memoryobject.c#L2723-L2825).

The same operation observes release from a slice bound's `__index__` callback.
Bounds are evaluated in step, start, stop order. A read slice already retains
the backing when the callback releases its source, so the owner cannot grow
during the callback. A write does not create a derived destination view: the
callback can grow the owner, and assignment then rejects the released
destination without writing. In either route, a callback that raises keeps its
original exception and stops evaluation of subsequent bounds. These cases
cover bytearray-backed read and write slices on the four pinned CPython
versions, not arbitrary exporter code or compiled Molt behavior. See
[CPython's slice unpacking](https://github.com/python/cpython/blob/v3.15.2/Objects/sliceobject.c)
and [memoryview slice creation](https://github.com/python/cpython/blob/v3.15.2/Objects/memoryobject.c#L2696-L2704).

`buffer.view_values` reuses the same slice positions to compare logical shapes
and typed elements rather than raw storage bytes. The executable domain covers
live integer views with formats B, b, H, q and Q, one-byte bytes elements with
format c, and bounded contiguous rank-two B views. One-dimensional containment
checks a typed element, not a byte subsequence. Floating formats, released
views, indirect buffers, arbitrary exporters and native extension ABI behavior
are outside these cases. The reference is the [CPython memoryview
implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/memoryobject.c).

When every modeled destination byte is disjoint from every source byte, the
same module proves streaming agrees with a snapshot. That is an optimization
obligation, not a claim that Rust currently uses it. Before using it for native
memory, the runtime would still need valid byte extents, stable leases and a
conservative no-overlap check. Unproved or overlapping layouts must retain
snapshot-equivalent semantics.

`object.optional_attribute` observes property lookup through required
`getattr`, default-bearing `getattr`, and `hasattr`. Only a real
`AttributeError` (including a subclass) permits fallback or gets suppressed
by the optional observer. The fallback sees the ambient handled exception,
not the descriptor's miss; if it fails, that failure keeps its identity and
original ambient context. The default is returned by identity, and
`hasattr` reports presence without truth-testing the found value.
[CPython's optional accessor](https://github.com/python/cpython/blob/v3.15.2/Objects/object.c#L1393-L1450)
and [fallback slot](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L11091-L11160)
are the reference. Module hooks and synthetic error metadata are separate.

`object.fallback_capture` separates the fallback selected at lookup entry
from class edits performed by an executing getter. The current lookup still
calls its original fallback on a miss, including when the getter replaced
or removed it. A fallback installed during a lookup without one is visible
only to a later lookup. A returned value or non-attribute failure calls no
fallback. These are observable obligations for descriptor caches and direct
field paths. See [CPython's fallback slot](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L11091-L11160).

`call.captured_defaults` uses the same argument binder after modeling what
a captured call reads live. Selecting the function before the arguments
does not freeze its default values. Arguments can rebind the module name or
edit the retained function. Rebinding the name changes later lookups, not
the selected object. Replacing that object’s `__code__` during argument
evaluation changes the body but leaves the retained object’s positional and
keyword defaults in place. This models same-signature replacement; a new
signature or closure shape is a separate boundary. Physical keyword default lookup ignores a dict subclass's Python
item override. A callback that replaces the mapping can return the first
key's old value while the next keyword parameter reads the replacement.
The model distinguishes explicit keywords, positional completion and an
alternate callable. Arbitrary signature changes and native callable ABI
remain outside this operation. See [the CPython binder](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L1914-L1965)
and [the current Molt compiled fixture](https://github.com/adpena/molt/blob/e328f6519751ad15dd76b046d282c0d9b2fa4259/tests/differential/basic/captured_function_defaults.py).
That fixture entered main after this formal branch's inventory base and is
not silently added to the older mapped inventory.

The [bounded pending-observer model](quint/molt_pending_observer.qnt) owns
queue and safepoint custody, not Python error selection. A foreign publisher
may finish before or after native detachment. Only an attached main thread
at a marked observation or a backedge can consume work; a plain observer
does not drain the queue. The model checks queue order, no duplicate
execution and refusal when the queue is full. Its finite capacity and
bounded simulation do not prove scheduling liveness or actual machine code.

The exact [CPython C fixture](https://github.com/adpena/molt/tree/e328f6519751ad15dd76b046d282c0d9b2fa4259/tests/fixtures/pending_call_probe)
was built against each oracle interpreter's own headers and native linker.
It distinguishes an ordinary finally replacement from a queued callback
replacement, which retains the prior Python exception as context. The
separate native-thread witness reports two callbacks after actual backedges
and checks retained operands across Python callbacks and an original error.
These are CPython observations on the four pins, not Molt native or Wasm
execution evidence. They anchor the simulator; the simulator does not
duplicate exception chaining or dictate a particular CPython polling instant
within the admitted interval.

`control.delivered_finally` composes an *already delivered* callback error
with the existing statement-exit and exception-link model. The adapter does
not enqueue, poll or choose a thread; the Quint model is the separate
authority for bounded custody. A delivered fresh exception retains the
original pending exception as context, just as the ordinary explicit
replacement does. Competing final errors are outside this two-case witness.
The optional `check_python_pending_observer.py` uses a locally compiled,
version-matched CPython fixture instead of prescribing callbacks from a
synthetic transcript. It is separate from the compiler-independent
Python-spec checker because it requires the matching C extension.

### Mapping pattern key admission

`pattern.mapping_keys` distinguishes a real mapping from a class that merely
supplies indexing and `get`. The pinned [PEP 634 mapping rules](https://peps.python.org/pep-0634/#mapping-patterns)
admit mapping proxies and declared mappings as well as dictionaries. For two
required keys, the [CPython lowering](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L6250-L6301)
checks length before resolving the dotted key values. It resolves both keys
before acquiring the two-argument getter, then checks for duplicates and
materializes the values before evaluating the subpatterns. A miss at the
first key stops lookup; an equal later key raises without a second getter
call if the first lookup succeeded. The checker covers custom getters and
dict overrides, not arbitrary equality, mapping registration changes, or
rest copying. Callback order here is an observation of the pinned CPython
source, not an extra promise added to the PEP.

The [value custody fixture](../tests/differential/basic/match_mapping_value_custody.py)
extends this same operation to three and four distinct acquired values.
A missing or throwing later getter, or a duplicate resolved key, releases
earlier values in reverse acquisition order before any comparison. A getter
exception retains identity. After successful acquisition comparisons release
each encountered value in order. A failed comparison releases the unused
suffix in forward order without comparing it. The model uses exact string key
identities and fresh values that have no other owner. It does not model
arbitrary hash/equality reentry, traceback-owned values, or guest finalizers.
[CPython's key helper](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L440-L518)
is the source boundary for partial-result ownership and referral to subpatterns.
When a bound getter has no other owner, the missing and error exits have
different cleanup sequences: a missing key drops the partial results before
the getter, while a throwing hash drops the getter first. The hash error
retains exception identity and does not call the getter for that key. On
success the getter is dropped before the first subpattern comparison.
These bounded traces do not claim arbitrary hash or destructor reentry.

The [Molt frontend](https://github.com/adpena/molt/blob/4af9132eb904544b641d4ecc52d4375293a3b5ae/src/molt/frontend/visitors/pattern_match.py#L272-L339)
currently admits dictionaries and emits storage-level gets interleaved
with subpatterns. Actual frontend IR confirms this path on all four target
minors. Native and Wasm execution of the new cases is not yet recorded.

`pattern.collection_marker` is the shared admission model for mapping and
sequence patterns. Ordinary ABC relationships are separate from the
mutually exclusive pattern marker: a receiver can satisfy both ABCs and
still match only one pattern family. New virtual registrations can replace
the marker on an existing hierarchy, while duplicate registrations do
not. A descendant already carrying the requested marker stops that
branch of propagation; newly created children inherit their parent's
marker. The model checks one bounded lineage rather than arbitrary
multiple inheritance or concurrent mutation.
See [CPython ABC registration](https://github.com/python/cpython/blob/v3.15.2/Modules/_abc.c#L552-L608)
and [recursive flag publication](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L6532-L6572).

The [class namespace declaration witness](../tests/differential/basic/match_collection_marker_declaration.py)
is part of the same operation. ABC initialization pops the exact namespace
entry, ignores non-exact integers, rejects an explicit declaration with both
bits, and propagates conversion overflow. An opposite single declared bit can
coexist with an already inherited bit, making both empty patterns match.
Virtual registration, which replaces the mask, is distinct. These bounded
observations do not establish Molt runtime or generated pattern behavior.

Molt's [current ABC registration](https://github.com/adpena/molt/blob/4af9132eb904544b641d4ecc52d4375293a3b5ae/runtime/molt-runtime/src/builtins/abc.rs#L1072-L1105)
records the virtual relationship but does not publish these pattern flags.
Its current frontend also uses separate builtin type checks for mapping
and sequence patterns. These are source observations, separate from
end-to-end match execution.

`pattern.mapping_rest` checks the separate rest-copy stage. It runs only
after the required keys and subpatterns succeed; a rest-only pattern does
not ask for length or call `get`. The pinned CPython path copies the live
mapping through its keys and item protocol and then removes the matched
keys. A getter that deletes a matched key can therefore cause `KeyError`
after the copy. A copy callback may fail earlier with the original error.
Rest values are copied in mapping order; the model covers this bounded
case, not arbitrary key equality or duplicate enumeration.
See [CPython's rest lowering](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L6299-L6348).
The current Molt lowering's default-bearing pop is a source-level
discrepancy with the strict delete; this does not report a guest run.

The pinned [3.15 dictionary update opcode](https://github.com/python/cpython/blob/v3.15.2/Python/bytecodes.c#L2608-L2635)
uses the same versioned copy boundary for dictionary display and pattern
rest. The 3.12–3.14 paths convert a copying AttributeError to TypeError
without resolving keys again. In 3.15 the second keys lookup restores the
original error on presence, converts it on absence, or raises the new
error with the original as its context. It does not call a second getter.
The paired [copy fixture](../tests/differential/basic/match_mapping_rest_copy_attribute.py)
also checks that unmatched patterns skip copying. This is the pinned
reference outcome, not a guest parity claim.

`pattern.sequence_unpack` checks the extraction phase after pattern
admission. On the pinned CPython versions, a fixed pattern and a pattern
that captures the starred portion unpack via iteration. A length report
does not guarantee that unpacking will succeed; iterator errors preserve
identity, and mismatched unpack counts raise ValueError. An ignored star
can instead select the needed endpoints by index, reading a live length
after an earlier item callback. All-wildcard patterns do not extract items.
The checker covers four bounded forms with a list subtype, not arbitrary
nested patterns or a new contract for callback counts.
See [CPython's sequence-pattern lowering](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L6485-L6553).
Current Molt frontend IR instead indexes fixed matches and extracts ignored
items in the all-wildcard case; these are IR observations, not guest runs.

The [fixed output custody witness](../tests/differential/basic/match_fixed_sequence_output_custody.py)
adds ownership events to that same operation. With a fresh iterator value at
each position, successful unpack completes before comparisons and each position's
value is released at its own pattern step. Too many values release the rejected
extra item, then the already acquired outputs in reverse order. Length mismatch
does not acquire the iterator. This bounded evidence does not certify guest
lifetime behavior or the general effect of iterator-owned finalizers.

The [fixed comparison custody witness](../tests/differential/basic/match_fixed_comparison_suffix_custody.py)
separates comparison failure from acquisition failure. After completed unpack,
a rejecting Python comparison observes finalization of the compared value before
unvisited positions. The throwing Python comparison observes finalization of
unvisited positions first. Its traceback can retain the compared value, so this
is not evidence that the VM releases the compared value last. The bounded oracle
uses literal comparison at the first or middle position; it does not cover C
comparisons or nested captures.

The [nested child subject witness](../tests/differential/basic/match_nested_fixed_subject_custody.py)
uses a separately finalizable child sequence and fresh item values. A child
length rejection drops the child without calling its iterator. After successful
child extraction, the child subject finalizes before the inner comparison on
all three outcomes. Python comparison can still retain the compared item in a
traceback. This is a distinct ownership transfer, not evidence of general
nested capture semantics or a verified Molt release path.

`sequence.starred_unpack` checks prefix and remainder custody shared by
assignment and captured-star patterns. The subject supplies an iterator,
which is advanced for the fixed prefix before list materialization.
The remainder list reacquires iteration from that iterator and asks
the original iterator for its hint at the new offset. If reacquisition
returns a different iterator, that iterator supplies the tail while the
original still supplies the hint. Fixed unpack has no list or hint stage.
An early prefix stop skips the hint, and callback failures preserve their
identity. The bounded oracle exercises both source forms and a star-only
pattern. See [CPython's unpack helper](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L2358-L2453).

`pattern.class_attributes` checks the attribute batch after the instance
test. A keyword-only match skips `__match_args__`. A positional match
retains one exact tuple even when an attribute callback replaces it on
the class, and consumed names must be exact strings. A duplicate is
rejected when reached, before reading that attribute again. A missing
attribute makes the pattern miss; other lookup errors keep their identity.
Attributes are collected before checking the literal subpattern: a later
missing attribute or lookup failure suppresses the earlier comparison,
including an overloaded equality callback. The mixed and positional
oracles observe the lookup and comparison events separately. The
inherited built-in match-self rule applies only when `__match_args__`
is absent. A class takes that trait from its selected physical base even
when a custom MRO hides the base. An ephemeral positional tuple is released
after positional extraction and before keyword extraction or comparison;
a positional miss or exception releases it without running a keyword getter.
The oracle observes release through an otherwise unused tuple element. These
bounded cases do not model arbitrary metaclass lookup or recursive class
patterns. See [CPython's class-match helper](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L562-L663).
Molt's frontend currently tests tuple/string membership rather than exact
types at this boundary; that is a source/IR finding, not a guest result.

`pattern.class_admission` checks the preceding boundary. An operand for a
class pattern must actually be a class. A tuple of classes or an instance
that offers `__instancecheck__` is not accepted, even if ordinary
`isinstance` would accept it. Exact subjects skip the metaclass instance hook;
the virtual path calls it and tests its result before touching attributes.
Only positional patterns look up `__match_args__`; AttributeError from
that lookup means absence after fallback, but unrelated lookup errors keep
their identity. The same class attribute staging rule then continues.
The oracle covers a custom metaclass and its lookup fallback, not arbitrary
instance recursion or exact type layout. See [CPython's class match entry](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c#L562-L604).

`pattern.capture_publication` composes successful pattern bindings with the
existing lexical-cell publication rule. For an OR pattern, the first arm
sets the binding order and the arm that matches supplies the values by name.
Old-value finalizers can observe each newly published binding and can
replace that binding before the next store. The guard runs after the
stores and sees such writes; a false guard does not roll back the captures.
A guard can mutate a capture itself or raise its original exception.
The oracle starts at successful extraction and a releasable previous
binding; it does not constrain partial failure or arbitrary finalizer
eligibility. See [CPython OR binding reconciliation](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L6349-L6469) and [publication before guard](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c#L6624-L6643).

`tuple.slice_identity` checks inherited tuple slicing on both an exact
tuple and a subclass with visible iteration and length hooks. Slice
index callbacks run in step, start, stop order; zero or a callback error
prevents later conversion, and the original callback error escapes.
The position calculation is shared with the buffer slice model. A normalized full forward slice of a nonempty exact tuple reuses the
receiver. An empty slice returns the canonical empty tuple, so any valid
slice of an exact empty receiver aliases it, including reverse and
nonunit slices. An inherited tuple-subclass slice produces a base tuple
without calling its iteration or length override. Gathered items keep
their identities. The linked fixture checks selected cases and callback
order; it does not model allocation internals, overridden subscription,
or arbitrary index effects.
See [CPython tuple subscription](https://github.com/python/cpython/blob/v3.15.2/Objects/tupleobject.c).

`list.slice_rhs_custody` uses the same iterator entry rule as starred unpack.
An exact list or tuple can supply its items without generic iteration.
On the generic path `PySequence_Fast` gets the source iterator and its
list conversion obtains the production iterator from that object. The hint
is still on that original iterator, not the initial iterable or the new
production iterator. These callbacks can resize the destination. Successful
materialization precedes final slice adjustment against the live length;
a callback error or a strided length mismatch does not commit the
replacement, but does not undo earlier callback effects. The oracle
includes exact self-assignment, negative stride, and a changed iterator.
See [CPython RHS materialization](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c)
and [list assignment](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c#L3838-L3885).

The checker also drives CPython's public `PyList_SetSlice` via ctypes and
requires the same observation as Python syntax for each contiguous-write
case. It does not assume that the C API implements extended slice
assignment, and does not claim Molt C ABI execution.

`sequence.fast_materialization_failures` compares exception ownership
through the same list replacement stage and the public CPython C API.
An initial iterator TypeError is replaced using the caller's diagnostic.
A TypeError from the length hint instead falls back and continues; failures
after the first iterator acquisition otherwise preserve the original
object, explicit cause, and active context. The oracle checks that callback
writes remain visible even when replacement fails, and that a suppressed
hint can lead to a later strided cardinality error.
See [CPython's abstract sequence APIs](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c).
The linked Python differential fixture compares the visible exception and
list state through initial acquisition, re-iteration, hint evaluation and
production. It keeps error identity, explicit cause and active context in
the projection rather than comparing only the class or message. This
fixture is not an exercise of the Molt C ABI.


`list.sort_custody` observes the temporarily detached receiver during key
acquisition and key retirement. Clearing the untouched empty receiver
does not change it, but appending and popping does, even though it is
empty again. A key failure retains its identity and restores the
starting permutation; a completed sort selects a mutation error after
key retirement and publishes the sorted permutation without temporary
callback-added values. In reverse mode, key retirement follows the
internal ascending order of the reversed input, not final output order.
The checker covers stable ties and these bounded reentrant cases, not
comparator counts or arbitrary partial permutations after comparison
failure. See [CPython's list sort](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c).

`list.slice_heap` covers a single finalizable object initially owned only by an
exact list. A selected copy retains the same object; an excluded copy does not.
After replacement or deletion, a finalizer observes the published list and its
reentrant append survives. Extended slice cardinality failure leaves the list
and its owner unchanged. Weak references observe the release in these bounded
traces. The oracle uses ordinary CPython 3.12–3.15 builds and
[the list implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c#L916-L993).
No claim is made about cyclic GC, resurrection, multiple finalizers, other
threading modes, or the compiled Molt targets.

`object.super_frame` models zero-argument `super()` after the evaluator has
selected the executing frame. Positional arity is checked before argument
zero, which in turn is checked before the lexical `__class__` cell. The
same live binding rule applies whether the argument is in a direct slot
or a cell. A bound `None` is not a deleted argument. The reference checker
distinguishes missing, empty, and non-type cells and versioned wrong-receiver
diagnostics using real CPython executions. See
[PEP 3135](https://peps.python.org/pep-3135/) and [CPython’s binding code](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L12113-L12189).
The checker does not yet model frame selection after comprehension inlining
or generator suspension, proxy `__class__` callbacks, or MRO dispatch.

`object.reflected_dispatch` covers infix addition where user-defined classes
supply the numeric slots. CPython may need observable class descriptor
lookups and rich inequality before choosing reflected subtype priority.
The checker records right-before-left class lookup, same-value identity,
comparison and truth callbacks, at-most-once reflected dispatch, and
early exception identity. It compares actual CPython 3.12–3.15 with
[the shared slot implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L10643-L10716).
It does not model native numeric slots, sequence fallback, reentrant class
mutation, or assignment and power variants; it is not product parity evidence.

`object.attribute_retirement` reuses the existing captured fallback rule
for the distinct lifetime case where descriptor binding deletes or replaces
the only class reference to its own `__getattribute__` descriptor. The old
descriptor survives binding and the call. Its finalizer runs before any
fallback. If the call edited `__getattr__`, this access still uses the
retained hook and the next sees the edit or replacement override. The
bounded checker matches CPython 3.12–3.15, including non-attribute
exception identity. [CPython's slot code](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L11091-L11160)
is the reference. Metaclass reentry, arbitrary resurrection, and compiled
guest parity are separate.

`object.metaclass_snapshot` reuses class descriptor priority under a
class-namespace equality callback. A data descriptor wins without
probing the namespace. A non-data descriptor remains the chosen
fallback even if the namespace callback removes or replaces it.
A true class hit still wins; a failed class-namespace comparison is
treated as an absence for this path. In this fixture CPython 3.12
can reuse a class hit on the next lookup, while 3.13–3.15 observe
the edited metaclass instead. The checker does not generalize the
cache policy or model class construction and its warnings.
See [CPython 3.12's type lookup](https://github.com/python/cpython/blob/v3.12.16/Objects/typeobject.c#L4416-L4464)
and [CPython 3.15's metaclass path](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L6192-L6267).
The non-string namespace key is used to expose the lookup protocol,
not to make a new claim about Molt accepting arbitrary class creation.

`syntax.augmented_slice` observes whether both subscript callbacks receive
the same slice object within one augmented assignment. Explicit-step
syntax retains one key. The implicit dynamic-bound path uses separate
slice objects; a direct implicit literal uses a shared key on CPython
3.14 and later. A read, RHS, or operator failure prevents store; store
failure keeps the failing exception. The test checks actual CPython
3.12–3.15 callbacks, not slice constant reuse across distinct executions.
See [CPython 3.14's lowering](https://github.com/python/cpython/blob/v3.14.10/Python/codegen.c#L5346-L5427).
The checker is not evidence of native or Wasm guest parity.

`syntax.slice_constant_scope` checks aliases between the four observable
keys from two augmented assignments while all keys remain live. In the
tested CPython 3.14–3.15 cases, equal constant slices share identity across
sibling functions from one compilation, but not separate compilations of
the same source. Constant keys distinguish the bound types `bool`,
`int`, and `float`, even for equal numeric values. Matching dynamic
bounds don't get pooled; explicit dynamic slices still retain a key
within the transaction. The 3.12–3.13 controls keep their earlier
allocation and identity rules. The negative zero probe is a dynamic
syntax control here, not a claim about floating-point key canonicalization.
Sources: [compiler constant cache](https://github.com/python/cpython/blob/v3.15.2/Python/compile.c#L72-L98)
and [recursive slice constant keys](https://github.com/python/cpython/blob/v3.15.2/Objects/codeobject.c#L2881-L2911).
The checker does not model arbitrary constants, serialization, allocation
failure, or native and Wasm product parity.

`syntax.augmented_target` uses the same load/RHS/operator/store ordering
as the slice transaction. It separates saving the receiver/key from
saving a descriptor or a converted integer index. An RHS that replaces
the descriptor affects the later setter. A stateful `__index__` on the
retained key runs again for the later list store, which may address a
different element than the load. The in-place callback can decline to
the binary callback; a failure omits later events and preserves exception
identity. These are bounded callback traces, not an exhaustive model of
augmented arithmetic or compiled guest parity.

`syntax.nested_assignment` separates validation of each unpacking level
from that level's target stores. If outer validation fails, no target
has been stored. Once the first leaf setter succeeds, its publication is
not rolled back when nested iteration, arity, or a later setter fails.
An earlier setter can also change the values available to a later nested
iterator. The fixed and starred cases share the same checked leaf
publication rule. This checker is separate from the existing extended
iterator acquisition and length hint checker. See
[the recursive assignment rules](https://docs.python.org/3/reference/simple_stmts.html#assignment-statements).

`syntax.nested_delete` exercises recursive target lists with attributes,
scalar keys and slice keys. It shares the ordered target runner with
nested assignment. Each target evaluates its own receiver and key before
calling the delete hook. A failure stops later targets but cannot undo
previous deletions or changes already made by the failing hook. The
bounded oracle retains the original exception and records which targets
remain live. See [Python's del statement](https://docs.python.org/3/reference/simple_stmts.html#the-del-statement).
This is reference and frontend-order evidence, not a guest execution claim.
The reference witness is also the differential program; it checks the exact
order, original error and remaining targets for 28 scalar and slice cases.

`control.handler_target` uses the existing cell authority to model the
cleanup of `except ... as name` in a function. The binding is cleared
rather than restored, including if the handler changed it. The enclosing
`finally` or returned closure sees the empty cell. The checker distinguishes
an owner's `UnboundLocalError` from a free variable's `NameError`, preserves
the outgoing exception identity and context, and covers normal exit,
return, break, continue, explicit raise and bare raise. It does not yet
cover suspension or module-level binding by this operation.
See [Python's exception clause rules](https://docs.python.org/3/reference/compound_stmts.html#except-clause).
The existing reference program is also the differential fixture. Its 12
observations are read from exact captured bytes and checked against the same
Lean rule; the link does not establish compiled parity.

`control.handler_suspension` combines the named-cell cleanup rule with a
synchronous generator suspended inside an exception handler. A closure
read while suspended still sees the alias, including a replacement. Normal
resumption via next or send restores the handled exception; close and
throw leave through the handler cleanup without running the usual resumed
body. The outer finally observes an empty alias but the correct current
exception. The checker retains the injected exception identity and context.
See [the exception clause](https://docs.python.org/3/reference/compound_stmts.html#except-clause)
and [PEP 342](https://peps.python.org/pep-0342/).
It does not establish garbage-collection finalization or guest execution.

`control.handler_selection` covers ordinary dynamic exception clauses before
handler-body entry. It reuses handled-stack and fresh-exception context rules:
the selector sees the original exception; a selector failure exits before the
next clause, with the original as context; the ambient exception is restored.
A flat tuple is validated in full before matching by canonical inheritance.
Neither tuple-subclass access hooks nor metaclass subclass/instance hooks run
during admission or matching. This is a bounded correspondence check, not
a compiled-guest result. See [CPython ceval.c](https://github.com/python/cpython/blob/v3.15.2/Python/ceval.c)
and [CHECK_EXC_MATCH](https://github.com/python/cpython/blob/v3.15.2/Python/bytecodes.c).

`object.class_keywords` extends the class hook observations to cooperative
multiple inheritance. Once the descriptor name hook runs, the first
`__init_subclass__` is selected in MRO order. Each hook binds its own required
keyword and forwards the rest in insertion order only if it calls `super()`.
The terminal object hook rejects residual keywords. Failing binding or a
raising hook prevents decoration and final name assignment; a prior binding
is preserved. The model reuses ordinary call binding and covers two hook
orders with known keyword inputs, not arbitrary MRO construction. See
[PEP 487](https://peps.python.org/pep-0487/) and
[CPython type construction](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c).

`import.from_bindings` specifies the store boundary after a receiver has
already been acquired by a function-local `from ... import` statement.
Each successful lookup publishes its alias immediately. A failed lookup
does not change its destination or attempt later destinations, even if the
failed destination repeats an alias already written by the same statement.
The model composes the existing target-effect sequencing and cell store
with the import result. It does not assert package loading or rollback
of entries in `sys.modules`. See
[CPython's import bytecodes](https://github.com/python/cpython/blob/v3.15.2/Python/bytecodes.c)
and the [import statement reference](https://docs.python.org/3/reference/simple_stmts.html#the-import-statement).

`import.body_rollback` specifies one resolved module loading for the first
time under the ordinary filesystem loader. A failing body clears its own
cache entry and does not attach the failed module to the parent package.
A successfully loaded dependency and its observable effects survive. The
original error escapes with its ambient context, a retry gets a fresh
namespace, and subsequent cache hits do not execute the body again. Lean
proves eviction preserves any distinct cache slot. Custom loaders, reload
and concurrent initialization are separate. See
[the Python import reference](https://docs.python.org/3/reference/import.html#loading)
and [CPython's importlib bootstrap](https://github.com/python/cpython/blob/v3.15.2/Lib/importlib/_bootstrap.py).

`control.assertion` specifies enabled `assert` statements. Operand and truth
failures escape unchanged. A successful true test skips the detail; a false
test evaluates it at most once. If detail evaluation raises, its original
exception escapes; otherwise the built-in `AssertionError` has no arguments
for an omitted message or exactly one argument with the message's identity.
This bounded model excludes optimized-away assertions. See
[the Python assert statement](https://docs.python.org/3/reference/simple_stmts.html#the-assert-statement)
and [CPython code generation](https://github.com/python/cpython/blob/v3.15.2/Python/codegen.c).

`builtin.keyed_extremum` covers the observable keyed reduction in `min` and
`max`. One iterator is acquired, each fetched item is keyed once, and the
incoming key is strictly compared with the current winner's key. A false
result preserves the first tied item. Any callback failure cuts off the
remaining iteration and preserves the original exception. Empty input
returns the supplied default unchanged or raises, and a variadic default
is rejected before callbacks. Unkeyed typed fast paths and lifetime effects
are outside this bounded observation. See
[CPython's builtins implementation](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c).

`builtin.parallel_zip` checks lockstep consumption, including strict
length validation, through the first stop or error. Non-strict exhaustion
leaves the rest of the round unread. Strict exhaustion at a later
iterator raises without probing its suffix. Strict exhaustion at the
first iterator probes later ones left to right, stopping at the first
extra value or original callback error. This does not declare a zip
object permanently exhausted after an exception. See
[PEP 618](https://peps.python.org/pep-0618/) and
[CPython's zip implementation](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c).

`builtin.parallel_map` uses the same complete-row and strict tail-probe rule
as the zip model. It calls the mapping function only after a complete row
and preserves an error or `StopIteration` raised by that call. Explicit
`strict` is rejected before acquiring inputs on Python 3.12 and 3.13.
From 3.14, a raising truth conversion of the flag also precedes acquisition.
This is CPython reference evidence, not a claim of Molt support: on main
`d0438310` the map constructor rejects all keywords and the iterator stores
no strict mode. Keep `strict` admission and guest conformance open. See
[map version changes](https://docs.python.org/3/library/functions.html#map)
and [CPython's builtins](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c).

`builtin.parallel_map_state` observes the reduction protocol after one
successful row. Reduction returns the same callable and input iterators;
strict maps append the state `True`. Python 3.14 and later truth-test
`__setstate__` once, preserving the previous strict flag when conversion
fails. Changing the flag does not rewind the inputs. The continuation
uses the same full-row and tail-probe rule as `builtin.parallel_map`.
This is a bounded CPython reference check, not general pickle support,
a native or Wasm receipt, or a verified Molt runtime implementation. See
[CPython's map reduction and state implementation](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c#L1662-L1698).

`set.iterator` checks exact sets with zero or one original item across
transient size changes. A length hint observes but does not latch a
mismatch. A pull at the changed size latches an error on that iterator,
even if the old size is restored, while a retired iterator stays retired
and a new iterator starts independently. The executable observation
shares the dictionary iterator size guard without assuming either
container shares the other's storage or ordering. Same-size replacement
of entries and set-iterator reduction are outside this model. See
[CPython's set iterator](https://github.com/python/cpython/blob/v3.15.2/Objects/setobject.c).

`builtin.range` checks arity and keyword rejection, left-to-right index
conversion after argument evaluation, first failure custody, and zero-step
validation. Successful construction preserves exact integer bounds and a
bounded iteration prefix even when `len` exceeds the host index width.
The host limit is explicit in the model, not inferred from the guest target.
The checker does not establish parity for membership, slicing, counted-loop
lowering, or Wasm's active length width. See [CPython's range implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/rangeobject.c).

`builtin.range_slice` reuses the exact range length and leading values.
It observes step, start, and stop conversion in that order, rejects zero
step before touching endpoints, and distinguishes omitted negative-step
sentinels from explicit negative bounds. Results record the three exact
new range fields, not merely a sequence that compares equal. It does not
infer target-width or compiled parity. See [CPython range slicing](https://github.com/python/cpython/blob/v3.15.2/Objects/rangeobject.c)
and [long slice indices](https://github.com/python/cpython/blob/v3.15.2/Objects/sliceobject.c).

`builtin.range_index` checks scalar key conversion, error custody, and
exact negative-index normalization. For a nonempty range, index `-1`
normalizes to the mathematical length minus one regardless of host word
width. In particular, the value may fit in 64 bits when that coordinate
does not. A host Rust reproduction confirmed this narrowing defect in the
existing route; the local correction was not part of the formal branch
and compiled guest behavior remains unverified. See
[CPython scalar indexing](https://github.com/python/cpython/blob/v3.15.2/Objects/rangeobject.c).

`builtin.bytes_membership` observes integer index conversion before buffer
acquisition. A successful index is checked against the byte range even
if a buffer is available; a failed conversion is discarded before
`PyBUF_SIMPLE` acquisition. The model checks release once after acquisition,
separate index and buffer errors, and complete/empty contiguous needle
matches. It does not model mutation or concurrent exporter effects.
See [the shared CPython byte membership operation](https://github.com/python/cpython/blob/v3.15.2/Objects/bytes_methods.c).

`builtin.bytes_construction` covers one non-string argument, including
`bytes`'s `__bytes__` precedence and `bytearray`'s intentional lack of that
route. A TypeError from count conversion falls through; other failures
stop. Buffers use a read-only full export before iterable fallback and
release successful leases; an acquisition failure does not try iteration.
This observation excludes allocation failure, mutable initializers,
length-hint callbacks, and encoded text. See [CPython bytes](https://github.com/python/cpython/blob/v3.15.2/Objects/bytesobject.c)
and [bytearray](https://github.com/python/cpython/blob/v3.15.2/Objects/bytearrayobject.c).

`class.subscription` observes metaclass item-hook precedence, optional
lookup of `__class_getitem__`, inherited class binding, and error custody.
A metaclass result of `NotImplemented` is returned rather than triggering
fallback. An absent or None class hook does not make the class generic.
Exact built-in `type` and `list` produce aliases with their original
arguments; plain `str` does not. See [PEP 560](https://peps.python.org/pep-0560/)
and [CPython subscript dispatch](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c).

`object.inplace_dispatch` observes user-defined in-place addition before
the existing reflected addition protocol. The left hook wins even over
a strict subtype's reflected hook when it succeeds. An absent hook or
`NotImplemented` enters the ordinary arithmetic schedule; returning a
new value or the receiver ends dispatch, and a raising or noncallable
hook does not fall back. The model does not cover built-in sequence
mutation or attribute/store side effects. See
[CPython's Numeric In-Place Dispatch](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c).

### Callable sentinel iterators

`builtin.callable_iterator` separates construction from advancement and
producer termination from comparison errors. The same object as sentinel
ends iteration without calling equality; distinct objects use sentinel-first
rich equality and truth conversion. Producer StopIteration (including a
subclass) retires the iterator. StopIteration from equality is visible to
`next` but does not by itself retire the iterator. Recursive exhaustion
during the producer prevents comparison; recursive exhaustion during a
comparison that returns false still allows the already-produced outer
value. The Lean transition proves sticky retirement and the reference
checker exercises actual CPython iterators. It does not model pickling,
destructor timing, or all comparison dispatch; neither the existing simple
guest fixture nor the source model establishes compiled parity for these
callbacks.

Authority: CPython `Objects/iterobject.c` (`calliter_iternext`) and
`Objects/object.c` (`PyObject_RichCompareBool`); Molt's corresponding
transition is `call_iter_next` in the shared runtime.

`builtin.callable_iterator_reduce` uses that same transition when user code
reenters during lookup of `iter` in the current builtins mapping. The
recipe retains the exact callable and sentinel objects only if the iterator
still holds them after lookup. A retired iterator's recipe supplies an empty
tuple. The mapping may replace `iter` with a noncallable value, omit it
(`AttributeError`), or raise its own exception; the recipe does not silently
fall back or call the constructor. Python `None` is a valid held sentinel,
not a terminal marker. The proof and reference constrain reducer behavior,
not arbitrary pickle bytes or compiled target parity.

### Implicit integer conversion

`builtin.int_conversion` specifies callback selection for one-argument
`int(x)` on user objects. `__int__` precedes `__index__`; an exception or
invalid result from a selected slot is final. Python 3.12 and 3.13 also
delegate to `__trunc__` after issuing a deprecation warning; making that
warning an error prevents the callback. Truncation can return an object
with an index slot. Python 3.14 and 3.15 do not look up truncation here.
A strict int subclass returned by a direct conversion slot is normalized
after the warning; the legacy truncation path copies that integer
without a second warning. The executable witness checks integer value,
exact result type, warning and callback order. This is not the semantics
of explicit-base parsing, built-in numeric storage, or direct descriptor
calls. Native and Wasm witnesses remain separate.

Authority: CPython `Objects/abstract.c`, `PyNumber_Long`,
`_PyNumber_Index` and `PyNumber_Index`; Molt's corresponding runtime
entry is `int_from_number_protocol`.

### Enumerate construction and advancement

`builtin.enumerate_protocol` models effects the existing pure TIR
length projection does not represent: `start.__index__` before
`source.__iter__`, and one exact increment for each successful item.
A source exception or StopIteration retains the current index; a
subsequent successful pull starts there. StopIteration payloads are
observable through direct `next`. The reference probe also checks held
result tuples keep their values, without modeling heap reuse or
proving the fused product path equivalent. CPython authority is
`Objects/enumobject.c` (`enum_new_impl`, `enum_next`).


`builtin.enumerate_reduction` captures the actual enumerate class, the
same acquired source iterator, and the current next index. Unlike zip,
each reduction creates a new argument tuple. Reduction does not pull
or acquire the source again. Reconstructing from a recipe calls the
source's iterator protocol once. When that returns the same iterator,
the two wrappers share source progress but advance their own counters.
The executable cases compare exact and subclass constructors, signed-word
crossings, wide counters, original source errors, and the versioned
descriptor signature. They do not cover pickle bytes or compiled parity.
The linked differential fixture exercises both wrapper identities on one
observed source, keeps the reduction argument objects alive to check
freshness, and includes stop/error recovery without incrementing the
unsuccessful wrapper. It shares this model and is not a guest execution
or a general serialization proof.



### Async iteration boundaries

`builtin.async_iterator_boundaries` separates `aiter()` from `async for`
errors and the call to `anext()` from awaiting the value it returns.
A returned type with an explicitly None `__anext__` slot can pass acquisition,
but invoking that slot still fails. A default only catches StopAsyncIteration
raised while awaiting, whereas an async loop can finish on synchronous or
asynchronous StopAsyncIteration from the next operation. CPython 3.15 changes
the builtin bad iterator result message; the loop diagnostics are separate.
A nonawaitable returned by `anext` fails at await, with a diagnostic change
from 3.14. The fixture covers these phases, messages and selected traces
against actual CPython. It does not prove arbitrary scheduler behavior
or asynchronous iteration in compiled Molt programs.
For a loop, an exception while admitting the result of `__anext__` through
`__await__` becomes a contextual TypeError whose cause and context are the
original exception. This phase differs from both the `__anext__` call and
driving its admitted awaitable, where StopAsyncIteration ends the loop.
The "admission" observations check all three phases and the cause/context
identity, including a StopAsyncIteration that must not terminate normally.


Descriptor binding for `__anext__` is a separate call-time phase. Python
3.12 and 3.13 replace a descriptor binding error with AttributeError
without making the original exception its context. Python 3.14 and
3.15 preserve the original exception; in a loop, only
StopAsyncIteration means exhaustion. Supplying a default to `anext`
does not convert a binding failure into a result. The checker also
observes class-level lookup, live replacement of the slot between
calls, and the legacy 50-byte type name limit in the diagnostic.

The defaulted `anext` wrapper admits the user awaitable again for each
iterator operation. If it returns a fresh iterator, two sends can each
suspend and retire a different iterator, whereas direct await retains
the first iterator through resumption. Close and throw also reenter
admission on the wrapper. StopAsyncIteration during admission still
propagates; replacement by the default is limited to advancing the
admitted iterator. This describes the tested user-defined wrapper, not
a new requirement to repeat side-effect-free native coroutine work.

The defaulted wrapper is its own iterator and await iterator. It does
not replay a terminal outcome: a custom awaitable can authorize fresh
results after completion or a later admission attempt after failure,
while reusing a native coroutine retains that coroutine's own reuse
error. Wrapper identity and the admitted iterator's custody are
separate. The checker exercises repeated next after each outcome.

### Forward sequence iterator state

`builtin.forward_sequence_state` covers the old sequence fallback for
`iter(obj)` when its type defines `__getitem__` without an iterator hook.
Reduction retains the exact source and current index until terminal pull.
State restoration admits a signed integer before inspecting custody, clamps
negative values to zero, and does not clamp large valid positions to source
length. At the maximum signed position, the next pull raises OverflowError
without invoking the source. A live unsized source returns NotImplemented
from the direct length hint; the operator then returns its default. A
retired iterator cannot be restored and returns a zero hint without a
callback. This reuses the signed admission rule of the reverse iterator.
These observations do not cover specialized builtin iterator classes,
arbitrary pickle bytes, or compiled native/Wasm parity.

### Reverse sequence protocol

`builtin.reverse_sequence` checks that `reversed(x)` returns the explicit
reverse hook's value as-is, rejects an explicitly disabled hook, and
falls back only when sequence item access and length are available.
The fallback calls length before item access, walks descending indices
without calling the forward iterator, consumes a source IndexError or
StopIteration, and permanently retires after any item error. The length
hint consults current size without changing the stored cursor. Python 3.12
and 3.13 still call length at an empty position while the source is
retained. Python 3.14 and 3.15 skip that call once no position remains. The
authority is CPython `Objects/enumobject.c` (`reversed_new_impl`,
`reversed_next`, `reversed_len`). Built-in list/range specializations,
heap retirement and pickling are distinct proof obligations.

`builtin.reverse_sequence_state` observes generic sequence reversal
reduction and restoration. Python 3.12–3.13 use custody of the source:
an unread empty cursor (or the position immediately after the last
successful item) can be restored before a subsequent terminal pull.
Python 3.14–3.15 use the negative position instead, so these cursors
already reduce as empty and do not consult length on a valid restore.
Every version validates the signed state first, accepts integers
(including int subclasses) without invoking an index-only hook, and
leaves the position unchanged on a failed length check. A released
cursor cannot be restored. The executable checks exact and trivial
subclass constructors, recipe shapes and source identity, size clamping,
and callback order. CPython runs use 64-bit processes; the 32-bit
admission bound in the model isn't an actual 32-bit runtime receipt.
This is not coverage of specialized list/dict iterators, full pickle
bytes, or compiled native/Wasm parity.

`builtin.reverse_sequence_length_hint` adds direct and `operator.length_hint`
observations for failed and reentrant length calls. Through 3.13 the hint
uses the cursor after the source length callback; from 3.14 it uses the
position saved before that callback. Either route leaves any callback
advance observable. The public operator returns its default on TypeError;
a direct method call reports the original error. Both bypass length after
the cursor releases its source. The model reuses the same activity gate and
length hint computation as the ordinary reverse and state observers.

`builtin.reverse_sequence_reentrant_item` observes a successful source item
callback that performs nested pulls or restores the iterator's state.
Python 3.12–3.13 decrement the live cursor after the callback. Python
3.14–3.15 decrement the cursor saved before it. The legacy path can leave
a retained cursor at position −2 after the callback sets position −1.
Its direct length hint then returns −1 and the operator raises ValueError.
This uses one signed cursor for pulls, reduction, restoration, and hints.
The test covers successful nested callbacks and subsequent exhaustion, not
retirement of the source inside the successful item callback.


### Find the next unclassified behavior

Run `python3 formal/tests/python_spec_triage.py --json` with the newest
pinned CPython to list source-hash-bound review leads. It runs on the
verified-subset inventory, not a second file glob. Each equivalent
program, including one with no clue or an AST parse gap, remains in the
report. Lines are places to read, not evidence of the called object,
runtime behavior, applicable versions, or full coverage. For example a
name spelled `list` can resolve to a user binding. Curate a named
observation and compare actual runs before changing the evidence ledger.

### Formatted field evaluation and conversion

`expression.formatted_field` models effects within one replacement field and
whether a later field starts. The outer value is evaluated first. CPython
3.12 evaluates the nested specification before an explicit `!s`, `!r`, or
`!a` conversion; 3.13–3.15 perform conversion first. Both schedule final
formatting after those steps and stop on the first error. The Lean theorems
prove the order of the observable stages and that a failed stage cannot run
its remaining stages. Independent CPython probes execute real f-strings with
failing value, specification, conversion, and formatting hooks.

The reference uses an empty result from the nested specification and exact
strings from successful conversions. It does not model the format mini
language, string subclasses, arbitrary replacement nesting, template strings,
or `str.format`. It is separate from compiled product evidence.
See [PEP 498](https://peps.python.org/pep-0498/), the [3.12 bytecodes](https://github.com/python/cpython/blob/v3.12.16/Python/bytecodes.c),
and [3.13 code generation](https://github.com/python/cpython/blob/v3.13.18/Python/codegen.c).

### Built-in format dispatch

`builtin.format_dispatch` models the public `format(value[, spec])`
special-method boundary, separate from f-string ordering, C-API error
messages, and template-string assembly. A non-string spec is rejected
before binding. A user descriptor comes from the class, not an instance
attribute or its attribute hook. Inherited `object.__format__` calls
`str(value)` only for an empty spec. The reference checks reference
identity for explicit string specs reaching a hook and for successful
result strings, including subclasses. It also checks descriptor failures,
callback errors, disabled methods, and non-string results. No claim about
numeric/string mini-language rendering, `str.format` field grammar, or
compiled product parity is made by this observation. See
[PEP 3101](https://peps.python.org/pep-3101/) and
[CPython 3.15.2 `PyObject_Format`](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c#L853).

### Sum admission and exact-to-generic handoff

`builtin.sum_lifecycle` covers acquiring the input iterator before
rejecting string or byte starts, preserving the exact integer total when
a user reflected addition takes over, passing subsequent values to the
new accumulator, and stopping immediately on an iterator or addition
exception. The reference runs the real `sum` with small and wide exact
integers, a user accumulator, explicit failing callbacks and a retained
custom result. This is not a new general binary dispatch implementation:
the model checks the reduction's handoff boundary only. Compensated float
and complex modes, prefetch, version-specific error messages, destructor
timing and compiled guest parity are separate obligations. See
[CPython's 3.15.2 builtins source](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c#L2878).

### Sum floating and complex phases

`builtin.sum_compensated` covers exact floating or complex starts with
exact floating/complex values and integers portable to a 32-bit C long.
It compares binary64 results, including signed zeros and infinities;
NaN is classified without comparing payload or sign. The real phase
compensates floating inputs in all four versions, and starts compensating
integers in 3.14. The 3.14 complex phase compensates components separately
and adds real values only to the real component. The Lean theorems
cover the identified transition properties, not general numerical error
bounds. Wide integer conversion, subclass overrides and compiled guest
behavior remain open. See
[3.12 real accumulation](https://github.com/python/cpython/blob/v3.12.16/Python/bltinmodule.c#L2609)
and [3.15 real and complex accumulation](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c#L2974).

### Round dispatch and digit conversion

`builtin.round_dispatch` models omitted and explicit `None` digits as
zero arguments to the type-level hook. Other digit arguments reach a user
hook unchanged; the hook need not return a number. The independent
reference observes binding and callback failures, instance shadowing, and
the difference from the declaring exact integer operation, which owns
index conversion. The fixed integer 125 is only an effect witness, not
a specification of general numeric rounding or its floating endpoints.
See [Python's builtins implementation](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c)
and [PEP 3141](https://peps.python.org/pep-3141/).

### User hash results and hash-word admission

`builtin.hash_dispatch` separates the integer hashing function from a
user hook's result: a signed word already in range is preserved except for
the reserved `-1` error value; an oversized integer uses the declaring
integer hash. A non-integer result is rejected without calling its
`__index__`, and integer-subclass results do not redispatch their own
`__hash__`. This covers class-level lookup and suppression by an
explicitly disabled slot or an equality-only class. A failing descriptor
still binds once: 3.12 and 3.13 report TypeError, while 3.14 and 3.15
preserve the binding exception. Exception context is separate. It does not model
hash randomization, identity hashes, or full container behavior.
The model represents 32- and 64-bit cases; this differential run exercises
the actual 64-bit CPython environment only. See
[CPython's hash slot](https://github.com/python/cpython/blob/v3.15.2/Objects/typeobject.c#L11004)
and [integer hash accumulation](https://github.com/python/cpython/blob/v3.15.2/Objects/longobject.c#L3674).

### Tuple hash publication

[TupleHashCustody.lean](lean/MoltPython/Spec/TupleHashCustody.lean) models successful
hash publication by tuple identity, not the hash-mixing algorithm. CPython
[3.12](https://github.com/python/cpython/blob/v3.12.16/Objects/tupleobject.c#L316-L346)
and [3.13](https://github.com/python/cpython/blob/v3.13.18/Objects/tupleobject.c#L318-L348)
revisit elements while [3.14](https://github.com/python/cpython/blob/v3.14.10/Objects/tupleobject.c#L323-L363)
and [3.15](https://github.com/python/cpython/blob/v3.15.2/Objects/tupleobject.c#L372-L412)
reuse a successful hash for the same tuple. A failed attempt does not undo
a successful nested attempt; a successful outer attempt can replace it.
The [shared witness](../tests/differential/basic/tuple_hash_custody.py) compares
callback counts, observed values, error identity, aliases, distinct tuples,
and an enclosing tuple. The reference harness reuses that exact Python source.
Successful reference observations are not evidence of compiled guest parity.

Enumerate and zip also test the handoff between tuple generations. When the
producer alone owns its result tuple, CPython can keep its identity but must
clear the cached hash before reusing it for different contents in 3.14 and
3.15. A caller holding the previous result prevents that reuse: the new tuple
has a separate hash lane and cannot clear the prior tuple's lane. The same
witness checks both branches, comparing real hash values against tuples of
exact integers and recording callback counts. It records CPython's reuse
identity for these probes, not a requirement that every implementation reuse
result identities; its standalone guest output omits that exclusive-path
identity. The Lean theorems specify what follows once reuse or
retention is admitted; they do not establish reference counts, thread
safety, or mutation through extension APIs. See
[CPython tuple recycling](https://github.com/python/cpython/blob/v3.15.2/Include/internal/pycore_tuple.h#L42-L57),
[enumerate](https://github.com/python/cpython/blob/v3.15.2/Objects/enumobject.c#L226),
and [zip](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c#L3299).

### String join after iterable materialization

`builtin.str_join_custody` models the completion boundary of `str.join`,
not a second iterable materializer. A generic iterator is drained before
any yielded element is rejected as a non-string. A later exception from
iteration therefore retains its identity even after a bad element has
been yielded. Once materialization succeeds, the first non-string owns
the indexed diagnostic. Accepted string subclasses contribute their
content without a `__str__` call and do not survive as the result type.
The exact singleton probe checks the original object is returned.
The tests use non-ASCII data and an empty or nonempty separator.

The existing fast materialization model owns iterator acquisition and
hint error semantics. This slice does not prove string size limits,
concurrency, or guest behavior. See CPython's
[Unicode join](https://github.com/python/cpython/blob/v3.15.2/Objects/unicodeobject.c)
and [fast sequence acquisition](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c).
Molt's Python path uses the shared materializer; its native extension
`PyUnicode_Join` has a separate sequence-size/index path. Guest and
native extension parity are independent obligations.

### List search across comparison callbacks

`list.search_custody` models the shared observable cursor rule for membership,
`count`, `index`, and `remove`. An identical object matches without running
equality. For a distinct object, the comparison can change the receiver; the
next step reads the current numeric slot, not a snapshot. If the comparison
matches, `remove` deletes the entry now in that slot, if any, and `index`
returns the index that was compared. A callback failure preserves the mutation
and the exception's identity. The probe covers fixed positive and normalized
negative stops, plus the separate versioned miss: through 3.13, `index`
renders the missing value and can propagate its failing `__repr__`; from
3.14, it gives a static diagnostic.

This finite model bounds its scripted mutations and does not model concurrent
list changes, all rich-comparison dispatch cases, or finalization during
reference retirement. See CPython's [3.12 list methods](https://github.com/python/cpython/blob/v3.12.16/Objects/listobject.c#L2601)
and [3.15 list methods](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c#L3346).
Reference parity does not establish native or Wasm guest parity.

### Dictionary construction from keys

`dict.fromkeys_custody` identifies when an exact dictionary or set can
supply a cached hash to the dictionary actually returned by construction.
Python 3.12 requires an empty exact result. In 3.13 and later, even a
nonempty exact dictionary returned from a subclass constructor can
reuse exact-source hashes. It remains the same dictionary and retains
its existing entries and iteration order. A result subtype instead
receives each key through its store override, including duplicates.
The generic iterable path does not ask for a length hint.

The checker reuses two observation functions from the existing
[differential witness](../tests/differential/basic/call_argument_expansion_custody.py);
it does not add a second guest fixture. This model concerns hash
provenance and choice of insertion path, not table capacity, mutable
source/target aliasing, or complete cleanup after errors. See
[CPython 3.12](https://github.com/python/cpython/blob/v3.12.16/Objects/dictobject.c#L2256)
and [CPython 3.15](https://github.com/python/cpython/blob/v3.15.2/Objects/dictobject.c#L3417).
Native and Wasm parity remain independently unverified.

### Set disjointness and iterator termination

`set.disjointness` models the decision between exact-set probing and
ordinary iteration. If both operands are the very same object, only its
size matters. Exact set or frozenset inputs supply stored hashes and
use the shorter operand as the source, which can reverse the observed
equality call. Ties keep the original receiver as the lookup target.
A subtype on the right is not admitted to that shortcut and can control
its iteration.

The generic path does not request a length hint. It stops pulling
immediately after an overlap or a failing hash/equality callback. A
failure from the next pull remains observable if no overlap has been
found; even an empty receiver does not suppress a supplied key's hash
failure. This model checks selected callbacks and exception identity,
not detailed hash table probe order, concurrent mutation or release
of iterator-owned objects. See [CPython's disjointness protocol](https://github.com/python/cpython/blob/v3.15.2/Objects/setobject.c#L1911).
Compiled native and Wasm results require separate witnesses.

### Bytes join and borrowed buffer leases

`builtin.bytes_join_custody` extends the existing buffer model with a
consumer-specific lifetime. A mutable separator is exported before
iterable materialization. Its fixed-length edits appear in the result,
but attempts to resize it during acquisition fail. The separator can
be resized again after either success or item-validation failure.
The generic join acquires a simple buffer per occurrence, even for
the same exporter, and returns the acquired views in acquisition order.
An item's exporter failure is reported as a bad bytes-like object;
this is not a claim about the join's own allocation failures.

The reference checker captures the original observations from the
[existing guest witness](../tests/differential/basic/bytes_constructors.py),
without adding a second fixture. This boundary does not replace the
shared iterator-materialization or buffer model, nor verify concurrent
mutation, overflow, or compiled guests. Sources:
[CPython bytewise join](https://github.com/python/cpython/blob/v3.15.2/Objects/stringlib/join.h)
and [Python buffer callbacks](https://peps.python.org/pep-0688/).

### Filesystem path conversion

`stdlib.fspath` models the [PEP 519](https://peps.python.org/pep-0519/)
conversion boundary. It consumes observations from type-level binding and
the callback, not a second implementation of descriptors. Direct text and
bytes bypass dispatch, including subclasses. Callback results keep identity
and cannot request a recursive conversion. Failed descriptor binding is
normalized to an operand TypeError, but a callback failure keeps its identity.
The `None` method marker is callable-invalid on 3.12 and treated as missing on
3.13 through 3.15, as checked against pinned CPython releases and
[PyOS_FSPath](https://github.com/python/cpython/blob/v3.15.2/Modules/posixmodule.c).

The same-byte `pathlib_joinpath_fspath.py` fixture establishes the observations;
the checker adds direct and returned subclass, overlapping lookup/call and
wrong-result controls. The production Rust boundary is
`runtime/molt-runtime/src/builtins/io_path_utils.rs::fspath_bits_with_flavor`.
This is not proof of Rust, guest stdlib, filesystem decoding, path admission,
or `open`/`FileIO` name publication.

`stdlib.open_path_custody` reuses path conversion for a valid binary-mode
pathname and native Python-style opener. `open` uses the resolved name;
direct `FileIO` uses the caller's original object. Conversion failures and
pathname `closefd=False` prevent invocation. A callback exception survives
unchanged; an invalid result is retired before reporting TypeError, and
no stream is published. See CPython
[`_io.open`](https://github.com/python/cpython/blob/v3.15.2/Modules/_io/_iomodule.c)
and [`FileIO`](https://github.com/python/cpython/blob/v3.15.2/Modules/_io/fileio.c).
This check does not model file-descriptor ownership, buffered/text wrappers,
platform decoding or capability policy.

`stdlib.fd_custody` distinguishes caller descriptors and descriptors returned
by a custom opener. Raw FileIO rejection of a directory on POSIX keeps a
caller descriptor but closes an opener descriptor. By contrast, a later
text-wrapper failure retires a successfully acquired raw stream, closing
its descriptor only if the stream owns it. Invalid mode or a pathname with
`closefd=False` does not call the opener. The checker verifies actual
descriptor liveness and exception classes on disposable files, not just
the declared `closefd` flag. It does not model filesystem capabilities,
bad-descriptor races or general buffering.

`stdlib.directory_error_fields` reuses the same constructor name policy
for the POSIX `IsADirectoryError` payload. `open` keeps the resolved
PathLike result; direct `FileIO` keeps the supplied PathLike object.
Both retain the exact supplied integer, string or bytes for direct inputs.
The checker compares errno symbol, object identity and the absence of a
second filename separately from the two stored exception arguments. This
does not model arbitrary `OSError` construction or Windows behavior.

`exception.notes_custody` models the [PEP 678](https://peps.python.org/pep-0678/)
note append boundary. Invalid arguments fail before attribute lookup, with
distinct diagnostics through 3.13 and from 3.14. The existing list (including
a list subclass) is appended directly without calling its Python `append`
override. For a missing attribute, the setter sees the new list empty.
The same list receives the original string object even if a setter installs
a different list. Getter and setter errors retain their identity. This
checker does not establish traceback rendering, group derivation, or
compiled product conformance.

`exception.group_notes_custody` uses the existing exception-group partition
rule to decide whether to reuse or derive a subset. Read `__notes__` from
the source only when a subset is derived. Copy a sequence to a distinct
list per subset, preserving element identity; an iterable without sequence
admission leaves the derived object's own notes untouched. Record getter,
sequence and setter callbacks in order, including when a failure stops
processing. This checks a bounded custom `derive` contract, not arbitrary
subclass behavior. See [PEP 654](https://peps.python.org/pep-0654/) and
[PEP 678](https://peps.python.org/pep-0678/), plus CPython's
`exceptiongroup_subset` in `Objects/exceptions.c`.

`context.exitstack_registration` checks explicit registration and ownership
transfer separately from exception-aware `with` cleanup. Both registration
methods return the same supplied callable. A plain callback receives saved
arguments and its return value is ignored. `pop_all()` makes a fresh
instance of the stack's type, transfers callbacks without running them,
and leaves the source unchanged if construction fails. Closing drains
callbacks in last-in-first-out order, including a callback registered
during that drain. An already emptied stack stays empty on repeat close.
See [Python contextlib](https://docs.python.org/3.15/library/contextlib.html)
and the supported versions' `Lib/contextlib.py`.

The inventory's `operation_link_worklist` reads the executable dispatcher
rather than maintaining a second list of spec operations. It distinguishes
registered operations with current, stale or no explicit fixture links.
Each target coordinate retains all applicable equivalence programs, including
expected failures and programs with no observations. It counts current
reference receipts only for the coordinate's exact CPython patch.
Operation links and receipts are review leads, not proof that the fixture's
whole behavior is modeled or that a native or Wasm binary conforms.

`dict.update_admission` covers the shared source protocol of `dict.update`,
`dict(source, **keywords)` and `dict |= source`. For a generic mapping,
the first `keys` lookup admits the mapping path; the second obtains its callable. Absence
at admission instead selects the sequence-of-pairs path. Once admitted,
a second lookup error propagates rather than falling back. Key enumeration
completes before retrieving values. Each successful value or pair may
mutate the live target before a later failure; keyword overrides happen
only after source success. A failed constructor does not publish a dictionary.
Exact dictionaries bypass admission. An inherited dictionary iterator allows
a subclass to use storage after the first admission lookup; that lookup can
still fail or select pairs. Overriding iteration selects the generic mapping
path after admission. The bounded dictionary unpacking contrast selects storage
without the extra lookup; it does not change the separate keyword protocol.
See [PEP 584](https://peps.python.org/pep-0584/) and CPython
`Objects/dictobject.c` (`dict_update_arg`, `dict_merge`).

`dict.union_admission` composes the same storage and mapping cases for
binary `dict | dict`, with one watched dictionary operand at a time.
Copying the left operand selects storage or a mapping-only path without
the first positional lookup. Merging the right operand uses positional
update admission, even if an inherited iterator then allows storage.
For a dict subclass with an overridden iterator, an original
`AttributeError` fetching `keys` propagates from the left copy but selects
sequence-of-pairs fallback on the right. Once the right mapping is
admitted, loss of its `keys` attribute on the second lookup is an error,
not a fallback. Successful operations produce a fresh exact dict; its
order preserves earlier key positions and its values use the last
successful write. Source dictionaries stay unchanged in these bounded
cases. The operation does not specify reflected slot dispatch, arbitrary
mappings, or public mutation via reentrant callbacks. See [PEP 584] and
CPython [`Objects/dictobject.c`][cpython-union] (`_PyDict_Or`,
`anydict_copy_untracked`, `dict_update_arg`).

[PEP 584]: https://peps.python.org/pep-0584/
[cpython-union]: https://github.com/python/cpython/blob/v3.15.2/Objects/dictobject.c


`builtin.next_protocol` specifies a bounded public `next` call without
iterator acquisition. Only the type's `__next__` slot participates; neither
`__iter__` nor instance shadows choose it. A descriptor's exception is handled
at the same boundary as a callable's exception. With an explicit default,
both clean exhaustion and a raised `StopIteration` subclass return the exact
default. Without it a raised exception keeps its identity, arguments and
payload; clean exhaustion synthesizes `StopIteration`. Other errors and
a successfully returned `None` are not exhaustion.
Compare [CPython builtins](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c)
and Molt's [shared iteration entry](../runtime/molt-runtime/src/object/ops_iter.rs).

`builtin.parallel_map_resume` follows four explicit calls to `next` on the
same map object. The shared lockstep probe now accepts one cursor per input.
After a short row or an error, already delivered items stay consumed. A
strict tail probe also consumes the first excess item before raising. Neither
mismatch nor callback-raised `StopIteration` permanently latches the map:
a later call starts from the physical remaining cursors. Versioned
`strict` admission, original callback exceptions, exact shorter/longer
messages, and the absence of callback execution on incomplete rows are
checked separately. This is reference coverage, not a runtime or guest pass.

`builtin.parallel_map_reentrant` covers state changes made by an input
iterator during `next`. On Python 3.14–3.15, the input can change the map's
strictness and then raise `StopIteration`. The shared round uses the policy
after that callback. A non-strict map preserves the raised exception's
identity or returns the explicit default. A strict map raises a mismatch
when appropriate and consumes a later input only if the first input
stopped and the strict probe pulls an extra item. The oracle also checks
that Python 3.12–3.13 do not expose `map.__setstate__`. These are separate
reference, runtime-host and compiled-guest evidence cells.

`builtin.filter_protocol` covers lazy filter setup, ordered pulls, predicate
calls and truth checks across repeated advances. The truthiness route for
`None` and exact `bool` inspects the item itself. Another predicate's
result is truth-tested, but the original item is returned. Returned
`None` and exhaustion remain separate. Failed acquisition retains the
original error, and a failed predicate or truth conversion consumes
the current item without latching the filter. The model shares
`NextProtocol.observe` for original errors and explicit defaults. It
does not model subtype admission or allocation behavior.

`builtin.filter_reduction` observes the exact-type recipe from
`filter.__reduce__`: the filter constructor, original predicate, and the
same acquired iterator. Reduction itself performs no pulls or truth
checks. Replaying the recipe acquires that iterator again; when it
returns itself, both filters consume one cursor. The comparison
alternates between the two filters after ordinary results and callback
exceptions. It also checks versioned descriptor text signatures. This
is the reduction protocol, not a claim about the complete pickle format
or compiled runtime parity.
The linked differential fixture exercises four asymmetric recipe and
continuation schedules using the same observation code as the reference suite.

`builtin.parallel_zip_state` checks state restoration and callback
continuation against the shared lockstep round. A zip reducer returns
the very same input iterator tuple across calls, including after a
failed pull; it does not synthesize a new tuple containing equivalent
iterators or expose the cached result tuple. The third item appears only
for strict mode. State conversion is truth-tested once, preserves a
raised error, and does not replace the previous policy on failure. An
input can update strictness while producing its terminal exception; the
policy sampled after that pull controls probing or exhaustion. The
witness separates recipe identity, observed callback order, exceptions,
and remaining input position. It does not establish compiled parity.


`builtin.parallel_zip_retirement` adds the ownership boundary before a
strictness decision. Holding the previous output forces a temporary
tuple, so failure releases the first item of the partial round before
strictness is sampled. When the cached result is exclusive, that
item remains in the cache and its finalizer does not run at that point.
A finalizer may change the next strictness policy, but it does not
reclassify an unrelated source exception. The executable witness checks
both result owners, both old/new policies, original exception identity,
and the default-value boundary across four interpreter versions. It
does not prove a compiled finalizer or all garbage collection behavior.

### Generic list extension across callbacks

`list.extend_protocol` models the generic iterable path of `list.extend`.
Acquire the iterator before consulting the original iterable's length hint. A
`TypeError` from calling the hint selects the default; another exception exits
before the first pull. A successful pull appends to the current receiver before
the next pull. Callback mutations survive, as do already committed appends when
a later pull raises. StopIteration ends the operation without another pull.

The reference checker uses distinct source and iterator objects and checks
callback order, receiver contents at each callback, and exception identity.
The authority is pinned CPython `Objects/listobject.c` (generic extension) and
`Objects/abstract.c` (`PyObject_LengthHint`). It does not model allocation
failure, exact-container shortcuts, or specialized/native receiver storage.
Lean/CPython agreement is not Molt product conformance; attached and compiled
product observations for this scenario remain separate.

### Registry selection for cached absolute imports

`import.registry_selection` contrasts the default builtin `__import__` with
`importlib.import_module` for an absolute synthetic name. A live module entry
in the retained interpreter registry is returned by the builtin even when
the exposed `sys.modules` attribute has been deleted or replaced. On a
missing or None entry in that retained registry, the builtin falls through to
the exposed registry, which `importlib.import_module` consults directly.
This is pinned CPython behavior, not a proposal to enlarge Molt's supported
subset. The current product fixture's deleted-attribute cached import is a
narrower observation. The model excludes arbitrary mapping hooks, custom
import hooks, module execution and concurrent imports.

Reference authorities: CPython `Python/import.c` (default import path and
interpreter registry) and `Lib/importlib/_bootstrap.py`
(`_gcd_import`/`_find_and_load`).

`import.dotted_child_admission` models the public admission path for a missing
qualified child. It distinguishes cold parent success, parent failure, a parent
that publishes the child, and an already ready parent. The checker observes
CPython module lock **requests**, finder/loader events and returned identity,
plus class and message for a finder-raised parent error. It uses
`importlib.import_module` and builtin `__import__` with a nonempty fromlist. Python 3.15
resolves cold parents before requesting the child lock; earlier targets reverse the
order in the tested cold cases. This reference-only probe excludes concurrent
ownership, already-initializing children, parent disappearance and reimport,
general registry callbacks, and compiled Molt correspondence.

`import.dotted_parent_reload` uses the same admission model to cover one
registry callback: the second child lookup removes a parent already loaded
by pre-resolution. CPython 3.15 reloads the parent before the child finder;
3.12–3.14 have not loaded the parent at that lookup. Both public APIs are
checked without lock instrumentation. CPython return and attachment identity
are harness controls, not Lean output. The underlying fallback is in
[CPython 3.15.2](https://github.com/python/cpython/blob/v3.15.2/Lib/importlib/_bootstrap.py#L1209-L1222).
No concurrency, general registry effects or compiled Molt parity is implied.

`import.busy_child` uses the same import admission specification for one
holder and one waiter on an already-initializing dotted child. When the
holder fails, CPython 3.12's builtin import can return the original rolled
back object in this scheduled case; its importlib call and both APIs on
3.13–3.15 retry and publish a replacement. Success retains the original child.
The checker observes the registry at actual acquire-function entry using
two entry observation hooks in isolated GIL-enabled CPython processes, not wait
duration, lock ownership, or
deadlock behavior. The retry loader succeeds; a second failure, cancellation,
other contenders and compiled Molt are not covered. The version distinction
is visible in the builtin admission path in CPython
[3.12.16](https://github.com/python/cpython/blob/v3.12.16/Python/import.c#L2864-L2880)
and [3.13.18](https://github.com/python/cpython/blob/v3.13.18/Python/import.c#L3809-L3844).

`import.registry_get` extends that same boundary to a public mapping's
`get` callback. In these probes an initialized module returned by the
callback is still accepted in 3.12 when that callback replaces or deletes
`sys.modules`. The corresponding 3.13–3.15 path rereads the public mapping
and observes the replacement or the missing attribute. The oracle also
checks exact callback counts, preserves the original raised object, and
distinguishes the warm builtin control that bypasses the public mapping.
This is not a model of initialization, multithreaded races, or arbitrary
Python mappings, and does not advertise new Molt support.

### Result identity for neutral set operations

`set.result_custody` distinguishes equality of contents from identity of the
returned object. In the tested cases only construction from an exact
`frozenset` and its `copy()` may return that same object. Neutral union,
intersection and difference return an object distinct from the receiver, even
for immutable storage and when the result has the same elements. A subclass is not
an exact object, and the tested set-storage paths bypass its iterator while
a generic iterable still calls its own iterator. The check covers exact
set/frozenset and their two controlled subclasses, empty storage and two
small integer keys. It does not qualify arbitrary callbacks, operands,
compiled guest parity or any optimization that elides allocation.

### Reinitializing an existing list

`list.reinitialize` distinguishes argument admission from destructive
reinitialization. Rejected arity leaves the old contents untouched. An admitted
call empties the receiver before retiring the old storage. A retiring item's
finalizer sees that empty receiver and may append to it. Omission ends the
operation at that point, but explicit `None` then fails iterable admission.
When the argument is the same list, extension reads the new contents, not the
retired storage. A distinct iterable uses the shared extension protocol:
iterator acquisition, length hint, and then one committed append per successful
pull. A later error preserves prior mutations and the original exception.

The model checks sequential operations on exact lists, one finalizer, and a
bounded iterable script; it excludes arbitrary argument binding, allocation
failure, subclass slot dispatch and concurrent mutation. The oracle calls
`list.__init__` directly on a preexisting list. CPython authority:
[`Objects/listobject.c`, `list___init___impl`, `list_clear` and `_list_extend`](https://github.com/python/cpython/blob/v3.15.2/Objects/listobject.c).
The existing ordinary replacement and partial-extension cases in
`container_methods.py` do not check this entire callback protocol. No Molt
product parity is implied.

### Deepcopy memo entry

`stdlib.deepcopy_entry` checks a bounded supplied-memo family using an exact
builtin type, a class with a custom metaclass, and an instance of an integer
subclass that observes its class hash. In the pinned 3.12 and 3.13 references,
the memo is read before dispatch. In 3.14 and 3.15 exact atomic types bypass
it; the membership test for other types can invoke user code before memo
lookup. A non-atomic memo hit uses `get` through 3.14 and containment followed
by indexing in 3.15. A legacy sentinel hit is a miss only in versions with
that parameter. The checker compares callback order and original error
identity. It does not prove arbitrary recursive copies, reduction, memo
mutation, or native/Wasm execution.

References: CPython
[`copy.py` (3.12.16)](https://github.com/python/cpython/blob/v3.12.16/Lib/copy.py),
[3.13.18](https://github.com/python/cpython/blob/v3.13.18/Lib/copy.py),
[3.14.10](https://github.com/python/cpython/blob/v3.14.10/Lib/copy.py), and
[3.15.2](https://github.com/python/cpython/blob/v3.15.2/Lib/copy.py).

Even with an exact supplied dictionary, the membership and retrieval steps
can call a preseeded key's equality separately. For a non-atomic value the
second comparison can lose the hit or raise. The checker observes the
key identity in the resulting `KeyError` and the original callback error
in root and nested list/dict cases. It checks at least two comparisons
when a hit is lost, without constraining later repeats during hash-table
probing. It also avoids counting unrelated dictionary insertion probes. This does not assert that the optimized Molt traversal
implements the same boundary.

### Deepcopy memo completion

`stdlib.deepcopy_completion` covers two later boundaries in the same copy
protocol. After recursively copying a tuple's children, its indexed memo read
suppresses `KeyError` and its subclasses. This is not the entry lookup: a
lost hit during Python 3.15 entry still propagates the indexed error.

The keepalive helper also catches `KeyError` while reading its memo entry or
calling its appender. Its replacement assignment runs inside that handler.
An equality callback during the assignment can see the identical caught error
through `sys.exception()`. If the callback raises another error, that error
propagates by identity with the caught error as its context. These observations
use the same four pinned CPython sources as the entry check above. The model
does not establish general deepcopy graph semantics, exact dictionary probing
sequences, or Molt compiled runtime parity.

### Repeated explicit raise and context chains

`control.repeated_raise` extends the existing statement-exit exception links
with an explicit repeated-raise operation. A distinct handled exception
replaces the selected exception's stale context, even across a call. If its
chain points back to the selected exception, only that predecessor link is
cleared. A pre-existing cycle that does not reach the selected exception is
unchanged. Raising without a handled exception or raising the handled exception
itself does not replace the existing context. Explicit `from None` suppresses
display while retaining the handled context, and leaving a nested handler
restores the previously handled exception. The reference fixture compares
identity and link observations on the four pinned CPython minors. It does
not assert compiled runtime, foreign ABI, or traceback parity.

For `placement: "resumed"`, the same executable operation derives the
handled identity from the resumed handler stack, rather than trusting a
direct `active` input. A proof connects owned-handler restoration to the
existing repeated-context rule. Two independently parked CPython tasks are
the reference for this link: the resumed task's raised exception must get
its own active exception as context, not the stale or another task's one.
The chosen task schedule is a witness, not an executable scheduler model.

### String translation mapping callbacks

`str.translate_custody` replays bounded, scripted mapping effects. ASCII
translation remembers single ASCII replacements, omitted keys and deletions.
When an ASCII optimization cannot represent a replacement, the wide path
consults that same input position again; it does not reuse the old cache.
The wide deletion scan looks ahead and consults its first nondeleted position
again. The witness checks output codepoints (including lone surrogates), lookup
order and exception identity against each pinned CPython minor. Lean proves
the executable model cannot exhaust its chosen `2 * length + 2` fuel, for
any scripts and input, using a measure that accounts for same-position
retries. This is not a termination claim about arbitrary Python callbacks.
Concrete dict subclass dispatch and Molt guest conformance remain separate.

### Named projections from existing differential programs

Some existing programs emit more observations than one model can express.
The checker can execute the exact pinned program and compare only specified
observations. These receipts carry a fixture observation ID and are reported
separately from unprojected fixture receipts. A sibling observation using the
same model, operation and program does not inherit that receipt. A named
projection is still reference evidence, not a run of a native or Wasm guest.

The first projections compare the selected Boolean result and observed truth
calls from seven cases, including the Python 3.14 nested value change, and
two returned strings from the existing translation programs. They do not
claim the unobserved leaf-evaluation trace, direct object identity, mapping
effects, table construction, or equivalence of any complete program.

### String partition choice and operand identity

`str.partition_custody` compares `partition` and `rpartition` over Python
code points, including lone surrogates and overlapping separators. On a hit,
the middle slot holds the original separator, including a string subclass.
On a miss, the direction-appropriate outer slot holds the original receiver
with its concrete type. Other slots have base string type. The script checks
these results, concrete types, and non-string or empty separator errors against four
pinned CPython releases using subclasses whose conversion, equality, and
length methods would raise if invoked. The model proves that successful
splits recombine and that its result slots retain the designated operand.
It is not a proof of the Rust byte-search refinement or allocation custody.
The model does not compare incidental aliases involving slices or singleton
strings, or validate the descriptor's wrong-receiver and keyword behavior.

The partition search also proves a directional nearest-match contract.
A returned offset contains the separator and excludes every earlier offset
in that direction; a miss excludes every offset for a nonempty separator.
Any independently established nearest offset therefore agrees with the
model. A reverse offset is measured against reversed code points. This can
validate a separate search implementation once its byte offsets have been
related to the model's code point offsets. The proof itself does not establish
that byte-level relation. A separate bounded surrogate-preserving byte search
check compares CPython string values on 44,800 directional input pairs per
pinned release; it does not execute Molt. Four named existing partition fixture results also
bind to the model; that projection checks values, not operand identity.

### Alignment of searches over encoded text

The shared encoded-text model bridges byte matches to code point matches
under two conditions: a codeword's lead byte never occurs inside another
codeword, and equal encoded prefixes identify the same first code point.
It proves that nonempty needle matches start at code point boundaries, that
byte and code point occurrences correspond, and that byte offsets preserve
the order of code point offsets. Thus a nearest byte match in either
direction selects a nearest code point match, with absence reflected by
the same occurrence equivalence.

The mathematical surrogate-pass byte encoder satisfies those conditions
for every code point through U+10FFFF, including individual surrogates.
Its words decode injectively, and every produced value is an octet. The
JSON encoding operation compares the mathematical words to CPython.
This does not prove that the actual Rust encoder implements the quotient
formula or that a Rust search helper returns a nearest byte match. Release
performance and compiled guest correctness remain separate checks.

### Ordinal construction and extraction

`builtin.character_protocol` models `chr` for built-in integers (including
bool and integer subclasses), one selected `__index__` callback returning an
exact int, wrong result type, original exception identity, and rejection when
only `__int__` or an instance-only `__index__` is available. Numeric
float conversion is not accepted, but an actual class index slot is. It models `ord`
for physical str, bytes and bytearray payloads, including subclasses: no
Python length, iteration, indexing or conversion callback is called.
A surrogate is one code point; a pair of surrogate code points is not one
character. Unicode uses the same bounded code point type as the storage
spec, and bytes use bounded octets. Lean proves the admitted code point
round trip, one callback on the modeled index path, and empty callback traces
for ord. The checker exercises boxed-size boundaries, signed huge values,
subclass overrides, exact result kinds and exception identity against CPython.
The Python 3.12 target rejects values beyond signed C int with OverflowError;
3.13–3.15 instead use ValueError for all out-of-Unicode-range ints.
That distinction also applies after successful integer index conversion.

See [CPython builtin implementation](https://github.com/python/cpython/blob/v3.15.2/Python/bltinmodule.c)
and the pinned executions. The model does not describe warnings for
an integer-subclass callback result, descriptor or lifetime interactions,
CPython diagnostics, Molt object layout, or compiled guest parity.
The linked checker executes the exact `builtin_chr_ord.py` fixture and
compares eight return values and eleven caught exception classes. The
projection does not compare exception messages, callback traces or
exception object identity. Compiled-target evidence remains separate.

### Binary hex grouping

`bytes.hex_protocol` models bytes, bytearray and live memoryview (including a
selected strided witness) once their logical byte sequence is available.
Group conversion comes before separator length and type validation, even for
an empty receiver or when grouping is disabled. The bounded error surface
covers original exceptions from index and length callbacks, C-int overflow
on 3.12–3.14, and signed `Py_ssize_t` overflow on 3.15. A valid ASCII
separator is ignored for zero width. Positive grouping counts from the
right; negative grouping counts from the left. Results are sequences of
ASCII code points, not UTF-8 strings, so a NUL separator remains observable.
An overridden separator length does not change the Unicode storage kind.
The reference rejects a wider internal string even when its first unit is ASCII.
Lean proves each unseparated byte yields two digits, every nibble renders
as a lowercase hex digit, no leading separator, and no separator callback
after a failing index callback.

The oracle executes real CPython methods with bounded inputs on each pin.
Its model does not specify receiver reentrancy, released views, every
malformed callback return, memory exhaustion, or native/Wasm layout.
[CPython's rendering source](https://github.com/python/cpython/blob/v3.15.2/Python/pystrhex.c)
and the [3.14 caller](https://github.com/python/cpython/blob/v3.14.10/Objects/bytesobject.c)
explain the source boundary. The linked checker executes the exact
`bytes_hex_fillchar_parity.py` fixture and compares six named successful
hex calls. This does not credit the fill-character results or the
invalid-argument diagnostic, and its divisible-length examples cannot
distinguish the direction of grouping; the separate oracle tests that.

### Binary hexadecimal parsing

`bytes.fromhex_protocol` covers the shared decoder for bytes and bytearray,
including selected class constructors. ASCII whitespace belongs between
whole bytes, not between nibbles. An actual str is checked for its first
non-ASCII code point before hex grammar, even when an earlier ASCII
character would fail. A buffer is parsed in byte order instead. CPython
3.12–3.13 accept only str and report a dangling nibble's next position;
3.14–3.15 use the odd-digit diagnostic and admit contiguous buffers. In the
scripted PEP 688 provider cases, they request a simple buffer, release it
after parsing, and only then call the subclass constructor on success.
Both constructor families receive exact bytes, including the bytearray
subclass. The model preserves original acquisition and constructor
exception identity and proves Unicode precedence, no intrabyte whitespace,
no constructor on decode failure, and no buffer export on earlier versions.

The reference checker exercises actual pinned CPython methods including
str subclass hook bypass, contiguous or released views, and the absence of
coercion through `__str__` or `__bytes__`.
[CPython source](https://github.com/python/cpython/blob/v3.15.2/Objects/bytesobject.c)
and [PEP 688](https://peps.python.org/pep-0688/) anchor the buffer boundary.
The linked differential program binds 11 public call traces to this same model.
Its replay checks declared raw input units and the observed argument type,
exact diagnostic class and message before normalization, callback order,
and exception identity. This also
distinguishes provider release after malformed data from a failed acquisition
and distinguishes release from a subclass constructor. The reference result
does not establish Molt guest behavior.

Unusual native exporters, finalizer effects of a failing release, class
metatype overrides, allocation failure, and actual Molt dispatch remain
outside this reference model. This is not compiled guest evidence.

### Base exception state restoration

`exception.state_restoration` models the stable-key dictionary part of
[CPython's state restoration](https://github.com/python/cpython/blob/v3.15.2/Objects/exceptions.c#L224-L261).
It visits stored pairs in order, reads a later value after any previous
setter callback, and stops at the first failure without rolling back
published attributes. Dict subclass iteration and subscription hooks are
not called. The linked fixture distinguishes the live later value from a
snapshot, checks what the setter observes on entry, and compares
setter exception identity, invalid-key failure,
non-dict admission and the None no-op. It does not model insertion or
deletion during traversal, arbitrary descriptor behavior, object
finalization or compiled guest correspondence.

### Surrogate-pass byte streams

`text.surrogatepass_encoding` specifies the exact UTF-8 surrogate-pass
bytes of Python code points, including isolated surrogates. Two adjacent
surrogates remain separate encoded words; they do not become the
supplementary scalar in the same string. The named differential projection
compares selected character bytes and the first and last encoded fragments
of forward, reverse, strided and empty slices. Source slice lengths and
checksums select the observations; they are not predictions of this
encoding model. Strict errors, decoding, character singleton identity,
and the production indexing and fused ordinal paths require separate
evidence.

`sequence.repeat_admission` observes exact list, tuple, str, bytes and
bytearray multiplication by a single custom count. The operands are evaluated
before numeric or reflected dispatch. A returned value or exception ends
that path; only a declined numeric operation reaches the count's index hook.
The source fixture checks the ordered callbacks and typed results in both
operand orders. The model does not claim allocation, integer-width boundary,
subclass, explicit descriptor, in-place, or compiled guest coverage.
See [CPython's abstract numeric dispatch](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c).

`sequence.list_repeat_storage` extends the admission rule with exact list
syntax, built-in copy and in-place descriptors (including a passive
subclass), an index-callback mutation, and a normal or failing count.
The numeric value path rebinds the syntax target without modifying the
old list. Direct descriptors bypass numeric hooks. A repeat sees storage
after the count callback, and the model distinguishes new storage from
an in-place update. The fixture checks the actual return type, alias,
payload and original storage. This is not a lifetime or guest proof.

`sequence.bytearray_repeat_storage` observes bytearray copying and in-place
repetition after a count callback, including a passive subclass. It checks exact
result type and alias identity, mutation retained when conversion raises the
original exception, active and released buffer views, and the distinction
between count overflow, impossible storage size, and denied exported resize.
The supplied scenarios exercise clearly out-of-range products, not the exact
version-specific allocation ceiling or allocation success near that ceiling.
Only the named fixture and admitted CPython coordinates establish this
reference evidence. Native and Wasm parity remain separate.

`builtin.zip_step` observes successive calls after acquiring the child iterators.
A strict short row does not read later arguments; if the first child ends, the
tail check consumes just the first extra value or propagates the first non-stop
error. Ordinary zip preserves a child stop; strict zip clears child stops during
its length check. Later calls start from the current physical cursors, including
when two arguments name the same iterator. The earlier map and zip projections
and the new state-threaded zip reference share `Lockstep.round` for pull and
tail-probe decisions. Existing projections retain their cursor representations.
The scripted empty result checks public no-argument exhaustion rather than a
native slot returning without an error. See [PEP 618](https://peps.python.org/pep-0618/)
and CPython's `zip_next`. This slice does not model iterator acquisition,
reentrant strictness changes, cache ownership, finalizer order, or compiled
correspondence.

### Terminal custody in all and any

`builtin.truth_fold` reuses the shared iterator slot outcomes and a single
polarity-parameterized fold. The first deciding truth result leaves the tail
unread. The iterator is released before terminal iterator StopIteration is
cleared; a StopIteration from truth testing propagates by identity instead.
Reference release is not the same as object finalization when an escaped
alias or traceback owns the value. Acquisition failures are checked in the
fixture, not modeled by this operation. The reference checks cover the
listed bounded witnesses and do not establish compiled guest behavior.

### Bytearray extension from an ordinary iterable

The executable model for `sequence.bytearray_extend` reuses the shared
`NextProtocol.Step` type. It consumes a bounded schedule with distinct
iterator-acquisition and source-hint observations, then stages converted
bytes. A hint error cannot run the schedule, conversion or iteration errors
cannot publish staged bytes, and a borrowed receiver rejects a nonempty
suffix while keeping earlier callback effects. The CPython checker observes
the original iterable's hint rather than the acquired iterator's hint, plus
exception identity and destination changes. See
[CPython's bytearray implementation](https://github.com/python/cpython/blob/v3.15.2/Objects/bytearrayobject.c)
and the [exact witness](../tests/differential/basic/bytearray_extend_hint.py).
This is not allocator, buffer-source, native ABI, or compiled guest parity.

### File-free loader transaction

`import.loader_transaction` is a bounded observation attached to the existing
import admission module. It takes one finder, one custom loader and one key.
The inputs distinguish fresh import from reload and independently vary
presence of `create_module` and `exec_module`. The fixture always provides a
callable legacy `load_module` that installs a replacement. The observation
records `exec_module` and `load_module` lookups and whether the key was
present at each lookup, method calls, error class, final registry state, and
retention of the preexisting reload object.

CPython 3.12 through 3.14 still probe for `exec_module` as part of legacy
loader admission. CPython 3.15 removes that probe and the `load_module`
fallback, but `module_from_spec` **still** checks for `exec_module` before
publication when `create_module` is absent. With neither modern method, 3.15
publishes provisionally, fails on the required execution lookup, and rolls
back a fresh entry. A reload with no execution method preserves its entry.
The contract basis is CPython's `Lib/importlib/_bootstrap.py`
(`module_from_spec`, `_load_unlocked`, `_exec`) at each pinned version and
the import protocol in PEP 451. This does not model arbitrary registry
changes, concurrent imports, custom descriptor failure or callback reentry, noncallable methods, missing
legacy methods, a non-None create result, cached built-in loader types,
standard loader method availability, or native/Wasm parity.

### Exact float and integer comparison

`number.float_int_compare` describes exact built-in Python integers compared
with exact IEEE binary64 floats. The scoped fixture crosses sign, signed zero,
subnormal and normal exponents, the 53-bit integer precision boundary, the
largest finite values and infinities, and quiet NaN. Each row checks all six
rich comparisons in both operand orders. The input bit patterns distinguish
the zero signs; both have the same numeric order.

A finite float is compared as a binary rational using only exact integer
arithmetic, rather than converting the integer to a rounded float. Lean also
checks the arithmetic rule used by a truncation-first comparison: if the
integer parts agree, only the sign of a remainder smaller than one unit can
decide the comparison. This does not validate production truncation, fractional
sign extraction or compiler lane selection. Subclasses, reflected methods,
non-binary64 floats, conversions, hashes and compiled backend parity are outside
this observation. The reference is CPython's `float_richcompare` in
`Objects/floatobject.c` at each pinned version.

### Exact integer gcd and lcm

`math.gcd_lcm_exact_ints` describes both variadic operations on exact
built-in integers. Each operation ignores the sign of its inputs. The
empty results are gcd zero and lcm one; a zero input makes lcm zero.
The model uses unbounded integer magnitude. Lean proves the universal
divisibility characterizations of each result across the whole list,
rather than requiring the runtime and spec to use the same reduction
order or algorithm.

The Python references are the pinned CPython definitions in
`Modules/mathmodule.c` (3.12 through 3.14) and
`Modules/mathintegermodule.c` (3.15). This exact integer slice does
not cover `__index__` admission and callback behavior, subclasses,
bool, noninteger Python exceptions, or produced native/Wasm guest behavior.

### Bounded gcd and lcm index conversion

`math.gcd_lcm_index_protocol` applies the same typed index conversion
observer as `builtin.range_index` before the existing gcd or lcm fold.
It records left-to-right callback positions on up to sixteen arguments,
propagates an observed callback exception with its identity, and stops
without observing the suffix on failure. A known absorbing result may
skip arithmetic, but not later index conversion. This observer also
records missing index and non-integer callback returns, including the
different CPython 3.15 diagnostic for the fixed top-level witness.
This does not model arbitrary callable names, argument-evaluation side
effects, subclass identity, object ownership, or compiled guest behavior.

### Exact integer byte conversion

`number.int_byte_conversion` specifies explicit-width `int.to_bytes` for
exact integers and `int.from_bytes` for exact bytes and bytearray input.
The natural digit model proves emitted-byte bounds, encoded digit count and
both byte orders' unsigned roundtrip for values that fit. The signed decode
uses the half-modulus boundary and offset; Lean proves both signed branches
for valid digit residues and endian equivalence. Nonzero width admits
unsigned values in [0, 256^width) or signed values in its two's-complement
range. Encoding an unsigned negative rejects it separately from excessive
magnitude. Empty input decodes to zero. Zero-width signed -1 encodes to
empty only on the pinned CPython 3.12; it raises OverflowError on 3.13–3.15.

Reference: CPython `int_to_bytes_impl`, `int_from_bytes_impl` and its
long-byte-array primitives in `Objects/longobject.c` at each pinned release.
The executable JSON wire is limited to 32 bytes and bounded integers for
practical checks, not a Python or Molt language limit. Default arguments,
`__index__`, truth conversion, arbitrary exporters/iterables, subclasses,
identity, other argument exceptions and actual compiled Molt output are
separate concerns.

### Exact integer combinations and permutations

`number.combinatorial_selection` covers exact built-in integers for
`math.comb(n, k)` and `math.perm(n, k)`, including explicit `None`
for the permutation count. The replay wire accepts n and k from -4
through 40, and full high rows for n = 67 and 100. The reference keeps
arbitrary-precision integer results. With a supplied count, negative n
takes precedence over negative k; with `None`, negative n takes the
factorial domain-error path. A valid nonnegative k greater than n yields
zero.

Lean proves the split law for falling products, positivity, the
factorial decomposition for permutations, the combination diagonal,
and the selected dispatch rules. The executable checker compares the
results and error messages with each pinned CPython. The model does not
cover arbitrary index callbacks, resource limits, or compiled Molt
behavior. The current Molt runtime diagnostic for negative n and None
is a separate regression candidate. See the CPython implementations
in [3.14's math module](https://github.com/python/cpython/blob/v3.14.10/Modules/mathmodule.c)
and [3.15's integer math module](https://github.com/python/cpython/blob/v3.15.2/Modules/mathintegermodule.c).

### Exact integer square root

The `number.integer_sqrt` operation models `math.isqrt` on built-in exact
integers. It returns the greatest natural number whose square does not
exceed the input, and preserves the negative-integer `ValueError` and
message. Lean checks the lower and upper square bounds. The replay wire
limits integer magnitudes to 512 bits; the Lean arithmetic has no such
limit. The CPython differential checks cover word boundaries, negative
integers, and neighboring values around exact squares.

This does not establish `__index__` admission, subtype or callback
behavior, or native and Wasm runtime correspondence.

### Bounded exact integer factorial

`math.factorial_exact_lp64` models `math.factorial` for exact built-in
integers, after object admission. Lean reuses the diagonal falling product
from combinatorial selection and proves zero, successor multiplication, and
positive results. The arithmetic uses arbitrary-precision naturals; the
JSON wire admits successful inputs only on [0, 256]. Negative inputs with
magnitude smaller than 2^256 produce `ValueError`, including values below
C LONG_MIN. Above 2^63−1, positive inputs smaller than 2^256 produce the LP64
`OverflowError` with the actual C LONG_MAX in the diagnostic. The wire
rejects the untested success gap [257, 2^63−1] instead of computing it.

The pinned CPython sources are [3.12.16](https://github.com/python/cpython/blob/v3.12.16/Modules/mathmodule.c#L2010-L2046),
[3.13.18](https://github.com/python/cpython/blob/v3.13.18/Modules/mathmodule.c#L2019-L2055),
[3.14.10](https://github.com/python/cpython/blob/v3.14.10/Modules/mathmodule.c#L2018-L2054), and
[3.15.2](https://github.com/python/cpython/blob/v3.15.2/Modules/mathintegermodule.c#L691-L727).
The replay checks full integers and exception class/message against CPython
on a 64-bit C-long host. The standalone differential fixture avoids the
huge positive boundary; that boundary is oracle-only until an early
product guard is verified. This is not coverage of `__index__`, bool or
subclass admission, allocation failure, the product's platform width, or
native and Wasm runtime correspondence.

## Binary padding and receiver identity

`bytes.padding_identity` models admitted bounded widths for `center`, `ljust`,
`rjust`, and `zfill` on bytes and bytearray, including both receiver subtype
families. It observes exact output octets, base result type, and reuse of an
exact immutable receiver only when no padding is required. Center padding
preserves the odd-width/odd-margin direction; zfill preserves an initial sign.
Lean proves that widths at or below the input length cannot truncate the
payload, that exact unpadded bytes retain the receiver, and that neither padding
nor mutable and subtype receivers take that identity shortcut.

The model uses the existing binary receiver and octet types. Affix admission,
tab expansion, argument conversion and error ordering remain separate:
this operation covers values after admission, not user callbacks or allocation
failure. See CPython's [shared binary string methods](https://github.com/python/cpython/blob/v3.15.2/Objects/stringlib/transmogrify.h).
The checker also verifies nine named outputs from the existing center-padding
differential fixture; its wider identity observations are not compiled guest
or language-level identity claims.

## Cold-loader writes to the live registry

`importlib.live_registry_writes` observes one absent name and two distinct
ordinary dictionary registries. Four cold-loader schedules isolate publication
after `create_module`, successful result selection after an `exec_module`
replacement, and error rollback after the same replacement. Lean proves that
creation publishes to the registry active after construction, success reads
the live replacement, and failure rolls back the active entry while preserving
the old registry. The oracle checks both dicts and the original error identity.

Four additional schedules cover observable `spec.name` reads during insertion,
completion pop, and reinsertion. A callback can rebind the live registry, but
each operation uses its already selected receiver. A name-read error during
insertion retains the callback's prior write and resets initialization without
entering the loader's rollback handler.

Three successful schedules distinguish retaining the originally created module,
replacing it, and replacing it with an original-module finalizer that rebinds
the registry. When the pop succeeds, the local assignment retires a replaced
original before the reinsertion receiver is selected. The oracle compares
callback order and which dictionary received the replacement.

Four receiver-lifetime schedules distinguish the ordinary dictionary's
temporary receiver reference from the originally created module's local
reference. When a `spec.name` callback replaces the live registry in an
insertion, completion pop, or final set, a witness owned solely by the old
dictionary is retired before the next callback. The operation still uses
the captured receiver. Holding the old dictionary suppresses its retirement
within the observation interval. These are serial exact-dict observations:
they do not establish general finalizer liveness or a Rust lifetime proof.

Three failed-load schedules isolate the created module retained by a
traceback from the transient exact-dict receiver. In the tested insertion
name-read failure and rebinding execution failure, the old dictionary's
witness retires before the initialization flag is cleared and before the
caller catches the original error. The newly created module survives until
the caller removes the final traceback reference. A retained traceback
control distinguishes clearing the exception field from actually releasing
the referenced frames. This observes the pinned CPython error paths, not
Molt's representation of general traceback observability.

Five versioned legacy schedules exercise a replacement registry, a legacy
callback error, a missing entry, a read-only loader attribute, and an unrelated
metadata error. [CPython 3.12–3.14's fallback](https://github.com/python/cpython/blob/v3.14.10/Lib/importlib/_bootstrap.py)
uses the installed entry, not the loader's return value. A callback error can
move its already published entry to the end and preserve the original error
without initializing metadata. Metadata runs after successful publication:
read-only loader assignment does not stop the remaining setup, but a
non-attribute metadata read error propagates without removing the entry.
[CPython 3.15](https://github.com/python/cpython/blob/v3.15.2/Lib/importlib/_bootstrap.py)
does not call the removed fallback; the matched legacy-only loader reaches
construction and fails on missing `exec_module`, rolling back its entry.
The executable checker verifies the version cutoff, callback order, committed
dict entries and order, output identity, and selected metadata. Lean proves
the specified cutoff and the two distinct error boundaries of these schedules.
This extends the same operation, not discovery/Quint, and does not certify
legacy loader support in a compiled Molt program.

This is a narrow, serial boundary from [CPython's loader transaction](https://github.com/python/cpython/blob/v3.15.2/Lib/importlib/_bootstrap.py).
It does not prove arbitrary spec callbacks, custom mappings, lock ordering,
dotted imports, reload, traceback-owned lifetimes, or native and Wasm conformance.
Existing import-admission observations still own discovery and parent resolution.


## Integral math protocol dispatch

`math.integral_dispatch` shares the existing rounding protocol model and
distinguishes `math.floor`, `math.ceil`, and `math.trunc` from builtin
`round`. The exact-float fast case is checked over a finite quarter grid,
plus NaN and infinity error classes. Non-float objects first use the
corresponding type-level special method; the return value passes through
unchanged, including `NotImplemented`. On CPython 3.12 and 3.13, a descriptor binding `AttributeError` propagates.
The new helper in 3.14 and 3.15 treats that binding error as an absent hook.
Floor and ceiling can then use float conversion, trying the index protocol
only without a float conversion slot; truncation raises the missing-hook
`TypeError`. A callback's own `AttributeError` and a non-attribute binding
error still propagate. The two-call binding replay covers a descriptor that
replaces its own hook and the float slot before raising: modern floor and
ceiling observe the new float slot on the first call without restarting
special lookup, and the next call observes the replacement special hook.
The no-mutation replay is a control for the old float slot.
The large-int case exercises preservation of the
exact result without coercion to float. The checker is replayed against four
pinned CPython versions; see [the CPython implementation](https://github.com/python/cpython/blob/v3.15.2/Modules/mathmodule.c).
This does not establish arbitrary IEEE conversion, frontend intrinsic
routing, or native and Wasm parity.

## Product accumulation

`math.prod_lifecycle` checks iterator acquisition and pull order, preservation
of an empty input's start object, exact integer prefixes, and custom and
reflected multiplication, including a callback returning `None` as a real
accumulator. It distinguishes that result from multiply failure and checks
that failure stops before pulling the next operand. This finite model does
not cover arbitrary floating-point products, finalizer order, keyword binding
or compiled guest parity.

## Accurate floating-point sums

`math.fsum_reduction` specifies round-to-nearest-even for bounded exact
binary64 inputs on the 2^-1074 lattice, including both sides of a
multiple-partial halfway case. It uses exact integer accumulation and the
same tie rule as the remainder model, not the runtime summation algorithm.
Separate traced special-value cases distinguish opposite infinities,
NaN, signed zero, deferred infinity errors, and later iterator or conversion
errors. The same event model admits exact ±1e308, with checked early overflow,
nonfinite reset, and precedence over a pending mixed-infinity error.
This does not qualify arbitrary intermediate overflow, floating-point
status flags, finalizer order, or compiled parity.

## Binary64 fractional and integral parts

`math.modf_binary64` starts after float conversion and delegates encoding
to the exact remainder model's shared binary64 magnitude functions. For
finite inputs it decomposes scaled magnitude into a whole-unit quotient
and remainder. It proves reconstruction in scaled units, a remainder
below one, and signed-zero results for zero whole or fractional parts.
Infinity pairs with the input's signed zero. The pinned CPython host
references preserve both quiet and signaling NaN input words in both
results, which the checker compares as bytes rather than float equality.
It does not qualify floating-point status flags, custom conversions, other
hosts, or NaN transport in compiled Molt guests.

## Mean stage custody

`statistics.fmean_weighted_custody` checks the wrapper supplied by the
pinned CPython library on current main. The weighted path retains a list
or tuple, or materializes other weights before calling the numerator
provider. It remaps numerator ValueError (including subclasses), but
not materialization, denominator, or division failures. It checks for
zero denominator only after the numerator succeeds.

The oracle supplies controlled stage outcomes by temporarily replacing
`statistics.sumprod` and `statistics.fsum` inside its CPython process,
checks that both providers see the same prepared list, and checks that
division can return its object unchanged. The Lean model covers stage
order and selected exception classes, not object identity or exact
numeric results. Existing `math.sumprod_lifecycle` and
`math.fsum_reduction` remain independent arithmetic and iterator
observations.

`statistics.fmean_unweighted_custody` checks the prior length decision and
consumption of up to 64 values using a synthetic reducer. For sized input,
the divisor is the reported length, even when the yield count disagrees.
For unsized input, it is the number of values consumed. In 3.12 and 3.13
the unsized branch hands a lazy iterator to the reducer outside the caught
length error's handler.
In 3.14 and 3.15 acquisition occurs before the reducer, inside the handler.
An acquisition or reduction fault therefore has a different observable
order or exception context in the two groups. A successful length of zero
does not bypass callbacks or hide an error during reduction.
Sized inputs to the extended JSON observation must fit a signed 64-bit length.
Supplying `yield_count` opts into the explicit `divisor` result. Older one-item
requests without that field retain their original input and output shape.
The observation does not certify arbitrary iterator behavior, floating-point
arithmetic, nested exception state, or any actual Molt guest.

## Pairwise products with observable effects

`math.sumprod_lifecycle` checks both iterator acquisitions, ordered
left-then-right pulls, immediate propagation of a pull or arithmetic error,
and distinguishing a length mismatch from an error on the other side. It
models exact integer accumulation and the effects of generic multiply and
add failure. This model does not certify float products, lifetime ordering
or the current compiled standard library. A separate source replay can
test the materializing implementation without confusing it with guest
execution.

The same operation’s slot-snapshot controls cover a subclass of the native
`map` iterator on either side of the paired call. The next slots are
captured after both acquisitions. A concrete native advance survives a
later class rebind, while a generic Python slot still looks up the current
method. Rebinding during acquisition is visible to the snapshot. A
separate callback trace checks this distinction without inferring it from
the numeric result. See CPython's
[`math_sumprod_impl`](https://github.com/python/cpython/blob/v3.15.2/Modules/mathmodule.c#L2138-L2190).
This covers the listed subclass controls, not arbitrary descriptors,
other consumers' snapshot rules, or compiled guest execution.

The same operation checks integer-prefix admission against CPython on LP64.
It compares a fixed cancellation suffix after prefixes that differ only in
whether an operand, product, or running addition exceeds signed C long.
An out-of-range operand can end the optimization even when multiplied by zero.
Values outside one internal integer digit do not by themselves end it. The
checker proves that any admitted pair preserves the exact integer sum and
compares the observable witness with each pinned CPython version. It does not
model general float arithmetic or assign LP64 behavior to other reference ABIs.

Five generic-path traces check bounded ownership and finalizer order for
two pairs. A replaced accumulator retires before that pair's operands; an
aliased product retained as the result does not retire early. A failed
multiply, failed add, or unequal length retires the iterators before the
accumulator and live operands. Normal return transfers the owned result
after iterator cleanup. The fixtures exercise acyclic Python objects and
compare observable callbacks and result type; they do not model cycles,
arbitrary user retention or the compiled runtime.

## Distance operand materialization

`math.dist_custody` models materialization of each non-tuple operand before
dimension validation and before any coordinate conversions. Tuple subclasses
use their tuple storage without invoking overridden iteration or length.
For the generic iterable in the oracle, CPython 3.12 and 3.13 request a length
hint on the source after acquiring its iterator; 3.14 and 3.15 omit that hint.
After admission, conversions alternate left and right and stop at the
first failure. The exact reference grid covers lengths zero to two, captures
error identity and check order, and represents only integral unit differences.
See CPython's [distance implementation](https://github.com/python/cpython/blob/v3.15.2/Modules/mathmodule.c#L1966-L2041)
and [tuple materialization](https://github.com/python/cpython/blob/v3.14.10/Objects/abstract.c#L1996-L2040).
Full floating-point precision and compiled Molt conformance remain separate.

## Failed tuple acquisition and finalizers

`tuple.failure_custody` models the order in which the temporary iterator and
previously yielded values retire when a next callback raises. CPython 3.12
and 3.13 release partial tuple values in reverse order before the iterator.
CPython 3.14 and 3.15 release the iterator first for zero through seven values
and release the values first at eight and beyond. The change corresponds to
the buffer-to-list transition in
[CPython's tuple materialization](https://github.com/python/cpython/blob/v3.15.2/Objects/abstract.c).
The fixture uses the same checked acquisition rule for `tuple()` and the two
general iterable operands of `math.dist`. This does not establish memory
allocation failure handling or compiled Molt conformance.

## Binary64 spacing

`math.ulp_binary64` accepts an exact binary64 word and returns the exact
word for the spacing at its absolute value. The finite gap is proved in
units of the minimum positive subnormal, with the boundary between a
subnormal result and a normal power of two checked explicitly. The
largest finite value uses the gap to its predecessor, not infinity.
The reference checker includes both signs at every exponent, selected
fraction fields, exact NaN payloads on the four pinned CPython hosts,
and deterministic raw-bit additions. Conversion effects and compiled
Molt runtime representation are outside this observation.

### Explicit-step binary64 nextafter

`math.nextafter_steps_binary64` accepts two unsigned binary64 words and a
nonnegative integer step count; it returns exact binary64 bits. It treats
both zeros as the same position for distance, but an intermediate zero
uses the starting sign and arrival uses the destination's exact bits.
The Lean theorems prove exact arrival, remaining distance, intermediate
zero sign, and the precedence of zero steps and the first NaN. This
observation does not cover the one-step library path, argument binding,
conversion callbacks, or any Molt product execution.

### Binary64 fmod after argument conversion

`math.fmod_binary64` accepts the exact words of both converted operands.
NaN inputs take precedence over domain errors. A zero divisor or infinite
dividend is a domain error only without NaN inputs. For finite operands
the model takes the unsigned remainder in units of the least subnormal
and applies the sign of the dividend, including for zero. This is
truncating remainder, not Python's floor modulo or IEEE nearest-even
remainder. The Lean theorems prove the finite remainder bound and
quotient law in these units, the special case precedence and signed zero.
The checker compares the encoded finite results against the actual CPython
operation. This is not a proof of every binary64 encoding property, a
specification of NaN payloads, or an observation of a compiled Molt guest.

### Dictionary popitem and deleted slots

`dict.popitem_custody` projects an ordered dictionary with deleted positions.
It removes the newest live pair, and reports `KeyError` when none remains.
It uses the same semantic entries as the existing dictionary model. The
proofs preserve the order of the remaining live entries and show that
leading holes in the newest-first traversal cannot prevent selecting
the next occupied slot. The reference fixture separately checks identity
of the returned key and value, and absence of key and subclass hooks.
These are single-operation observations, not a claim about destructor,
allocation, garbage collection, or iteration-under-mutation behavior.

### Range sequence equality and hash inputs

`builtin.range_hash_geometry` gives both ranges' normalized hash inputs
and the resulting equality decision. It uses the existing exact range
length. Empty ranges ignore both endpoints and step; singletons keep
only the first value. For longer ranges the first value and step, with
the length, determine the entire sequence. The Lean proof goes in both
directions, obtaining the length and the first two available positions
from equality of the generated sequences. Therefore equal ranges
produce equal inputs to any deterministic hash combiner.

The oracle observes CPython's iterator length hint and first positions
without constructing the entire sequence or calling host-sized `len`.
It also checks that CPython hashes this normalized tuple and uses equal
ranges interchangeably as dictionary keys. The Lean operation does not
compute the numeric tuple hash or attest compiled runtime behavior.

`itertools.islice_constructor` is a bounded reference for the three explicit
constructor bounds, including None and failing index callbacks. It preserves
callback order, distinguishes the stop, indices and step errors, and observes
when a direct iterator exception retains its identity and enclosing exception.
This does not cover arity, subclasses, allocation, target-sized conversion,
or compiled Molt behavior. The existing custody operation covers bounded
iterator pulls after admission.

`itertools.predicate_iterator` traces bounded sequential `takewhile` and
`dropwhile`: source exhaustion may resume, a false predicate latches
`takewhile` or puts `dropwhile` into direct passing mode, and source exhaustion
payloads differ from fresh wrapper stops. Predicate, truth and source callbacks
are observable; the fixture checks that a live wrapper retains both components.
Reentrancy, destructor order, unbounded schedules and compiled Molt behavior
are outside this observation.

`itertools.source_proxy` combines the sequential iterator state with the
existing positional-expansion rules. It observes resumption after a source
stop, `filterfalse` with None, bool or a callback, and `starmap` conversion of
a bounded custom argument iterable. For that conversion, Python 3.12–3.13
consult the original iterable's size callback; Python 3.14–3.15 skip it.
This reference does not change or model mixed and multiple-star lowering.

`itertools.compress_custody` specifies bounded sequential advancement of data
and selectors, including when both inputs are the same iterator. Data errors
and exhaustion prevent a selector read; a failed selector consumes the
datum. The fixture distinguishes source exception identity from selector
truth failures and tests resumption. It does not cover destructor order,
reentrant mutation or actual compiled Molt behavior.

`itertools.cycle_source_release` observes the transition from consuming the
source to replaying the cache. It models recoverable source errors, the empty
cache, and the order of a sole-owned source's finalizer relative to replay.
A bounded finalizer can call `next` on the cycle. With the GIL, CPython
3.12–3.13 use the live index after reentry, while 3.14–3.15 use a saved zero
index for the outer call. The model excludes non-GIL ownership, externally
retained sources, cache mutation, and compiled Molt behavior.

`itertools.groupby_custody` specifies bounded sequential requests across a
parent and its current and stale group cursors. It models resumable ordinary
source exhaustion, key and source errors, asymmetric target-first equality,
same-object shortcut, and truth-conversion failure. The reference retains the
last current value and key when a source request stops. It does not model
nested callback reentry, finalizer ordering, actual object reference counts,
or compiled Molt behavior.

`itertools.batched_custody` models bounded sequential source polling and
retirement after each request. A loose short batch preserves the source for a
later request. An empty stop, a strict short batch, and an arbitrary source
exception retire the iterator. The reference observes suppressed upstream
StopIteration payloads and distinguishes upstream errors from the strict
wrapper error. Reference lifetime, reentry and compiled Molt behavior are not modeled.

`itertools.batched_construction` separately models target-version keyword admission,
width conversion failure or overflow, truth callback success or failure, body
width validation, and source acquisition order. Python 3.12 rejects the strict
keyword before callbacks. Python 3.13 and later convert width, then test strict
truth before the body, even when the width is invalid or the source would fail.
The fixture observes up to three callback events and preserves callback exception
identity. Allocations, subclass routing, truth length fallback, finalizers,
and compiled Molt behavior remain outside this reference contract.

`itertools.accumulate_custody` separates two successful release boundaries:
a source operand's finalizer sees the old total, while a displaced total's
finalizer sees the replacement. A nested request during the first boundary
can advance the input and install a total that the outer request overwrites.
The failed-callback case represents an operand kept alive by its traceback;
it does not install a replacement. The reference is bounded to these
sequential GIL traces and does not model arbitrary object aliases, allocation
failure, free threading, or compiled Molt behavior.

`itertools.tee_frontier` models a buffered read during the source's callback
and rejection at the next unbuffered position while the source is running.
It distinguishes caught and propagated reentry, consumed source attempts,
source stop without a retained payload, and an upstream error which keeps its
identity. The model's logical buffer has no storage block representation;
the Python fixture also crosses physical block boundaries. Finalization,
collection and concurrent threads are outside this contract.

`itertools.tee_block_retirement` separately checks reentry from a value's
finalizer, after the new block becomes visible but before the retiring
reader's offset resets. A lagging peer can keep the block alive. When a
peer has prefetched a full successor block, a destructor that reads again
can step past that successor, and the outer request restarts from the live
block's first value. This models a bounded GIL observation, not arbitrary
destruction schedules, garbage collection, or compiled backends.

## Pairwise source retirement

`itertools.pairwise_custody` runs a bounded scalar pull model against actual
CPython. The first pair takes two successful pulls; subsequent pairs use the
previous item and pull once. A real `None` can be that previous item. The first
upstream stop or exception is returned with its original exception identity,
then the wrapper remains exhausted without another source pull. The model does
not represent callback reentry or result tuple recycling. The independent
Python fixture includes reentry on the first pull. The tests do not establish
compiled Molt conformance or target-specific destructor order.

`itertools.pairwise_result_lifetime` separately models the prior-value edge,
a private result-cache edge on CPython 3.13 and later, and an optional held
first result. A held cache stays unchanged, even when the iterator produces
new pairs. Source exhaustion clears the previous item but retains the cache
until wrapper release. A weak-reference observer checks live values, not
allocator identity. This model assumes regular GIL CPython and no reentrant
finalizers; the linked fixture includes reentry probes outside that subset.

`itertools.pairwise_cache_gc` starts with the existing custody transition for
exactly two operands and a terminal pull. It then tracks the two operand
edges, the optional cache edge, the first operand's optional edge back to
the wrapper, and an optional caller-held result. Its four observations are
operand liveness before dropping the wrapper, after dropping the wrapper,
after dropping the held result, and after explicit cycle collection. The
Lean laws check liveness, bounded fixed points, and a missing cached edge
under a live wrapper. This GIL CPython witness does not model concurrent
collection, resurrection, finalizer callbacks, or a general GC algorithm.
It does not certify Molt guest behavior.

`dict.union_mixed_slots` checks how dictionary union composes the existing
ordered-write operation with Python forward or reflected hooks. The
bounded cases distinguish a new reflected subtype override, an inherited
unchanged reflection, operands of the same type, a foreign right operand
and a left dictionary subtype with a forward override. Only a declined
slot reaches the next scheduled direction; an accepted object or the
original exception ends the operation. The native union observes fresh
exact-dict identity, earlier key position and later value. The witness
does not model arbitrary descriptors, live class mutation, custom value
merging or compiled Molt behavior.

### Heap merge demand frontier

[HeapMergeDemand.lean](lean/MoltPython/Spec/HeapMergeDemand.lean) observes the
[CPython heapq.merge protocol](https://github.com/python/cpython/blob/v3.15.2/Lib/heapq.py)
on sorted exact natural keys. Its frontier holds one staged result per active
input. A demand after a multiway yield pulls only the previous winner; the
single-source tail reopens its iterator and does not apply the key again.
Tied ranks select the earlier source in both directions. The executable
[fixture](../tests/differential/stdlib/heapq_merge_demand_frontier.py) also
tracks the original source exception and absence of pulls at construction
or close. This is a bounded reference model, not a heap implementation or
proof of rich-comparison callbacks, iterator-admission errors, key-triggered
exceptions, runtime ownership, or native/Wasm correspondence.

The same demand machine has a separate
[callback admission fixture](../tests/differential/stdlib/heapq_merge_callback_admission.py).
An initial iterator acquisition raising StopIteration ends the scan without
discarding previously staged inputs. A key raising StopIteration when seeding
or refreshing one source removes only that source; a marked non-StopIteration
error terminates the generator. Surviving tails keep the key-free path. The
fixture distinguishes which calls occur and whether the error is the original
marker. It does not model arbitrary key values, failures reopening the delegated
tail, or user comparison effects.

The [heap tail handoff fixture](../tests/differential/stdlib/heapq_merge_tail_delegation.py)
uses the shared [PEP 380 control dispatcher](lean/MoltPython/Spec/Delegation.lean)
once merge has entered delegation. A send to the staged final head is
consumed by the outer yield, and throw or close there does not call a cursor
method. Once delegation starts, supported controls reach the actual iterator.
StopIteration when reopening the tail is distinct from ordinary iterator
exhaustion: it becomes RuntimeError with the original exception as cause.

### Bounded keyed heap selection

`heapq.selection_clipped` (CPython 3.12–3.14) and
`heapq.selection_unclipped` (3.15) share one bounded entry model for
`heapq.nsmallest` and `heapq.nlargest`. The modeled source yields four distinct
items with two scalar ranks and can advertise a different length. The input can
select competing source and key errors; the observation names the original
winning exception and records every iterator, size, pull and key callback.
The streamed path interlaces pulls and keys, while the sorted path finishes
collecting before calling keys. For `n == 1` the extrema shortcut does not call
`len`. Stable equal-rank outputs preserve encounter order. On the sort shortcut,
3.12–3.14 slice to `n`; 3.15 omits that slice, visible with an underreported size.
See the official [CPython 3.15.2 implementation](https://github.com/python/cpython/blob/v3.15.2/Lib/heapq.py)
and the [differential fixture](../tests/differential/stdlib/heapq_selection_custody.py).
This is bounded reference evidence, not a proof of general heap comparisons,
memory usage, Python object lifetimes, or compiled Molt parity.

### Heap root custody after a rich comparison

The bounded `heapq.pushpop_custody` operation uses a one-slot heap in which
the comparison replaces the current root. A successful rich comparison
result can be retired before the original root. Either finalizer can clear
the heap before a true comparison rechecks it, whereas a false comparison
returns the incoming object without a new root lookup. If the comparison
or its Boolean conversion raises, the original marker wins; the traceback
can retain the old root or the rich result respectively.
See the [CPython implementation](https://github.com/python/cpython/blob/v3.15.2/Modules/_heapqmodule.c)
and the [differential fixture](../tests/differential/stdlib/heapq_pushpop_truth_release.py).
This models the shown finalizer and callback order, not general sift
comparisons or compiled Molt conformance.

## Integer lattice controls for norm rounding

[NormIntegerLattice.lean](lean/MoltPython/Spec/NormIntegerLattice.lean)
proves exact integer inequalities around the matching adjacent-float midpoint
and Newton crossing threshold for guarded integer squared norms. In uniformly
spaced binades, after scaling by the square of the float spacing, the
candidate radicand is at least one integer unit from the crossing threshold
in the direction implied by its position relative to the midpoint. An odd
numerator also excludes an exact fractional midpoint tie. The upper-side
result requires a positive significand below `2^53` and at least 54
denominator bits. These lemmas do not prove the floating residual evaluation,
binade-boundary handling or rounding correspondence of either backend, and
do not authorize a runtime fast path. The existing `math.dist_custody`
model continues to own the separate operand and callback observations.

The same module proves uniqueness of a strict squared-midpoint cell at fixed
spacing. The complex closeness witness has input binary64 words
`3eb68cabcf0ff51f` and `3eb3e92b64766644`. Its exact magnitude rounds to
`3ebe14f727d324b4`; the proof rejects the next value's open cell.
On the pinned Linux x86-64 host, CPython 3.12.16, 3.13.18, 3.14.10 and
3.15.2 report a complex magnitude one ULP higher. At the lower magnitude
as the absolute tolerance and zero relative tolerance, `cmath.isclose`
returns false on that host, despite the exact rounding result. Do not
substitute the correctly rounded norm for Python's host complex magnitude
without specifying this compatibility choice. See
[CPython's complex magnitude](https://github.com/python/cpython/blob/v3.15.2/Objects/complexobject.c#L347).
These observations do not establish portability across libc implementations
or either compiled Molt target.

## Binary64 sign and classification

[FloatSignClass.lean](lean/MoltPython/Spec/FloatSignClass.lean) uses the
same magnitude and sign decomposition as the finite residue model. It checks
`math.fabs`, `math.copysign`, `math.isfinite`, `math.isinf` and `math.isnan`
after input conversion, and proves that sign donation preserves the magnitude
and classification while setting the donor's sign. Exact quiet NaN words are
observed on the pinned reference host. Signaling NaNs, operand callback order,
floating point status, and Molt native and Wasm transport are separate.

## Complex closeness before evaluating a norm

[ComplexCloseness.lean](lean/MoltPython/Spec/ComplexCloseness.lean) checks
`cmath.isclose` after conversion to six binary64 words. A negative ordered
tolerance wins before component equality, and component equality wins before
an unequal-infinity rejection. Signed zeros compare equal; NaN tolerances are
not negative. Every other request remains a norm calculation, not a fixed
result. In particular, a NaN component and an overflowing finite-component
subtraction can produce an infinite complex magnitude: with infinite absolute
tolerance that call can return true. The four pinned CPython references check
this boundary separately from the modeled result. See
[CPython's branch order](https://github.com/python/cpython/blob/v3.15.2/Modules/cmathmodule.c#L1115).
The executable model does not claim argument conversion, platform norm bits,
floating-point status, or native or Wasm guest agreement.

The associated `cmath.isclose_admission` observation records operand
conversion in `a`, `b` order, then converts supplied `rel_tol` and
`abs_tol` in that order even when keyword insertion order differs. A
raised conversion preserves the opaque error token and prevents any
later conversion or numeric check. Omitted tolerances use the binary64
defaults without callbacks. Successful conversion joins the existing
pre-norm model above. The regression also checks that plain text is not
a complex number argument, but a text subclass with `__complex__` can
be accepted. The observation does not implement special-method dispatch
or certify rounding, callback implementation, or either Molt target.

### Complex logarithm call control

[ComplexLog.lean](lean/MoltPython/Spec/ComplexLog.lean) composes already
classified numeric-kernel outputs and conversion attempts for `cmath.log`.
Omission projects the numerator log status. An explicitly supplied base may
fail conversion even when the numerator has a pending domain status. When the
base converts, its log replaces that status; division sets domain on an all-zero
**computed** log pair, not by testing the original base object or an intermediate
arithmetic denominator. Opaque conversion error payloads are forwarded. Range
is retained as a status class, not claimed reachable from the witnessed
logarithm/quotient kernels. The observer projects error class and attempts;
it does not prove interpreter callbacks, discarded arithmetic execution,
quotient bits or compiled Molt parity. The differential fixture separately
witnesses CPython callback effects and exception identity.

The same module observes the nonfinite input route for `cmath.log`. It consumes
two quiet binary64 words and uses the shared floating-point classifications.
Finite pairs defer to the math kernel. Nonfinite pairs describe the log
radius and the signed phase in multiples of π/4, preserving signed zero;
NaN sign, payload and signaling inputs are outside the observation. This
does not change the existing runtime path or select a portable finite
rounding policy.

### Complex rectangular conversion

The [rectangular conversion model](lean/MoltPython/Spec/ComplexRect.lean)
uses the same binary64 classification as the logarithm model. After
admission it distinguishes an infinite-angle domain error from valid NaN
components, preserves exact signed-zero outputs, and separately defers
finite trigonometry and infinite-radius sign extraction. The latter carries
the radius sign but does not predict the backend's trigonometry. This is the
observed quiet-word contract in pinned CPython, not NaN payload/sign,
signaling inputs, public coercion, runtime boxing or compiled guest evidence.

### Checked complex radius

Complex absolute value and the radius component of `cmath.polar` share the
[post-conversion radius policy](lean/MoltPython/Spec/ComplexRadius.lean).
An infinite input dominates a NaN input. Only a finite-input norm result
can trigger overflow, and the two consumers preserve their own error text.
The model validates quiet binary64 inputs and the shape of a supplied
finite-kernel result; it does not specify portable norm rounding or
`atan2`. A host-scoped differential checker supplies GNU/Linux x86-64
glibc 2.41 `hypot` results and compares each consumer with CPython.
This is not a proof of the kernel, boxing, the public Python converters, or
either Molt guest target. The standalone `math.hypot` needs its own model.

The portable aggregate checker does not run this host-specific replay.
On the stated host profile, after building `python_spec`, run:

```sh
python3 -B formal/tests/check_python_complex_radius_boundary.py formal/lean/.lake/build/bin/python_spec
```

### Deferred annotation cache publication

The [annotation publication model](lean/MoltPython/Spec/AnnotationCachePublication.lean)
takes the live state after a reentrant annotation callback, not the state at lookup.
A returned dictionary becomes the cache without undoing changes to the evaluator.
A callback exception or invalid result does not publish a cache and retains the live
mutations. The [reference witness](../tests/differential/basic/annotation_cache_publication.py)
checks identity, retry, and callback order on function, class, and module owners
with CPython 3.14 and 3.15. Older Python versions do not have this protocol.
This does not prove production runtime, compiled guest correspondence, or concurrency.
