# Inline asynchronous-work safepoints (HF-657)

> 2026-11-21 status: the Luau and Rust-source targets and the direct WASM backend named in this
> design are deleted. Shipped backends are Cranelift and LLVM; WASM builds through LLVM wasm32.
> Current authorities: `docs/design/foundation/call_anatomy.md` and `78_whole_program_type_flow.md`.


Compiled call-return and loop-backedge observations read their thread's
pending-work word before entering the runtime. The word summarizes readiness;
the signal slots, GC scheduler, stopped-pool FIFO and C pending-call ring retain
their work and lifetime authority. No callback or Python object lives in the
summary. `state/pending_work.rs` owns its closed reason type and transitions.

## Layout and ownership

`ExecutionTls` remains the invocation's thread record. Its layout in
`molt-codegen-abi` lends the address of one aligned atomic u32 owned by the
thread's `ThreadState` in the attached `RuntimeState` (HF-1034). GC, signals and concurrent retirement hold the same
allocation through `Arc`; C pending-call publication uses the existing admitted,
signal-safe notification route. The runtime execution lease retains the origin
through callbacks, isolate switches, suspension and finalization. Backends take
the word address once per invocation. They never retain it across invocations
or turn a GIL token alone into a runtime-lifetime proof.
The generated-object ABI's revision 6 fingerprints the record prefix offsets
and work-word width and replaces both old link witnesses; no old-runtime alias
can satisfy a new object's field access.

### Thread states (HF-1034, 2026-11-30)

Each runtime keeps one reference-counted `ThreadState` per attached thread
(`state/thread_state.rs`), as CPython 3.13 keeps one `eval_breaker` per
`PyThreadState`. It holds the thread's pending-work word and its
asynchronous-exception slot (`PyThreadState.async_exc`). `bind_execution_state`
lends the thread's word to compiled code; generated code is unchanged, because
it already reads the word through the thread record. The registered main thread
(the pending-call authority's identity) shares the runtime word, which signal delivery and C pending calls hold,
so those producers stay async-signal-safe and allocation-free.

| Reason | Target |
| --- | --- |
| Signals, C pending calls | the runtime word, which the registered main thread polls |
| GIL drop request | the GIL holder's word, published process-wide while it holds the GIL (the GIL is one process mutex, so isolates share the route) |
| Asynchronous exception | the named thread's state |
| GC, pool retirement | the scheduling thread's word (CPython `_Py_ScheduleGC(tstate)`) |

A GIL waiter uses the same sequentially consistent admission and withdrawal
order as signal notification. Before retiring a word, the runtime rebinds the
departing thread's published poll address to the still-live runtime word. A
GIL suspend and restore during notifier quiescence or a teardown callback
can then only republish the live address. The departing scheduler transfers
unserviced GC and pool-retirement bits to the runtime's main poll.

A state leaves when its thread's custody ends (a shared-heap worker's exit or
a borrowing thread's last lease unless it holds an unraised exception) and at
runtime teardown, which releases unraised operands. The C ABI's NULL clears
the slot. A non-NULL operand is checked at delivery, where an exception class
is instantiated and any other Python object raises SystemError, as in
CPython 3.13's [thread-state
setter](https://github.com/python/cpython/blob/v3.13.0/Python/pystate.c#L2185-L2225)
and [eval breaker](https://github.com/python/cpython/blob/v3.13.0/Python/ceval_gil.c#L1207-L1215).

Step 2 (open, HF-1034): one record. The C-API `ThreadStateRecord` in
`molt-cpython-abi` is the same entity, per thread and runtime, with its own
registry. Fold the two: move `PendingWork` to `molt-codegen-abi`, give the
record the word and the slot, and re-lend the word when the outer execution
boundary attaches or destroys the record (it can attach after the binding;
raw WASM entries keep the runtime word, as a single-threaded target may).

The earlier design shared one word per runtime to avoid a thread registry. That
left work aimed at one thread with no target: a GIL holder inside an isolate
never saw a drop request, and asynchronous exceptions and stop-the-world had no
route.

## Publication and service

| Reason | Publication boundary | Readiness authority |
| --- | --- | --- |
| Signals | `SignalRuntimeState::record_delivery` | signal pending slots / tripped summary |
| GIL drop request | `concurrency::gil::take_gil`, after a waiter's switch interval (`state::thread_state::request_gil_drop`, to the holder's word) | the bit itself (`PendingWork::take`) |
| GC | allocation threshold scheduling and resource-failure rearm | `GcRuntimeState.pending` |
| Pool retirement | `schedule_stopped_pool` | stopped FIFO / `stopped_pending` |
| C pending calls | `Py_AddPendingCall`'s existing notification hook, after ring publication | ready ring head |

Signal-route publication also adopts calls queued during runtime initialization.
Asyncio cancellation remains a task/scheduler transition at suspension points;
it is not an additional producer serviced by `service_async_work`.

The GIL drop request (CPython `_PY_GIL_DROP_REQUEST_BIT`) has no source to
recheck: a waiter that `try_lock_for(switch interval)` does not serve sets the
bit, and the holder's service clears it with `take`, then suspends and
reacquires the GIL; `unlock_fair` hands the mutex to the queued waiter. A
waiter that is still queued after the clear sets the bit again one interval
later. The request reaches the holder's own word, inside an isolate too.
A thread that takes the GIL clears its own stale request.

Each producer publishes its source, then performs a release `fetch_or` of its
reason. Only after the service attempt does the consumer perform an acquire-release
`fetch_and` clearing that bit, then recheck the source and rearm if work remains.
The relaxed word read is only a hint: the cold service acquires the signal
slots, GC scheduler, stopped FIFO lock, or pending-call ring before using their
payload. Payload visibility never depends on treating the hint as an acquire.
The recheck must follow the RMW. A producer before the clear is acquired by that
RMW and its published source is visible to the subsequent acquire/source read.
A producer after the clear is either seen by the recheck or sets the bit itself.
A producer delayed between source publication and notification can only create
a redundant later notification. Concurrent/reentrant consumers can similarly
leave a redundant bit, but cannot discard an unserviced source. Whole-word
load/recompute/store would lose unrelated concurrent reasons and is forbidden.

The cold path retains signal, GC, pool retirement, then pending-call order. A
raising signal handler returns immediately; later source bits remain armed.
The consumer does not run handlers beneath an already propagating exception.

## Backend and exception obligations

LLVM emits a monotonic (relaxed), volatile atomic load. Volatile preserves the
authored repeated observations through optimization without extra machine
instructions. Cranelift currently exposes only sequentially consistent
`atomic_load`; it uses that stronger ordering, rather than a normal load that
GVN/LICM could reuse across an external request. WASM's admitted runtime is
single-threaded, so an aligned i32 load is sufficient. The runtime and ABI
already refuse threaded WASM; this change does not qualify it. Luau and Rust
already reject asynchronous-work observations without a runtime boundary.

The placement pass marks existing `CheckException` operations. It can fuse a
call's first exception observation or the last raising operation's observation
with the backedge service site. A pending exception can therefore reach the
*observation*, but must not reach the taken backedge. The empty-work edge still
reads the ordinary thread-record exception byte; pending exceptions never set
an asynchronous-work bit. `finally` observations call the passive payload
observer on that edge only when the exception byte is set; otherwise they emit
None directly. They retain their authored reconciliation path.
Their service branch returns the same payload as before, without an early
exception transfer. Dropping these observations would be a compiler defect,
not an optimization of an empty asynchronous poll.

## Prior art and alternatives

CPython 3.12's [CHECK_EVAL_BREAKER](https://github.com/python/cpython/blob/v3.12.0/Python/ceval_macros.h#L106)
is a relaxed load and branch. Its [ceval_gil.c](https://github.com/python/cpython/blob/v3.12.0/Python/ceval_gil.c)
contains `COMPUTE_EVAL_BREAKER`, producer notifications and `_Py_HandlePending`;
the handler clears scheduled GC before running it and recomputes the breaker.
Molt retains its existing service order and uses post-service clear/recheck
instead of adopting CPython's GIL-dependent whole-word recomputation. Newer
CPython's per-reason atomic bit operations motivate the disjoint RMWs.

HotSpot's [JEP 312](https://openjdk.org/jeps/312) and
[safepoint mechanism](https://github.com/openjdk/jdk/blob/master/src/hotspot/share/runtime/safepointMechanism.inline.hpp)
separate cheap thread-local polling from handshakes. Go's
[preempt.go](https://github.com/golang/go/blob/go1.23.0/src/runtime/preempt.go)
describes poisoning the stack bound so the existing prologue check enters the
preemption handler. Molt reuses its execution record, without a pinned register,
polling page, signal trap, or new scheduling protocol. These are design
references; no implementation text was copied.

## Qualification

The executable primitive ratchet and source-bound before/after receipts own cost
claims under [PERF_AUTHORITY](../../../tools/PERF_AUTHORITY.md). Native and WASM
execution controls exercise empty/notified work and existing pending exceptions;
runtime controls exercise actual producers, including a C publisher without the
GIL and a notification-suppression mutation control. Cross-platform, release
and free-threaded qualification require their own receipts; implementation and
local controls do not establish that entire matrix.

The source-built foreign C publisher releases/restores the main thread's GIL
around its blocking join and checks delivery after a taken Python backedge.
This is a shared CPython 3.12 oracle boundary, not a claim that CPython dispatches
at every C-call return. CPython 3.12's `SIGNAL_PENDING_CALLS` recomputes its
main-thread condition on the publisher; the fixture's paired GIL transition
does not depend on that foreign publisher arming the main thread's breaker.
Molt's runtime control separately suppresses just the producer notification,
proves that the inline gate starves real queued work, then restores the bit and
observes dispatch. Source-built extension loading needs its own passing receipt
in addition to the narrower runtime notification control.
