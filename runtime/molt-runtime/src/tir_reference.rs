//! Test-only execution of boxed late TIR against an isolated Molt runtime.
//! Registers borrow handles. The invocation owns each credit exactly once,
//! including credits returned by calls whose result has no further uses.

#[path = "../../molt-passes/src/tir/semantics/abi/bindings.rs"]
mod bindings;
#[path = "../../molt-passes/src/tir/semantics/abi/concrete.rs"]
mod concrete;
#[path = "../../molt-passes/src/tir/semantics/abi/word.rs"]
mod word;

use crate::builtins::functions::attached_word_targets;
use crate::test_support::RuntimeTestTransaction;
use crate::{PyToken, dec_ref_bits, exception_pending};
use molt_codegen_abi::{
    GLOBAL_SLOT_BASE_SHIFT, NAMESPACE_SLOT_UNBOUND, NamespaceCellWord, NamespaceValueWord,
};
use molt_ir::deterministic_hash::HashMap;
use molt_ir::runtime_fn_generated::{RuntimeBoxedReturn, RuntimeFn};
use molt_ir::tir::call_targets::direct_boxed_runtime;
use molt_ir::tir::op_kinds_generated::ProofKind;
use molt_ir::tir::ops::{OpPayload, Unpack};
use molt_obj_model::MoltObject;
use molt_passes::tir::Program;
use molt_passes::tir::{
    Completion, ConstVal, Effect, ExecutionHost, OpCode, TirFunction, TirOp, TirType,
    execute_terminal,
};
use parking_lot::Mutex;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

enum Returned {
    Object(u64),
    Void,
}

impl From<u64> for Returned {
    fn from(bits: u64) -> Self {
        Self::Object(bits)
    }
}

impl From<()> for Returned {
    fn from(_: ()) -> Self {
        Self::Void
    }
}

// Test code links the physical ABI of the selected runtime just like a
// compiled caller. Each signature, cfg and symbol comes from the same row.
// The word slice pattern checks arity before entering the runtime.
macro_rules! bind_targets {
    ($( $(#[$attr:meta])* $entry:ident($($arg:ident),*) -> $ret:ty = $symbol:literal, )*
     ; helpers { $( $(#[$cfg:meta])* $helper:ident($($param:ident: $kind:ident),*) -> $contract:ident = $link:literal, )* }) => {
        fn invoke_word_helper(
            py: &PyToken<'_>,
            function: RuntimeFn,
            args: &[Object],
        ) -> Result<Option<Returned>, String> {
            match (function, args) {
                $( $(#[$cfg])*
                    (RuntimeFn::$helper, [$($param),*]) => {
                        unsafe extern "C" {
                            #[link_name = $link]
                            fn target(context: u64, $($param: u64),*) -> u64;
                        }
                        $(let $param = bind_targets!(@operand $kind, $param);)*
                        // SAFETY: apply pins each borrowed object and the ABI
                        // admits only object words and checked integer values.
                        let result = unsafe { target(py.attached_context(), $($param),*) };
                        bind_targets!(@result $contract, result, function)
                    },
                )*
                _ => Ok(None),
            }
        }

        unsafe fn invoke_attached_words(
            py: &PyToken<'_>,
            function: RuntimeFn,
            args: &[u64],
        ) -> Option<Returned> {
            let context = py.attached_context();
            match (function, args) {
                $( $(#[$attr])*
                    (RuntimeFn::$entry, [$($arg),*]) => {
                        unsafe extern "C" {
                            #[link_name = $symbol]
                            fn target(context: u64, $($arg: u64),*) -> $ret;
                        }
                        let result = unsafe { target(context, $(*$arg),*) };
                        Some(Returned::from(result))
                    },
                )*
                _ => None,
            }
        }
    };
    (@result owned_object, $result:ident, $function:ident) => {
        Ok(Some(Returned::Object($result)))
    };
    (@result predicate, $result:ident, $function:ident) => {
        match $result {
            0 | 1 => Ok(Some(Returned::Object(MoltObject::from_int($result as i64).bits()))),
            _ => Err(format!("non-Boolean predicate result from {:?}", $function)),
        }
    };
    (@result discard, $result:ident, $function:ident) => {{
        let _ = $result;
        Ok(Some(Returned::Void))
    }};
    (@operand object, $arg:ident) => { $arg.0 };
    (@operand i64, $arg:ident) => {
        MoltObject::from_bits($arg.0).as_int().ok_or("expected i64 helper argument")? as u64
    };
}

attached_word_targets!(bind_targets);

// The C modules that this image links: the symbol and the address of each.
include!(concat!(env!("OUT_DIR"), "/test_c_initializers.rs"));

#[derive(Clone, Copy)]
struct Object(u64, Source);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    ActivationSlot(molt_ir::tir::ValueId),
    /// The word is a position in `C_INITIALIZERS`. Only the call that runs an
    /// initializer takes it.
    CInitializer,
    Stable,
    /// The scheduler pins the poll receiver for this invocation. That loan
    /// permits reads. Only a separate retain pays for a transfer or drop.
    PollReceiver,
    Credit(usize),
    /// A take suspends the original binding. Only the live, owned
    /// result can restore that publication to its original slot.
    SavedHome {
        generation: usize,
        address: u64,
        publication: usize,
    },
    /// An init-dominated read borrows its cell until namespace retirement.
    StaticCell {
        module: u32,
        index: u32,
    },
    /// Views never own the binding. An unrelated publication revokes
    /// every outstanding view of this address, even for identical bits.
    Home {
        depth: usize,
        address: u64,
        publication: usize,
    },
}

impl Source {
    fn kind(self) -> &'static str {
        match self {
            Self::Home { .. } => "binding",
            Self::StaticCell { .. } => "cell",
            Self::Credit(_) => "owned",
            Self::SavedHome { .. } => "saved binding",
            Self::ActivationSlot(_) => "activation slot",
            Self::CInitializer => "C initializer",
            Self::Stable => "stable",
            Self::PollReceiver => "poll receiver",
        }
    }
}

/// A generation starts at its first acquisition. Reuse that slot to
/// explain its end without retaining a pointer or allocating a trace.
enum Acquisition {
    Held { bits: u64, generation: usize },
    Ended(CreditEnd),
}

enum CreditEnd {
    Operation(CallbackSite),
    Return,
    Discard,
    Cleanup,
}

impl std::fmt::Display for CreditEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Operation(site) => write!(f, "{site}"),
            Self::Return => f.write_str("return"),
            Self::Discard => f.write_str("unused result"),
            Self::Cleanup => f.write_str("invocation cleanup"),
        }
    }
}

struct Credits {
    generation: usize,
    count: usize,
}

type LiteralCells = HashMap<Vec<u8>, Arc<AtomicU64>>;
type Literals = Mutex<HashMap<u64, LiteralCells>>;

#[derive(Clone, Copy)]
struct TaskFrame {
    layout: molt_codegen_abi::task_site::TaskConstructorLayout,
    size: i64,
}

// The runtime binder owns Python argument binding. At its existing
// trampoline boundary the pending function supplies the current code
// object. Its slot selects a document row, even after a code replacement.
// The host never borrows a suspended interpreter's mutable register file.
struct Image<'doc> {
    program: Program<'doc>,
    initializers: &'doc [Option<molt_ir::FunctionId>],
    layout: &'doc [Option<u32>],
    blocks: Vec<OnceLock<Box<[AtomicU64]>>>,
    slots: &'doc molt_ir::code_slots::CodeSlotBindings,
    cells: Literals,
    // A frozen operation has one address throughout this observation. The
    // site owns writable, aligned storage through runtime teardown, including
    // before the compiler numbers the sites. Keys are never dereferenced.
    methods: Mutex<HashMap<usize, crate::call::bind::TestSite>>,
    functions: Mutex<HashMap<u64, molt_ir::FunctionId>>,
    reached: Mutex<molt_ir::deterministic_hash::HashSet<OpCode>>,
    fuel: AtomicUsize,
    exhausted: AtomicBool,
    cache_sites: Mutex<HashMap<usize, usize>>,
    checks: AtomicUsize,
    unchecked: AtomicUsize,
    contradicted: AtomicBool,
    // No retaining edge. Terminal release removes the address before reuse.
    observed_objects: Mutex<HashMap<usize, Vec<AllocationClaims>>>,
    tasks: Mutex<HashMap<usize, (molt_ir::FunctionId, TaskFrame)>>,
    constructors: Mutex<HashMap<molt_ir::FunctionId, TaskFrame>>,
    class_slots: OnceLock<HashMap<molt_ir::ClassId, u64>>,
    workers: Arc<WorkerDocument>,
}

/// One dynamic borrow per runtime, independent of the worker's TLS.
/// Only the owner publishes. Revocation drains readers before returning
/// the borrowed module to the pass manager, including on unwind.
#[derive(Default)]
pub(crate) struct WorkerDocument {
    image: RwLock<AtomicPtr<()>>,
    failure: OnceLock<String>,
}

impl WorkerDocument {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn with_thread<T>(
        origin: &crate::state::runtime_state::RuntimeState,
        run: impl FnOnce() -> T,
    ) -> T {
        let Some(document) = origin.reference_document.get() else {
            return run();
        };
        let lease = document.image.read().expect("document publication failed");
        let ptr = lease.load(Ordering::Relaxed);
        assert!(!ptr.is_null(), "runtime worker outlived its document");
        // SAFETY: with_workers pins a Sync image for the whole read lease.
        // install creates a fresh stack on this thread. Neither the reference
        // nor its local stack is exposed to run or available after return.
        let image = unsafe { &*ptr.cast::<Image<'_>>() };
        image.install(run)
    }
}

// Every runtime thread has its own interpreter stack. An entry on
// another thread cannot discharge a call or consume this stack's depth.
struct InterpreterThread<'a> {
    image: &'a Image<'a>,
    entries: Cell<u64>,
    callback_depth: Cell<usize>,
    last_step: Cell<Option<CallbackSite>>,
}

impl<'a> std::ops::Deref for InterpreterThread<'a> {
    type Target = Image<'a>;
    fn deref(&self) -> &Self::Target {
        self.image
    }
}

thread_local! {
    static CURRENT: Cell<*const ()> = const { Cell::new(std::ptr::null()) };
}

impl Image<'_> {
    /// A link-time cell block belongs to the whole observation, including
    /// shutdown callbacks. Materialize it on its first relocation only.
    fn block(&self, id: u32) -> Result<&[NamespaceCellWord], String> {
        let index = id as usize;
        let count = self
            .layout
            .get(index)
            .copied()
            .flatten()
            .ok_or_else(|| format!("module {id} has no static cells"))?;
        let words = self.blocks[index].get_or_init(|| {
            (0..count)
                .map(|_| AtomicU64::new(NAMESPACE_SLOT_UNBOUND))
                .collect()
        });
        // SAFETY: NamespaceCellWord is repr(transparent) over AtomicU64.
        // Only atomic operations access the words. The allocation is fixed
        // until after the runtime retires every bound namespace.
        Ok(unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len()) })
    }

    fn check_retired(&self) -> Result<(), String> {
        for (id, row) in self.blocks.iter().enumerate() {
            if let Some(words) = row.get()
                && let Some(index) = words.iter().position(|word| {
                    let bits = word.load(Ordering::Acquire);
                    bits != NAMESPACE_SLOT_UNBOUND && bits != MoltObject::none().bits()
                })
            {
                let registry = crate::builtins::module_table::module_registry()
                    .ok_or("missing registry at cell retirement")?;
                let module = u32::try_from(id).map_err(|_| "invalid module registry index")?;
                let owner = registry.name_of(module);
                let cell = match registry.globals_of(module).iter().nth(index) {
                    Some(bytes) => {
                        std::str::from_utf8(bytes).map_err(|_| "invalid module cell name")?
                    }
                    None => "function cell",
                };
                return Err(format!(
                    "module {id} ({owner}) cell {index} ({cell}) survived retirement"
                ));
            }
        }
        Ok(())
    }

    fn with_workers(&self, run: impl FnOnce()) {
        struct Revoke<'a>(&'a WorkerDocument);
        impl Drop for Revoke<'_> {
            fn drop(&mut self) {
                // Revocation must clear the borrow even during unwind.
                let mut slot = self
                    .0
                    .image
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *slot.get_mut() = std::ptr::null_mut();
            }
        }
        fn publish<'a>(slot: &WorkerDocument, value: &Image<'a>)
        where
            Image<'a>: Sync,
        {
            let mut guard = slot.image.write().expect("document publication failed");
            assert!(guard.get_mut().is_null());
            *guard.get_mut() = std::ptr::from_ref(value).cast_mut().cast();
        }
        publish(&self.workers, self);
        let _revoke = Revoke(&self.workers);
        self.install(run);
    }

    /// The runtime ABI lends only a thread context to its trampoline.
    /// Pin the document borrow to this synchronous dynamic extent, through
    /// runtime shutdown (which may invoke Python finalizers).
    fn install<T>(&self, run: impl FnOnce() -> T) -> T {
        struct Restore(*const ());
        impl Drop for Restore {
            fn drop(&mut self) {
                CURRENT.set(self.0);
            }
        }
        let thread = InterpreterThread {
            image: self,
            entries: Cell::new(0),
            callback_depth: Cell::new(0),
            last_step: Cell::new(None),
        };
        let _restore = Restore(CURRENT.replace(std::ptr::from_ref(&thread).cast()));
        run()
    }

    fn current<T>(
        visit: impl FnOnce(&InterpreterThread<'_>) -> Result<T, String>,
    ) -> Result<T, String> {
        let ptr = CURRENT.get();
        if ptr.is_null() {
            return Err("no document attached to this runtime thread".into());
        }
        // SAFETY: only install publishes this immutable pointer on this
        // thread, restores its predecessor on unwind and keeps the borrow
        // alive throughout. The borrow cannot escape the visitor.
        visit(unsafe { &*ptr.cast::<InterpreterThread<'_>>() })
    }

    /// The poll address is stable. The runtime task owns the activation,
    /// and the image associates that activation with its actual TIR body.
    fn construct_task(
        &self,
        mut py: &PyToken<'_>,
        id: molt_ir::FunctionId,
        task: TaskFrame,
        function: Option<u64>,
        words: &[u64],
    ) -> Result<u64, String> {
        use crate::async_rt::generators;
        let TaskFrame { layout, size } = task;
        if size < layout.required_closure_size(words.len(), false)
            || self.program.body(id)?.param_types.len() != 1
        {
            return Err("invalid task layout or poll signature".into());
        }
        // The typed poll publishes its final frame extent after spilling
        // live values across suspension. The constructor knows only the prefix.
        let frame = self
            .program
            .body(id)?
            .stateful_frame_layout
            .ok_or("missing poll layout")?;
        if frame.spill_base < size || frame.frame_size < frame.spill_base {
            return Err(format!("invalid poll extent {frame:?} for {size} bytes"));
        }
        let size = frame.frame_size;
        let kind = layout.runtime_kind().bits();
        let address = poll_address();
        let bits = if let Some(owner) = function {
            generators::molt_task_new_attached_body(py, address, size as u64, kind, owner)
        } else {
            generators::task_new_for_pending_invocation(py, address, size as u64, kind)
        };
        if let Some(ptr) = MoltObject::from_bits(bits).as_ptr() {
            let base = layout.payload_base_offset() as usize;
            for (index, &word) in words.iter().enumerate() {
                // SAFETY: layout admission checked the complete payload.
                // The new task owns each retained argument until retirement.
                let offset = base + index * size_of::<u64>();
                unsafe {
                    crate::builtins::functions::molt_closure_store_attached_body(
                        py,
                        crate::provenance::abi::expose_address(ptr),
                        offset as u64,
                        word,
                    );
                }
            }
            self.tasks
                .lock()
                .insert(ptr.addr(), (id, TaskFrame { layout, size }));
            // SAFETY: the attached invocation owns the newly allocated task
            // until the shared completion rule returns or releases it.
            let wrapped = layout.completion().finish(
                &mut py,
                bits,
                |py| unsafe {
                    crate::async_rt::cancellation::molt_cancel_token_get_current_attached_body(py)
                },
                |py, task, token| unsafe {
                    generators::molt_task_register_execution_attached_body(
                        py,
                        task,
                        token,
                        MoltObject::none().bits(),
                    );
                },
                |py, task| generators::molt_asyncgen_new_attached_body(py, task),
                |py, task| dec_ref_bits(py, task),
            );
            return Ok(wrapped.unwrap_or(bits));
        }
        Ok(bits)
    }

    fn invoke(
        &self,
        host: &mut Invocation<'_, '_>,
        id: molt_ir::FunctionId,
        args: &[Object],
    ) -> Result<u64, String> {
        let result = self.program.invoke(id, host, args, &self.fuel, |op| {
            self.reached.lock().insert(op);
        });
        if let Some(reason) = self.workers.failure.get() {
            return Err(reason.clone());
        }
        match result? {
            Completion::Return(words) => match words.as_slice() {
                [] => Ok(MoltObject::none().bits()),
                [word] => {
                    host.withdraw(*word, CreditEnd::Return)?;
                    Ok(word.0)
                }
                _ => Err("a Python invocation returned more than one object".into()),
            },
            Completion::Raised(()) => Ok(MoltObject::none().bits()),
        }
    }

    // Each document shares one entry trampoline. Resolve the live code
    // object on every read so replacing __code__ also changes CodeIs.
    fn code_identity(&self, code: u64) -> Result<molt_ir::FunctionId, String> {
        use crate::builtins::frames::compiled_slot_for_code;
        let slot = compiled_slot_for_code(code).ok_or("missing compiled code slot")?;
        self.functions
            .lock()
            .get(&slot)
            .copied()
            .ok_or_else(|| format!("unlinked compiled code slot {slot}"))
    }

    fn callback(&self, py: &PyToken<'_>, closure: u64, positional: &[u64]) -> Result<u64, String> {
        use crate::builtins::frames::pending_invocation;
        let function = pending_invocation(py).ok_or("unpublished compiled invocation")?;
        // SAFETY: the binder's FrameInvocationGuard keeps the admitted
        // function live for this call and lends it to frame entry.
        let (adopts, code) = unsafe {
            (
                crate::call::function::function_bits_adopt_arguments(
                    MoltObject::from_ptr(function).bits(),
                ),
                crate::object::layout::function_code_bits(function),
            )
        };
        let mut host = Invocation::new(py, self.slots, &self.cells);
        let mut inputs = Vec::with_capacity(positional.len() + 1);
        if closure != 0 {
            crate::inc_ref_bits(py, closure);
            inputs.push(host.adopt(closure));
        }
        for &bits in positional {
            if !adopts {
                crate::inc_ref_bits(py, bits);
            }
            inputs.push(host.adopt(bits));
        }
        let id = self.code_identity(code)?;
        let task = self.constructors.lock().get(&id).copied();
        if let Some(task) = task {
            return self.construct_task(
                py,
                id,
                task,
                None,
                &inputs.iter().map(|word| word.0).collect::<Vec<_>>(),
            );
        }
        self.invoke(&mut host, id, &inputs)
    }
}

#[derive(Clone, Copy, Debug)]
struct CallbackSite {
    opcode: OpCode,
    origin: Option<molt_ir::OpKind>,
    runtime: Option<RuntimeFn>,
}

impl From<&TirOp> for CallbackSite {
    fn from(op: &TirOp) -> Self {
        Self {
            opcode: op.opcode,
            origin: op.origin,
            runtime: op.runtime,
        }
    }
}

impl std::fmt::Display for CallbackSite {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "{:?} {:?} {:?}",
            self.opcode, self.origin, self.runtime
        )
    }
}

#[derive(Debug)]
enum CallbackKind {
    Module,
    Poll,
    Function,
}

/// Compiler callbacks and module loaders share the same failure channel.
/// A missing body must stop this observation even if guest code catches
/// the temporary exception used to unwind through the runtime.
fn callback_result(
    py: &PyToken<'_>,
    kind: CallbackKind,
    run: impl FnOnce(&Image<'_>) -> Result<u64, String>,
) -> u64 {
    let result = Image::current(|image| {
        // Static calls use the stepper's explicit stack. A reentrant runtime
        // callback uses the machine stack, so it gets a new segment when the
        // one of this thread has less room than one callback can need. The
        // count is CPython's default recursion limit. It ends a program that
        // raised its own limit, before the segments fill the memory.
        const MAX_HOST_CALLBACKS: usize = 1000;
        const CALLBACK_ROOM: usize = 1 << 20;
        const SEGMENT: usize = 8 << 20;
        let depth = image.callback_depth.get();
        let caller = image.last_step.get();
        if depth >= MAX_HOST_CALLBACKS {
            image.exhausted.store(true, Ordering::Relaxed);
            let limit = format!("host callback depth limit ({MAX_HOST_CALLBACKS})");
            Err(match caller {
                Some(site) => format!("{limit} at {site}"),
                None => format!("{limit} before first operation"),
            })
        } else {
            image.callback_depth.set(depth + 1);
            let work = || stacker::maybe_grow(CALLBACK_ROOM, SEGMENT, || run(image));
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
                .unwrap_or_else(|_| {
                    Err(match image.last_step.get() {
                        Some(site) => format!("callback failed after entering {site}"),
                        None => "callback failed before first operation".into(),
                    })
                });
            image.last_step.set(caller);
            image.callback_depth.set(depth);
            result
        }
    });
    match result {
        Ok(bits) => bits,
        Err(reason) => {
            // A runtime worker can catch the temporary exception. Publish
            // the refusal even if that thread has no interpreter image.
            if let Some(document) = crate::runtime_state(py).reference_document.get() {
                document
                    .failure
                    .get_or_init(|| format!("{kind:?} callback: {reason}"));
            }
            crate::raise_exception::<u64>(py, crate::BuiltinExc::SystemError, &reason)
        }
    }
}

pub(crate) fn executing_document() -> bool {
    !CURRENT.get().is_null()
}

pub(crate) fn module_body(py: &PyToken<'_>, id: u32, args: &[u64]) -> u64 {
    callback_result(py, CallbackKind::Module, |image| {
        let body = image
            .initializers
            .get(id as usize)
            .copied()
            .flatten()
            .ok_or_else(|| format!("unlinked initializer for module {id}"))?;
        let mut host = Invocation::new(py, image.slots, &image.cells);
        let words: Vec<_> = args
            .iter()
            .map(|&bits| {
                crate::inc_ref_bits(py, bits);
                host.adopt(bits)
            })
            .collect();
        image.invoke(&mut host, body, &words)
    })
}

fn entry_address() -> u64 {
    crate::provenance::abi::expose_function_address(enter_tir as *const ())
}

fn poll_address() -> u64 {
    crate::provenance::abi::expose_function_address(poll_tir as *const ())
}

pub(crate) fn is_document_poll(address: u64) -> bool {
    executing_document() && address == poll_address()
}

pub(crate) fn task_owner(ptr: *mut u8) -> Option<molt_ir::FunctionId> {
    Image::current(|image| Ok(image.tasks.lock().get(&ptr.addr()).map(|&(id, _)| id)))
        .ok()
        .flatten()
}

pub(crate) fn code_owner(slot: u64) -> Option<molt_ir::FunctionId> {
    Image::current(|image| Ok(image.functions.lock().get(&slot).copied()))
        .ok()
        .flatten()
}

extern "C" fn poll_tir(context: u64, address: u64) -> i64 {
    // SAFETY: the attached runtime lends the token and pins the raw
    // task for the entire invocation, including nested calls.
    let py = unsafe { PyToken::from_attached_context(context) };
    callback_result(py, CallbackKind::Poll, |image| {
        let ptr = crate::provenance::abi::mut_ptr::<u8>(address).ok_or("invalid poll frame")?;
        let (id, _) = image
            .tasks
            .lock()
            .get(&ptr.addr())
            .copied()
            .ok_or("unlinked task")?;
        let mut host = Invocation::new(py, image.slots, &image.cells);
        host.poll = Some(address);
        image.invoke(
            &mut host,
            id,
            &[Object(
                MoltObject::from_ptr(ptr).bits(),
                Source::PollReceiver,
            )],
        )
    }) as i64
}

extern "C" fn enter_tir(context: u64, closure: u64, address: u64, count: u64) -> i64 {
    use crate::provenance::abi;
    // SAFETY: this entry is published only as the runtime's variadic
    // trampoline. The runtime supplies its attached context and lends the
    // complete bound argument slice until return.
    let py = unsafe { PyToken::from_attached_context(context) };
    callback_result(py, CallbackKind::Function, |image| {
        let ptr = abi::const_ptr::<u64>(address).ok_or("invalid argument address")?;
        let args = unsafe { abi::slice(ptr, count) }.ok_or("invalid argument range")?;
        image.callback(py, closure, args)
    }) as i64
}

fn slot_base<T>(words: &[T]) -> Result<u64, String> {
    let address = crate::provenance::abi::expose_address(words.as_ptr());
    let shifted = (address >> GLOBAL_SLOT_BASE_SHIFT) as i64;
    if !molt_codegen_abi::fits_inline_int(shifted) {
        return Err("slot address outside boxed range".into());
    }
    Ok(MoltObject::from_int(shifted).bits())
}

/// The runtime binding routine sees only ABI words. Check the relocation
/// against the actual owner and layout before it can publish a pointer.
pub(crate) fn admit_cell_binding(id: u32, base: u64, names: usize, functions: usize) -> bool {
    if !executing_document() {
        return true;
    }
    Image::current(|image| {
        let admitted = image.block(id).is_ok_and(|block| {
            names.checked_add(functions) == Some(block.len()) && slot_base(block).ok() == Some(base)
        });
        if !admitted {
            image
                .workers
                .failure
                .get_or_init(|| format!("invalid static cell binding for module {id}"));
        }
        Ok(admitted)
    })
    .unwrap_or(false)
}

/// The generator computes byte addresses. Limit its loads to the typed
/// block borrowed by this operation. Never follow a guest-supplied address.
struct SlotMemory<'a, 'py, T> {
    py: &'a PyToken<'py>,
    words: &'a [T],
    machine: molt_codegen_abi::boxed_word::Evaluate,
}

impl<T> SlotMemory<'_, '_, T> {
    fn at(&self, address: u64, offset: i32) -> &T {
        let base = self.words.as_ptr().addr();
        let location = (address as usize)
            .checked_add_signed(offset as isize)
            .expect("slot address");
        let delta = location.checked_sub(base).expect("slot before block");
        let stride = std::mem::size_of::<T>();
        assert!(delta.is_multiple_of(stride), "unaligned slot");
        &self.words[delta / stride]
    }
}

impl<T> molt_codegen_abi::word::WordBuilder for SlotMemory<'_, '_, T> {
    molt_codegen_abi::forward_word_builder!(machine: molt_codegen_abi::boxed_word::Evaluate);
}

impl<T> molt_codegen_abi::word::BranchBuilder for SlotMemory<'_, '_, T> {
    fn choose(
        &mut self,
        condition: bool,
        yes: impl FnOnce(&mut Self) -> u64,
        no: impl FnOnce(&mut Self) -> u64,
    ) -> u64 {
        if condition { yes(self) } else { no(self) }
    }
}

impl molt_codegen_abi::global_slot::SlotBuilder
    for SlotMemory<'_, '_, molt_codegen_abi::ModuleReadyWord>
{
    fn load_word(&mut self, address: u64, offset: i32) -> u64 {
        self.at(address, offset)
            .load(std::sync::atomic::Ordering::Acquire)
            .map_or(
                molt_codegen_abi::ModuleReadyWord::EMPTY_BITS,
                std::num::NonZeroU64::get,
            )
    }
    fn retain(&mut self, word: u64) {
        crate::inc_ref_bits(self.py, word);
    }
}

impl molt_codegen_abi::module_ready::ReadyBuilder
    for SlotMemory<'_, '_, molt_codegen_abi::ModuleReadyWord>
{
    fn add(&mut self, left: u64, right: u64) -> u64 {
        left.wrapping_add(right)
    }
    fn load_acquire(&mut self, address: u64, offset: i32) -> u64 {
        molt_codegen_abi::global_slot::SlotBuilder::load_word(self, address, offset)
    }
}

impl molt_codegen_abi::global_slot::SlotBuilder for SlotMemory<'_, '_, NamespaceValueWord> {
    fn load_word(&mut self, address: u64, offset: i32) -> u64 {
        self.at(address, offset).bits()
    }
    fn retain(&mut self, word: u64) {
        crate::inc_ref_bits(self.py, word);
    }
}

impl molt_codegen_abi::global_slot::SlotBuilder for SlotMemory<'_, '_, NamespaceCellWord> {
    fn load_word(&mut self, address: u64, offset: i32) -> u64 {
        self.at(address, offset).load(Ordering::Acquire)
    }
    fn retain(&mut self, word: u64) {
        crate::inc_ref_bits(self.py, word);
    }
}

impl molt_codegen_abi::static_cell::CellBuilder for SlotMemory<'_, '_, NamespaceCellWord> {
    fn swap_word(&mut self, address: u64, offset: i32, value: u64, atomic: bool) -> u64 {
        let order = if atomic {
            Ordering::AcqRel
        } else {
            Ordering::Relaxed
        };
        self.at(address, offset).swap(value, order)
    }
    fn release(&mut self, word: u64) {
        dec_ref_bits(self.py, word)
    }
}

/// The shared body selects the cold continuation. Drop the borrow of
/// the active dictionary before following it, since lookup may re-enter.
fn read_global<T>(
    py: &PyToken<'_>,
    words: &[T],
    base: u64,
    index: u32,
) -> Result<Option<u64>, String>
where
    for<'a, 'py> SlotMemory<'a, 'py, T>: molt_codegen_abi::global_slot::SlotBuilder<Word = u64>,
{
    if index as usize >= words.len() {
        return Err(format!(
            "global slot {index} outside activation layout of {} words",
            words.len()
        ));
    }
    if slot_base(words)? != base {
        return Err(format!("global slot {index} belongs to another activation"));
    }
    let mut memory = SlotMemory {
        py,
        words,
        machine: molt_codegen_abi::boxed_word::Evaluate,
    };
    let bits =
        molt_codegen_abi::global_slot::generate_global_slot_read(&mut memory, base, index, |_| {
            NAMESPACE_SLOT_UNBOUND
        });
    Ok((bits != NAMESPACE_SLOT_UNBOUND).then_some(bits))
}

#[derive(Default)]
struct SpliceSlot(Cell<u64>);

impl SpliceSlot {
    fn finish(&self, py: &PyToken<'_>) {
        let bits = self.0.take();
        if bits != 0 {
            crate::builtins::frames::molt_spliced_frame_finish_attached_body(py, bits);
        }
    }
}

struct Activation<'py, 'scope> {
    linked: bool,
    // A linked record borrows a stable word even while more slots are reserved.
    identities: std::collections::BTreeMap<molt_ir::tir::ValueId, Box<SpliceSlot>>,
    linked_splices: Vec<molt_ir::tir::ValueId>,
    enclosing: Option<crate::builtins::frames::records::FrameRecord>,
    charge: Option<crate::state::recursion::RecursionGuard<'py>>,
    publications: HashMap<u64, usize>,
    _publication: Option<crate::builtins::frames::FrameInvocationGuard<'py, 'scope>>,
}

struct Invocation<'py, 'scope> {
    py: &'py PyToken<'scope>,
    slots: &'py molt_ir::code_slots::CodeSlotBindings,
    poll: Option<u64>,
    next_publication: usize,
    owned: Vec<Acquisition>,
    credits: HashMap<u64, Credits>,
    frames: Vec<Activation<'py, 'scope>>,
    cells: &'py Literals,
    operands: Vec<u64>,
}

impl Drop for Invocation<'_, '_> {
    fn drop(&mut self) {
        // A refusal bypasses the cleanup edge of an inline region: a class body
        // or a type parameter scope. Unwind only the regions that this
        // activation opened. Its caller can itself be executing one.
        while let Some(frame) = self.frames.last() {
            while let Some(top) = crate::builtins::frames::records::top()
                && Some(top) != frame.enclosing
                && top.is_inline_region()
            {
                crate::object::ops_builtins::molt_class_frame_exit_attached_body(
                    self.py,
                    top.code_bits(),
                );
            }
            self.return_activation();
        }
        // Before terminal drops are placed, or on a refusal, retire credits
        // still held by the invocation in reverse acquisition order.
        while let Some(entry) = self.owned.pop() {
            if let Acquisition::Held { bits, generation } = entry
                && self
                    .withdraw(Object(bits, Source::Credit(generation)), CreditEnd::Cleanup)
                    .is_ok()
            {
                dec_ref_bits(self.py, bits);
            }
        }
    }
}

impl<'py, 'scope> Invocation<'py, 'scope> {
    fn new(
        py: &'py PyToken<'scope>,
        slots: &'py molt_ir::code_slots::CodeSlotBindings,
        cells: &'py Literals,
    ) -> Self {
        Self {
            py,
            slots,
            poll: None,
            next_publication: 0,
            owned: Vec::new(),
            credits: HashMap::default(),
            frames: Vec::new(),
            cells,
            operands: Vec::new(),
        }
    }

    fn construct_function(
        &mut self,
        op: &TirOp,
        args: &[Object],
        id: molt_ir::FunctionId,
        arity: usize,
        closure: bool,
    ) -> Result<Effect<Object, ()>, String> {
        use crate::builtins::functions;
        let task = match (op.task_kind(), op.routing().task_closure_size) {
            (None, None) => None,
            (Some(kind), Some(size)) if kind.callable() => Some(TaskFrame {
                layout: bindings::task_layout(kind),
                size,
            }),
            _ => return Err("unsupported task constructor layout".into()),
        };
        let custody = Image::current(|image| {
            let function = image.program.body(id)?;
            let transferred: Vec<_> = function
                .parameter_custody_for_signature()
                .iter()
                .map(|kind| matches!(kind, molt_ir::ir::ParameterCustody::Transferred))
                .collect();
            let custody = if let Some(task) = task {
                if function.param_types.len() != 1
                    || task.size < task.layout.required_closure_size(arity, closure)
                {
                    return Err("invalid task signature".into());
                }
                image.constructors.lock().insert(id, task);
                0
            } else {
                molt_codegen_abi::EntryCustodyDeclaration::declare(
                    function.has_closure_parameter(),
                    function.param_types.len(),
                    &transferred,
                )
                .encode(closure, arity)
                .map_err(|e| format!("invalid entry custody for {id:?}: {e:?}"))?
            };
            let slot = image.slots.resolve(&function.name)?;
            let mut functions = image.functions.lock();
            if *functions.entry(slot).or_insert(id) != id {
                return Err(format!("ambiguous compiled code slot {slot}"));
            }
            Ok(custody)
        })?;
        let entry = entry_address();
        let code = if task.is_some() {
            poll_address()
        } else {
            entry
        };
        let bits = match (closure, args) {
            (false, []) => {
                functions::molt_func_new_attached_body(self.py, code, entry, arity as u64, custody)
            }
            (true, [env]) => functions::molt_func_new_closure_attached_body(
                self.py,
                code,
                entry,
                arity as u64,
                env.0,
                custody,
            ),
            _ => return Err("compiled callable has the wrong closure operands".into()),
        };
        self.finish_call(op, bits)
    }

    fn literal(
        &self,
        kind: molt_ir::literal_cell::LiteralKind,
        bytes: &[u8],
    ) -> Result<Object, String> {
        let cell = {
            let mut pool = self.cells.lock();
            let cells = pool.entry(kind as u64).or_default();
            if let Some(cell) = cells.get(bytes) {
                cell.clone()
            } else {
                cells.entry(bytes.to_owned()).or_default().clone()
            }
        };
        // SAFETY: each cell is aligned and shared by all activations
        // until shutdown. The runtime borrows the bytes only for this call.
        let word = unsafe {
            crate::object::builders::molt_literal_cell_fill_attached_body(
                self.py,
                cell.as_ptr(),
                bytes.as_ptr(),
                kind as u64,
                bytes.len() as u64,
            )
        };
        // A cleanup can load a literal with an earlier exception pending.
        // Only publication of this exact word establishes a successful fill.
        if cell.load(Ordering::Acquire) != word || word == 0 {
            return Err(format!("unpublished literal cell for {kind:?}"));
        }
        // Immortal after publication. The runtime, not an SSA owner,
        // retires the object when the isolated runtime shuts down.
        Ok(Object(word, Source::Stable))
    }

    /// Cloned operations can share a source index. Give each live site
    /// one identity for this immutable document, including nested calls.
    fn cache_site(
        &self,
        body: &TirFunction,
        op: &TirOp,
        kind: molt_ir::OpKind,
    ) -> Result<i64, String> {
        Image::current(|image| {
            let mut sites = image.cache_sites.lock();
            let next = sites.len();
            let index = *sites.entry(std::ptr::from_ref(op).addr()).or_insert(next);
            Ok(molt_codegen_abi::stable_ic_site_id(
                &body.name,
                index,
                kind.as_str(),
            ))
        })
    }

    fn load_method(
        &mut self,
        body: &TirFunction,
        op: &TirOp,
        args: &[Object],
    ) -> Result<Effect<Object, ()>, String> {
        use crate::call::bind;
        use crate::provenance::abi;
        let mut second = molt_codegen_abi::loaded_method_null_bits() as u64;
        let out = abi::expose_address(&raw mut second);
        let callable = match args {
            [receiver] => {
                let (name, lookup) = bindings::binding(body, op).ok_or("invalid method lookup")?;
                let address = Image::current(|image| {
                    let mut methods = image.methods.lock();
                    let site = methods
                        .entry(std::ptr::from_ref(op).addr())
                        .or_insert_with(|| bind::TestSite::with_lookup(name.as_bytes(), lookup));
                    Ok(site.address())
                })?;
                // SAFETY: the image owns the record until the transaction
                // unregisters it. No map borrow crosses a descriptor call.
                bind::molt_method_site_load_attached_body(self.py, address, receiver.0, out)
            }
            [class, first] if op.opcode == OpCode::LoadSuperMethod => {
                let name = op.name(body.names()).ok_or("missing super method name")?;
                let kind = molt_ir::tir::op_kinds_generated::opcode_canonical_kind_table(op.opcode)
                    .ok_or("missing method identity")?;
                let site = self.cache_site(body, op, kind)?;
                bind::molt_load_super_method_attached_body(
                    self.py,
                    MoltObject::from_int(site).bits(),
                    class.0,
                    first.0,
                    name.as_ptr(),
                    name.len() as u64,
                    out,
                )
            }
            _ => return Err("invalid method load operands".into()),
        };
        Ok(Effect::Many(vec![self.adopt(callable), self.adopt(second)]))
    }

    /// Each adopted operand leaves one credit at the call. Before drop
    /// placement the SSA frame still owns its inputs. After placement
    /// explicit retains already account for subsequent uses.
    fn surrender(&mut self, body: &TirFunction, op: &TirOp, args: &[Object]) -> Result<(), String> {
        if !op.argument_custody().is_some_and(|c| {
            c.iter()
                .all(|&kind| kind == molt_ir::ir::ParameterCustody::Transferred)
        }) {
            return Err("owned call needs custody of every input".into());
        }
        self.transfer(body, op, args)
    }

    /// Before drop placement the invocation retains its SSA credits and
    /// lends a fresh reference to each owner. Afterwards every transfer
    /// must be paid for by the explicit refcount operations in the body.
    fn transfer(&mut self, body: &TirFunction, op: &TirOp, args: &[Object]) -> Result<(), String> {
        if body.drop_placement.is_placed() {
            // Reject a repeated transfer before consuming any credit.
            let mut needed = HashMap::default();
            for &word in args {
                if word.1 != Source::Stable {
                    let count = needed.entry(word.0).or_insert(0usize);
                    *count += 1;
                    if self
                        .credits
                        .get(&word.0)
                        .is_none_or(|credit| *count > credit.count)
                    {
                        return Err("insufficient credits for ownership transfer".into());
                    }
                }
            }
            for &word in args {
                self.withdraw(word, CreditEnd::Operation(op.into()))?;
            }
        } else {
            for &word in args {
                if word.0 != molt_codegen_abi::loaded_method_null_bits() as u64 {
                    crate::inc_ref_bits(self.py, word.0);
                }
            }
        }
        Ok(())
    }

    fn binding_view(&mut self, depth: usize, address: u64, bits: u64) -> Result<Object, String> {
        if !MoltObject::from_bits(bits).is_ptr() {
            return Ok(Object(bits, Source::Stable));
        }
        let publication = *self.frames[depth]
            .publications
            .entry(address)
            .or_insert_with(|| {
                self.next_publication += 1;
                self.next_publication
            });
        Ok(Object(
            bits,
            Source::Home {
                depth,
                address,
                publication,
            },
        ))
    }

    fn home_op(
        &mut self,
        body: &TirFunction,
        op: &TirOp,
        kind: molt_ir::OpKind,
        args: &[Object],
    ) -> Result<Effect<Object, ()>, String> {
        use crate::builtins::frames::compiled_entry;
        use molt_codegen_abi::{FrameBindingHome, FrameHomeKind};
        use molt_ir::OpKind;
        let index = op
            .frame_home_index()
            .and_then(|i| usize::try_from(i).ok())
            .ok_or("invalid frame home")?;
        let address =
            compiled_entry::home(index).ok_or_else(|| format!("unbound frame home {index}"))?;
        let ptr = crate::provenance::abi::mut_ptr::<FrameBindingHome>(address)
            .ok_or("missing frame home address")?;
        let depth = self
            .frames
            .iter()
            .rposition(|frame| frame.linked)
            .ok_or("missing linked frame")?;
        if kind == OpKind::FrameHomeLoad {
            let bits = compiled_entry::molt_frame_home_load_attached_body(self.py, address);
            if op.results.is_empty() {
                return Ok(Effect::Done);
            }
            // SAFETY: home() checked the index against the live record.
            let home = unsafe { ptr.read() };
            if home.kind() == Some(FrameHomeKind::Unbound) {
                // The runtime's missing sentinel has program lifetime.
                return Ok(Effect::One(Object(bits, Source::Stable)));
            }
            return self.binding_view(depth, address, bits).map(Effect::One);
        }
        if kind == OpKind::FrameHomeTake {
            let saved = self.frames[depth].publications.remove(&address);
            let bits = compiled_entry::molt_frame_home_take_attached_body(self.py, address);
            let mut result = self.finish_call(op, bits)?;
            if let (Some(publication), Effect::One(Object(_, source))) = (saved, &mut result)
                && let Source::Credit(generation) = *source
            {
                *source = Source::SavedHome {
                    generation,
                    address,
                    publication,
                };
            }
            return Ok(result);
        }
        let tag = bindings::stored_kind(kind, false).ok_or("unsupported home operation")?;
        let replacement = match (tag, args) {
            (FrameHomeKind::Unbound, []) => FrameBindingHome::UNBOUND,
            (_, [input]) if tag.holds_reference() => {
                self.transfer(body, op, std::slice::from_ref(input))
                    .map_err(|error| {
                        let source = input.1.kind();
                        let parameter = body
                            .block(body.entry_block)
                            .args
                            .iter()
                            .position(|arg| arg.id == op.operands[0])
                            .map(|pos| (pos, body.parameter_custody(pos)));
                        format!(
                            "{error} at home {index} from {source} {:?}, parameter {parameter:?}",
                            op.operands
                        )
                    })?;
                FrameBindingHome::new(tag, input.0)
            }
            _ => return Err("invalid frame write operands".into()),
        };
        self.frames[depth].publications.remove(&address);
        // Storing a take's result back into its own home revives the views the
        // take saved. `molt-passes` `ownership_lattice_min::view_lifetime`
        // checks the same rule statically on every body.
        if let [
            Object(
                _,
                Source::SavedHome {
                    address: original,
                    publication,
                    ..
                },
            ),
        ] = args
            && *original == address
        {
            self.frames[depth]
                .publications
                .insert(address, *publication);
        }
        // SAFETY: home() admitted the address of this live binding. Publish
        // the replacement before retiring the old value, which can reenter.
        let old = unsafe { ptr.replace(replacement) };
        let result = if op.results.is_empty() {
            Effect::Done
        } else {
            Effect::One(self.binding_view(depth, address, replacement.bits)?)
        };
        if old.holds_reference() {
            dec_ref_bits(self.py, old.bits);
        }
        Ok(result)
    }

    fn publish_location(index: i64) -> Result<(), String> {
        use crate::builtins::frames;
        frames::compiled_entry::linked_record()
            .ok_or("no linked activation for source location")?
            .bindings()
            .set_location(frames::locations::LocationId::from_word(index as u64));
        Ok(())
    }

    fn finish_call(&mut self, op: &TirOp, bits: u64) -> Result<Effect<Object, ()>, String> {
        if op.results.is_empty() {
            dec_ref_bits(self.py, bits);
            Ok(Effect::Done)
        } else {
            Ok(Effect::One(self.adopt(bits)))
        }
    }

    fn adopt(&mut self, bits: u64) -> Object {
        if !MoltObject::from_bits(bits).is_ptr() {
            return Object(bits, Source::Stable);
        }
        let credit = self.credits.entry(bits).or_insert(Credits {
            generation: self.owned.len() + 1,
            count: 0,
        });
        credit.count += 1;
        let generation = credit.generation;
        self.owned.push(Acquisition::Held { bits, generation });
        Object(bits, Source::Credit(generation))
    }

    // Never read the heap to check a retired register. A new allocation
    // at the same address receives a different invocation-local generation.
    fn validate(&self, word: Object) -> Result<(), String> {
        let live = match word.1 {
            Source::ActivationSlot(id) => self
                .frames
                .last()
                .is_some_and(|frame| frame.identities.contains_key(&id)),
            Source::Stable => true,
            Source::CInitializer => false,
            Source::PollReceiver => self.poll.is_some(),
            Source::StaticCell { module, index } => Image::current(|image| {
                Ok(image
                    .block(module)?
                    .get(index as usize)
                    .is_some_and(|cell| cell.load(Ordering::Acquire) == word.0))
            })?,
            Source::Credit(generation) | Source::SavedHome { generation, .. } => self
                .credits
                .get(&word.0)
                .is_some_and(|c| c.generation == generation),
            Source::Home {
                depth,
                address,
                publication,
            } => {
                if self
                    .frames
                    .get(depth)
                    .and_then(|active| active.publications.get(&address))
                    != Some(&publication)
                {
                    return Err("expired frame binding view".into());
                }
                // SAFETY: this activation still holds the publication. A
                // callback can replace the binding through a locals proxy.
                // Inspect the slot first, never the possibly retired object.
                let ptr = crate::provenance::abi::const_ptr::<molt_codegen_abi::FrameBindingHome>(
                    address,
                )
                .ok_or("invalid borrowed home")?;
                let current = unsafe { ptr.read() };
                current.holds_reference() && current.bits == word.0
            }
        };
        if live {
            Ok(())
        } else {
            Err(match word.1 {
                Source::Credit(generation) | Source::SavedHome { generation, .. } => {
                    if let Some(Acquisition::Ended(end)) = self.owned.get(generation - 1) {
                        return Err(format!("ownership generation ended at {end}"));
                    }
                    "missing runtime ownership generation"
                }
                Source::Home { .. } => "expired frame binding view",
                Source::StaticCell { .. } => "replaced static cell value",
                Source::ActivationSlot(_) => "expired activation slot",
                Source::PollReceiver => "expired poll receiver",
                Source::CInitializer => "use of a C initializer outside the call that runs it",
                Source::Stable => unreachable!("stable values are always live"),
            }
            .into())
        }
    }

    /// A retained owner can outlive the particular borrow presented by
    /// this operand. Report both facts without dereferencing retired bits.
    fn validate_operand(&self, op: &TirOp, index: usize, word: Object) -> Result<(), String> {
        self.validate(word).map_err(|error| {
            let id = op.operands.get(index);
            let matching_bits = self.credits.contains_key(&word.0);
            format!(
                "{error} at operand {index} {id:?} from {}, credit for matching bits {matching_bits}",
                word.1.kind()
            )
        })
    }

    fn withdraw(&mut self, word: Object, end: CreditEnd) -> Result<(), String> {
        self.validate(word)?;
        if word.1 != Source::Stable {
            let credit = self.credits.get_mut(&word.0).ok_or_else(|| {
                let kind = word.1.kind();
                format!("transfer of a borrowed {kind} without a retain")
            })?;
            credit.count -= 1;
            if credit.count == 0 {
                // Cleanup pops the first acquisition itself on the last release.
                if !matches!(end, CreditEnd::Cleanup) {
                    self.owned[credit.generation - 1] = Acquisition::Ended(end);
                }
                self.credits.remove(&word.0);
            }
        }
        Ok(())
    }

    fn retain(&mut self, word: Object) -> Object {
        crate::inc_ref_bits(self.py, word.0);
        self.adopt(word.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AllocationClaims {
    stable: Option<molt_ir::ClassId>,
    release: bool,
    producer: OpCode,
}

impl Image<'_> {
    // SAFETY: the caller pins the instance and its class under the runtime token.
    unsafe fn matches_class(&self, ptr: *mut u8, id: molt_ir::ClassId) -> Result<bool, String> {
        use crate::object::layout::{ClassDefinition, class_definition};
        let slots = self.class_slots.get_or_init(|| {
            self.slots
                .iter()
                .map(|(owner, slot)| (molt_ir::ClassId::of_definition(owner), slot))
                .collect()
        });
        let slot = *slots
            .get(&id)
            .ok_or_else(|| format!("no program slot for {id:?}"))?;
        let expected = ClassDefinition::from_program_slot(slot).ok_or("invalid class slot")?;
        let class = unsafe { crate::object::object_class_bits(ptr) };
        let Some(owner) = MoltObject::from_bits(class).as_ptr() else {
            return Ok(false);
        };
        Ok(unsafe {
            crate::object_type_id(owner) == crate::TYPE_ID_TYPE
                && class_definition(owner) == Some(expected)
        })
    }

    fn check_class(&self, ptr: *mut u8, claim: AllocationClaims) -> Result<(), String> {
        if let Some(id) = claim.stable {
            // Called while the input is pinned, including the terminal release.
            if !unsafe { self.matches_class(ptr, id) }? {
                self.contradicted.store(true, Ordering::Relaxed);
                return Err(format!(
                    "false stable allocation class {id:?} on {:?}",
                    claim.producer
                ));
            }
            self.checks.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Evaluate release claims while the class, live weak references and
/// finalizer are still observable. A revival can lead to a later attempt.
/// SAFETY: the runtime holds the terminal storage and class edges.
pub(crate) unsafe fn observe_release(py: &PyToken<'_>, ptr: *mut u8, flags: u32) {
    if CURRENT.get().is_null() {
        return;
    }
    Image::current(|image| {
        let Some(claims) = image.observed_objects.lock().get(&ptr.addr()).cloned() else {
            return Ok(());
        };
        for claim in claims {
            let mut reason = image.check_class(ptr, claim).err();
            if claim.release {
                let registered = flags & crate::object::HEADER_FLAG_HAS_WEAKREF != 0
                    && crate::object::weakref::live_registration_count(py, ptr) != 0;
                if registered || unsafe { crate::object::object_has_finalizer(py, ptr) } {
                    image.contradicted.store(true, Ordering::Relaxed);
                    reason = Some(format!(
                        "false {:?} on {:?} (live weak reference: {registered})",
                        ProofKind::ReleaseUnobservable,
                        claim.producer
                    ));
                } else {
                    image.checks.fetch_add(1, Ordering::Relaxed);
                }
            }
            if let Some(reason) = reason {
                let _ = image.workers.failure.set(reason);
            }
        }
        Ok(())
    })
    .expect("active document");
}

/// Only committed death ends the poll binding and outstanding claims.
/// A suspended task may still poll or resurrect in its finalizer.
pub(crate) fn retire_object(ptr: *mut u8) {
    if CURRENT.get().is_null() {
        return;
    }
    Image::current(|image| {
        image.tasks.lock().remove(&ptr.addr());
        image.observed_objects.lock().remove(&ptr.addr());
        Ok(())
    })
    .expect("active document");
}

struct BeforeStep {
    pending: bool,
    entries: u64,
}

impl Image<'_> {
    fn witness(&self, op: &TirOp, proof: ProofKind, holds: bool) -> Result<(), String> {
        if !holds {
            self.contradicted.store(true, Ordering::Relaxed);
            return Err(format!(
                "false {proof:?} on {:?} at {:?}",
                op.opcode, op.source_span
            ));
        }
        self.checks.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

impl Invocation<'_, '_> {
    /// The outer type of an object whose class is exactly builtin list,
    /// tuple, dict or set; `DynBox` for any other object.
    fn exact_container(py: &PyToken<'_>, ptr: *mut u8) -> TirType {
        use crate::object::{
            object_class_is_builtin, object_is_exact_builtin_dict, object_is_exact_builtin_list,
        };
        let unknown = || Box::new(TirType::DynBox);
        // The live invocation credit pins this object through the reads.
        unsafe {
            let type_id = crate::object_type_id(ptr);
            if object_is_exact_builtin_list(py, ptr) {
                TirType::List(unknown())
            } else if object_is_exact_builtin_dict(py, ptr) {
                TirType::Dict(unknown(), unknown())
            } else if type_id == crate::TYPE_ID_TUPLE
                && object_class_is_builtin(py, ptr, |builtins| builtins.tuple)
            {
                TirType::Tuple(None)
            } else if type_id == crate::object::heap_kinds_generated::TYPE_ID_SET
                && object_class_is_builtin(py, ptr, |builtins| builtins.set)
            {
                // A frozenset has its own type id.
                TirType::Set(unknown())
            } else {
                TirType::DynBox
            }
        }
    }

    fn scalar(&self, word: Object) -> Result<(TirType, Option<i64>), String> {
        self.validate(word)?;
        let value = MoltObject::from_bits(word.0);
        let fact = if let Some(n) = value.as_int() {
            (TirType::I64, Some(n))
        } else if value.is_bool() {
            (TirType::Bool, None)
        } else if value.is_float() {
            (TirType::F64, None)
        } else if value.is_none() {
            (TirType::None, None)
        } else if let Some(ptr) = value.as_ptr() {
            // The live invocation credit pins this object through the read.
            match unsafe { crate::object_type_id(ptr) } {
                crate::TYPE_ID_STRING => (TirType::Str, None),
                crate::TYPE_ID_BIGINT => match crate::to_i64(value) {
                    Some(n) => (TirType::I64, Some(n)),
                    None => (TirType::BigInt, None),
                },
                // An exact container proof names the builtin class with no
                // claim about contents. A subclass instance has no such type.
                _ => (Self::exact_container(self.py, ptr), None),
            }
        } else {
            return Err("invalid result word".into());
        };
        Ok(fact)
    }
}

impl ExecutionHost for Invocation<'_, '_> {
    type Word = Object;
    type Exception = ();

    type Witness = Option<BeforeStep>;

    fn begin_step(&self, op: &TirOp, args: &[Object]) -> Result<Self::Witness, String> {
        if CURRENT.get().is_null() {
            return Ok(None);
        }
        Image::current(|image| {
            image.last_step.set(Some(op.into()));
            if op.flags().is_empty()
                && op.exact_result_proof().is_none()
                && !op.definition_facts().stable_instance_class
            {
                return Ok(None);
            }
            if op.has_proof(ProofKind::I64Exact) {
                for &arg in args {
                    self.validate(arg)?;
                }
                // Bool is an integer operand in Python arithmetic. Its
                // numeric projection says nothing about the result's tag.
                let checked = molt_passes::tir::check_arithmetic(op, args, |arg| {
                    let word = MoltObject::from_bits(arg.0);
                    word.as_bool()
                        .map(i64::from)
                        .or_else(|| self.scalar(*arg).ok()?.1)
                });
                match checked {
                    Ok(true) => {
                        image.checks.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(false) => {
                        image.unchecked.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(reason) => {
                        image.contradicted.store(true, Ordering::Relaxed);
                        return Err(reason);
                    }
                }
            }
            if op.has_proof(ProofKind::BoundsChecked) {
                let [base, index, ..] = args else {
                    return Err("missing checked index operands".into());
                };
                self.validate(*base)?;
                let index = self.scalar(*index)?.1;
                let len = MoltObject::from_bits(base.0).as_ptr().and_then(|ptr| {
                    // Inspect storage before a store can release its old element.
                    // Calling Python len here would introduce another effect.
                    unsafe {
                        match crate::object_type_id(ptr) {
                            crate::TYPE_ID_LIST
                            | crate::TYPE_ID_LIST_INT
                            | crate::TYPE_ID_LIST_BOOL => {
                                Some(crate::builtins::containers::list_len(ptr))
                            }
                            crate::TYPE_ID_TUPLE => {
                                Some(crate::builtins::containers::tuple_len(ptr))
                            }
                            _ => None,
                        }
                    }
                });
                if let Some(len) = len {
                    image.witness(
                        op,
                        ProofKind::BoundsChecked,
                        index
                            .and_then(|i| usize::try_from(i).ok())
                            .is_some_and(|i| i < len),
                    )?;
                } else {
                    image.unchecked.fetch_add(1, Ordering::Relaxed);
                }
            }
            Ok(Some(BeforeStep {
                pending: exception_pending(self.py),
                entries: image.entries.get(),
            }))
        })
    }

    fn finish_step(
        &self,
        op: &TirOp,
        witness: Self::Witness,
        result: Option<&Object>,
        raised: bool,
    ) -> Result<(), String> {
        let Some(before) = witness else { return Ok(()) };
        Image::current(|image| {
            let pending = raised || exception_pending(self.py);
            if op.has_proof(ProofKind::Nothrow) {
                if before.pending {
                    image.unchecked.fetch_add(1, Ordering::Relaxed);
                } else {
                    image.witness(op, ProofKind::Nothrow, !pending)?;
                }
            }
            if op.has_proof(ProofKind::CallbackFree) {
                image.witness(
                    op,
                    ProofKind::CallbackFree,
                    image.entries.get() == before.entries,
                )?;
            }
            if pending {
                return Ok(());
            }
            let release = op.has_proof(ProofKind::ReleaseUnobservable);
            let stable = molt_ir::class_identity::stable_allocation_class(op);
            if release || stable.is_some() {
                let &word = result.ok_or("missing allocation result")?;
                self.validate(word)?;
                let ptr = MoltObject::from_bits(word.0)
                    .as_ptr()
                    .ok_or("expected instance")?;
                let claim = AllocationClaims {
                    stable,
                    release,
                    producer: op.opcode,
                };
                image.check_class(ptr, claim)?;
                // A constructor may return a shared object. An obligation
                // belongs to its lifetime, not to a particular result SSA
                // value. Keep every distinct claim until committed death.
                let mut objects = image.observed_objects.lock();
                let claims = objects.entry(ptr.addr()).or_default();
                if !claims.contains(&claim) {
                    claims.push(claim);
                }
            }
            let exact = op.exact_result_proof();
            if exact.is_some() || op.has_proof(ProofKind::InlineInt) {
                if let (Some(TirType::Class(id)), Some(&word)) = (&exact, result) {
                    self.validate(word)?;
                    let holds = match MoltObject::from_bits(word.0).as_ptr() {
                        Some(ptr) => unsafe { image.matches_class(ptr, *id) }?,
                        None => false,
                    };
                    return image.witness(op, ProofKind::ExactResult, holds);
                }
                if op.results.len() != 1 || result.is_none() {
                    image.unchecked.fetch_add(1, Ordering::Relaxed);
                    return Ok(());
                }
                let (ty, integer) = self.scalar(*result.expect("one result"))?;
                match molt_passes::tir::check_scalar_result(op, &ty, integer) {
                    Ok(count) => {
                        image.checks.fetch_add(count, Ordering::Relaxed);
                    }
                    Err(reason) => {
                        image.contradicted.store(true, Ordering::Relaxed);
                        return Err(reason);
                    }
                }
            }
            Ok(())
        })
    }

    fn resume_state(&self) -> Result<i64, String> {
        Ok(crate::object::molt_obj_get_state_attached_body(
            self.py,
            self.poll.ok_or("no active poll")?,
        ))
    }

    fn fuel_exhausted(&mut self) {
        CURRENT.with(|slot| {
            if !slot.get().is_null() {
                Image::current(|image| {
                    image.exhausted.store(true, Ordering::Relaxed);
                    Ok(())
                })
                .expect("attached reference image");
            }
        });
    }

    fn copy_value(&mut self, op: &TirOp, value: &Object) -> Result<Object, String> {
        use molt_ir::tir::op_kinds_generated::RefcountBalanceRole;
        self.validate_operand(op, 0, *value)?;
        match op.reference_effect() {
            RefcountBalanceRole::Increment => Ok(self.retain(*value)),
            RefcountBalanceRole::NotRefcountBalance => Ok(*value),
            RefcountBalanceRole::Decrement => Err("a release cannot alias its input".into()),
        }
    }

    fn unwind(&self) -> Result<(Object, ()), String> {
        exception_pending(self.py)
            .then(|| (Object(MoltObject::none().bits(), Source::Stable), ()))
            .ok_or_else(|| "unwind without an active exception".to_string())
    }

    fn closure(&mut self, callable: &Object) -> Result<Object, String> {
        self.validate(*callable)?;
        let bits = crate::builtins::callable::molt_function_closure_bits_attached_body(
            self.py, callable.0,
        );
        if bits == 0 {
            return Err("missing hidden environment of compiled call".into());
        }
        crate::inc_ref_bits(self.py, bits);
        Ok(self.adopt(bits))
    }

    fn prepare_call(
        &mut self,
        caller: &TirFunction,
        callee: &TirFunction,
        incoming: &mut [Object],
    ) -> Result<(), String> {
        use molt_ir::ir::ParameterCustody;
        if !caller.drop_placement.is_placed() && callee.drop_placement.is_placed() {
            for (position, word) in incoming.iter_mut().enumerate() {
                if callee.parameter_custody(position) == ParameterCustody::Transferred {
                    self.validate(*word)?;
                    *word = self.retain(*word);
                }
            }
        }
        Ok(())
    }

    fn enter_activation(
        &mut self,
        callable: Option<&Object>,
        inputs: &[Object],
    ) -> Result<(), String> {
        for &word in callable.into_iter().chain(inputs) {
            self.validate(word)?;
        }
        if !CURRENT.get().is_null() {
            Image::current(|image| {
                image.entries.set(image.entries.get() + 1);
                Ok(())
            })?;
        }
        let publication = callable.map(|word| {
            crate::builtins::frames::FrameInvocationGuard::for_callable(self.py, word.0)
        });
        self.frames.push(Activation {
            linked: false,
            identities: Default::default(),
            linked_splices: Vec::new(),
            enclosing: crate::builtins::frames::records::top(),
            charge: None,
            publications: Default::default(),
            _publication: publication,
        });
        Ok(())
    }

    fn export_results(&mut self, body: &TirFunction, words: &mut [Object]) -> Result<(), String> {
        if self.frames.last().is_some_and(|f| f.charge.is_some()) {
            return Err("return with outstanding recursion charge".into());
        }
        for word in words {
            self.validate(*word)?;
            if let Source::SavedHome { generation, .. } = word.1 {
                word.1 = Source::Credit(generation);
            }
            if matches!(
                word.1,
                Source::Home { .. } | Source::StaticCell { .. } | Source::PollReceiver
            ) {
                if body.drop_placement.is_placed() {
                    let credit = self
                        .credits
                        .get(&word.0)
                        .ok_or("returning a borrowed result without a retain")?;
                    word.1 = Source::Credit(credit.generation);
                } else {
                    *word = self.retain(*word);
                }
            }
        }
        Ok(())
    }

    fn discard_result(&mut self, word: Object) -> Result<(), String> {
        self.withdraw(word, CreditEnd::Discard)?;
        dec_ref_bits(self.py, word.0);
        Ok(())
    }

    fn return_activation(&mut self) {
        let frame = self.frames.pop().expect("balanced activations");
        // A refusal may bypass the bracket's pop and the final take. Retire
        // records while their borrowed places are live, then drain each owner.
        crate::builtins::frames::pop_spliced_frames(self.py, frame.linked_splices.len());
        for slot in frame.identities.values() {
            slot.finish(self.py);
        }
        if frame.linked {
            crate::builtins::frames::compiled_entry::exit(self.py);
        }
    }

    fn materialize(
        &mut self,
        op: &TirOp,
        seed: molt_ir::tir::op_kinds_generated::SccpConstantSeedRule,
    ) -> Result<Object, String> {
        if let Some((kind, bytes)) = molt_ir::literal_payload::literal_cell_operand(op) {
            return self.literal(kind, bytes);
        }
        let value =
            molt_passes::tir::literal(op, seed).ok_or("unsupported literal representation")?;
        let bits = match value {
            ConstVal::Int(n) => {
                let word = crate::builtins::numbers::int_bits_from_i128(self.py, n.into());
                if MoltObject::from_bits(word).is_none() {
                    return Err("integer literal allocation failed".into());
                }
                word
            }
            ConstVal::Float(n) => MoltObject::from_float(n).bits(),
            ConstVal::Bool(bit) => MoltObject::from_bool(bit).bits(),
            ConstVal::None => MoltObject::none().bits(),
            ConstVal::Str(_) | ConstVal::Tuple(_) | ConstVal::Range { .. } => {
                return Err("compound constant requires a constructor".into());
            }
        };
        Ok(self.adopt(bits))
    }

    fn predicate(&self, value: &Object) -> Option<bool> {
        self.validate(*value).ok()?;
        Some(crate::object::ops_convert::molt_is_truthy_attached_body(self.py, value.0) != 0)
    }

    fn switch_key(&self, value: &Object) -> Option<i64> {
        self.validate(*value).ok()?;
        MoltObject::from_bits(value.0).as_int()
    }

    fn apply(
        &mut self,
        body: &TirFunction,
        op: &TirOp,
        args: &[Object],
    ) -> Result<Effect<Object, ()>, String> {
        use crate::builtins::{exceptions, frames};
        use molt_ir::tir::op_kinds_generated::RefcountBalanceRole;
        use molt_ir::{OpKind, frame_entry::FrameEntryKind};
        // Every other use of an initializer is refused with its operand.
        let initializer = match (op.runtime, args) {
            (
                Some(RuntimeFn::CpythonAbiRunStaticExtensionInit),
                &[Object(at, Source::CInitializer), ..],
            ) => Some(at),
            _ => None,
        };
        for (index, &arg) in args.iter().enumerate() {
            if index > 0 || initializer.is_none() {
                self.validate_operand(op, index, arg)?;
            }
        }
        use molt_ir::tir::op_kinds_generated::{ActivationSlot, activation_slot};
        if let Some(ActivationSlot::Reserve) = activation_slot(op.opcode) {
            let [id] = op.results.as_slice() else {
                return Err("activation slot needs one result".into());
            };
            let frame = self.frames.last_mut().ok_or("slot without activation")?;
            let slot = frame.identities.entry(*id).or_default();
            if slot.0.get() != 0 || frame.linked_splices.contains(id) {
                return Err("reinitializing a live activation slot".into());
            }
            // Only the link ABI receives a pointer. Registers carry the SSA
            // identity, never the address of the borrowed storage.
            return Ok(Effect::One(Object(
                MoltObject::none().bits(),
                Source::ActivationSlot(*id),
            )));
        }
        if let Some(index) = op.spliced_frame_identity_operand() {
            let Some(Object(_, Source::ActivationSlot(id))) = args.get(index) else {
                return Err("expected an activation slot".into());
            };
            if op.operands.get(index) != Some(id) {
                return Err("activation slot identity mismatch".into());
            }
            let frame = self.frames.last_mut().ok_or("slot outside activation")?;
            let slot = frame.identities.get(id).ok_or("expired activation slot")?;
            return match (activation_slot(op.opcode), op.runtime, args) {
                (Some(ActivationSlot::Occupied), None, [_]) => Ok(Effect::One(Object(
                    MoltObject::from_bool(slot.0.get() != 0).bits(),
                    Source::Stable,
                ))),
                (None, Some(RuntimeFn::SplicedFrameLink), [function, location, _]) => {
                    if frame.linked_splices.contains(id) {
                        return Err("activation slot already linked".into());
                    }
                    let address = crate::provenance::abi::expose_address(slot.0.as_ptr());
                    frames::molt_spliced_frame_link_attached_body(
                        self.py, function.0, location.0, address,
                    );
                    frame.linked_splices.push(*id);
                    Ok(Effect::Done)
                }
                (None, Some(RuntimeFn::SplicedFrameFinish), [_])
                    if !frame.linked_splices.contains(id) =>
                {
                    slot.finish(self.py);
                    Ok(Effect::Done)
                }
                _ => Err("invalid activation slot use".into()),
            };
        }
        if args
            .iter()
            .any(|arg| matches!(arg.1, Source::ActivationSlot(_)))
        {
            return Err("activation slot escaped its borrower".into());
        }
        if op.opcode == OpCode::NativeSymbolAddr {
            let symbol = op
                .routing()
                .native_callable_symbol
                .map(|name| body.names().resolve(name))
                .ok_or("a symbol address without its symbol")?;
            let at = C_INITIALIZERS
                .iter()
                .position(|(name, _)| *name == symbol)
                .ok_or_else(|| format!("this judge links no C module with {symbol}"))?;
            return Ok(Effect::One(Object(at as u64, Source::CInitializer)));
        }
        if let Some(at) = initializer {
            let [_, name, spec, module] = args else {
                return Err("the call of a C initializer takes four operands".into());
            };
            let (_, initializer) = C_INITIALIZERS[at as usize];
            // The entry reads back an address that compiled code passes in a word.
            let address = crate::provenance::abi::expose_address(initializer as *const ());
            let bits =
                crate::cpython_abi_hooks::molt_cpython_abi_run_static_extension_init_attached_body(
                    self.py, address, name.0, spec.0, module.0,
                );
            return self.finish_call(op, bits);
        }
        if matches!(
            op.runtime,
            Some(RuntimeFn::SplicedFramePop | RuntimeFn::SplicedFrameCaptureOrigin)
        ) {
            let count = args
                .last()
                .and_then(|arg| crate::to_i64(MoltObject::from_bits(arg.0)))
                .and_then(|n| usize::try_from(n).ok())
                .ok_or("invalid spliced frame count")?;
            let frame = self.frames.last_mut().ok_or("pop outside activation")?;
            let remaining = frame
                .linked_splices
                .len()
                .checked_sub(count)
                .ok_or("unbalanced spliced frame pop")?;
            match (op.runtime, args) {
                (Some(RuntimeFn::SplicedFramePop), [_]) => {
                    frames::pop_spliced_frames(self.py, count)
                }
                (Some(RuntimeFn::SplicedFrameCaptureOrigin), [exc, n]) => {
                    exceptions::molt_spliced_frame_capture_origin_attached_body(self.py, exc.0, n.0)
                }
                _ => return Err("invalid spliced frame exit".into()),
            }
            frame.linked_splices.truncate(remaining);
            return Ok(Effect::Done);
        }
        if let Some([yes, no]) =
            molt_ir::tir::op_kinds_generated::opcode_truth_selection_table(op.opcode)
        {
            let [condition, _] = args else {
                return Err("binary selection requires two arguments".into());
            };
            let truth = self.predicate(condition).ok_or("invalid truth operand")?;
            let selected = args[if truth { yes } else { no }];
            crate::inc_ref_bits(self.py, selected.0);
            return self.finish_call(op, selected.0);
        }
        if let Some(function) = op.word_helper_target()
            && let Some(answer) = invoke_word_helper(self.py, function, args)?
        {
            return match answer {
                Returned::Object(bits) => self.finish_call(op, bits),
                Returned::Void if op.results.is_empty() => Ok(Effect::Done),
                Returned::Void => Err(format!("discarded result used from {function:?}")),
            };
        }
        match (op.opcode, op.origin, args) {
            (OpCode::IsPending, _, [word]) => {
                let pending = word.0 == MoltObject::pending().bits();
                return Ok(Effect::One(Object(
                    MoltObject::from_bool(pending).bits(),
                    Source::Stable,
                )));
            }
            (OpCode::CodeIs, _, [callable]) => {
                let target = op.callee.ok_or("unbound code comparison")?;
                let ptr = MoltObject::from_bits(callable.0)
                    .as_ptr()
                    .ok_or("code comparison requires a function")?;
                // SAFETY: the live operand pins the function and its current
                // code object. A runtime builtin has no document entry.
                let same = unsafe {
                    if crate::object_type_id(ptr) != crate::TYPE_ID_FUNCTION {
                        return Err("code comparison requires a function".into());
                    }
                    let address = crate::object::layout::function_fn_ptr(ptr);
                    let entry = entry_address();
                    if address == entry || address == poll_address() {
                        let code = crate::object::layout::function_code_bits(ptr);
                        Image::current(|image| Ok(image.code_identity(code)? == target))?
                    } else {
                        false
                    }
                };
                return Ok(Effect::One(Object(
                    MoltObject::from_bool(same).bits(),
                    Source::Stable,
                )));
            }
            (OpCode::FunctionClosure, _, [callable]) => {
                return self.closure(callable).map(Effect::One);
            }
            (OpCode::AsyncWorkPending, _, []) => {
                let pending = crate::builtins::signal_ext::async_work_pending();
                return self.finish_call(op, MoltObject::from_bool(pending).bits());
            }
            (OpCode::RecursionAdmits, _, []) => {
                use crate::state::recursion::{recursion_depth, recursion_limit_get};
                let admitted = recursion_depth(self.py) < recursion_limit_get(self.py);
                return Ok(Effect::One(Object(
                    MoltObject::from_bool(admitted).bits(),
                    Source::Stable,
                )));
            }
            (OpCode::RecursionCount, _, []) => {
                let frame = self.frames.last_mut().ok_or("missing recursion frame")?;
                if frame.charge.is_some() {
                    return Err("duplicate recursion charge".into());
                }
                frame.charge = Some(
                    crate::state::recursion::RecursionGuard::enter(self.py)
                        .ok_or("recursion charge without admission")?,
                );
                return Ok(Effect::Done);
            }
            (OpCode::RecursionRelease, _, []) => {
                self.frames
                    .last_mut()
                    .and_then(|frame| frame.charge.take())
                    .ok_or("missing recursion charge")?;
                return Ok(Effect::Done);
            }
            (
                OpCode::Copy,
                Some(
                    kind @ (OpKind::ExceptionNewBuiltin
                    | OpKind::ExceptionNewBuiltinEmpty
                    | OpKind::ExceptionNewBuiltinOne
                    | OpKind::ExceptionMatchBuiltin),
                ),
                _,
            ) => {
                let tag = op
                    .payload
                    .builtin_exception_tag()
                    .and_then(|tag| u64::try_from(tag).ok())
                    .ok_or("invalid builtin exception tag")?;
                let bits = match (kind, args) {
                    (OpKind::ExceptionNewBuiltin, [values]) => {
                        exceptions::molt_exception_new_builtin_attached_body(self.py, tag, values.0)
                    }
                    (OpKind::ExceptionNewBuiltinOne, [arg]) => {
                        exceptions::molt_exception_new_builtin_one_attached_body(
                            self.py, tag, arg.0,
                        )
                    }
                    (OpKind::ExceptionNewBuiltinEmpty, []) => {
                        exceptions::molt_exception_new_builtin_empty_attached_body(self.py, tag)
                    }
                    (OpKind::ExceptionMatchBuiltin, [exception]) => {
                        exceptions::molt_exception_match_builtin_attached_body(
                            self.py,
                            exception.0,
                            tag,
                        )
                    }
                    _ => return Err("invalid builtin exception operands".into()),
                };
                return self.finish_call(op, bits);
            }
            (
                OpCode::Copy,
                Some(OpKind::ExceptionLastPending | OpKind::ExceptionFinallyPendingObserver),
                [],
            ) => {
                let bits = if op.is_async_work_poll()
                    && crate::builtins::signal_ext::async_work_pending()
                {
                    if let Some(location) = op.frame_location() {
                        Self::publish_location(location)?;
                    }
                    exceptions::molt_async_work_poll_and_exception_last_pending_attached_body(
                        self.py,
                    )
                } else {
                    exceptions::molt_exception_last_pending_attached_body(self.py)
                };
                return self.finish_call(op, bits);
            }
            (OpCode::Copy, Some(OpKind::ExceptionPush | OpKind::ExceptionPop), []) => {
                if op.origin == Some(OpKind::ExceptionPush) {
                    exceptions::exception_stack_push_in(self.py);
                } else {
                    exceptions::exception_stack_pop(self.py);
                }
                return self.finish_call(op, MoltObject::none().bits());
            }
            (OpCode::AllocTask, _, [_, ..]) => {
                let (function, words) = molt_ir::tir::ops::alloc_task_operands(args);
                let id = op.callee.ok_or("unbound task poll")?;
                let size = op.payload.allocation_size().ok_or("missing task size")?;
                let bits = Image::current(|image| {
                    image.construct_task(
                        self.py,
                        id,
                        TaskFrame {
                            layout: bindings::allocation_layout(op),
                            size,
                        },
                        Some(function.0),
                        &words.iter().map(|word| word.0).collect::<Vec<_>>(),
                    )
                })?;
                return self.finish_call(op, bits);
            }
            (OpCode::TaskWait, _, [future]) => {
                let task = self.poll.ok_or("no active poll")?;
                let frame =
                    crate::provenance::abi::mut_ptr::<u8>(task).ok_or("invalid poll frame")?;
                let child = MoltObject::from_bits(future.0)
                    .as_ptr()
                    .ok_or("wait requires a future")?;
                // SAFETY: poll_tir lends this frame through the invocation.
                // The checked operand pins the child. Use the same admission
                // as poll_future_value before lending it to the scheduler.
                unsafe {
                    if crate::object::object_poll_fn(child) == 0 {
                        return Err("wait requires a pollable object".into());
                    }
                    crate::async_rt::generators_async::molt_sleep_register_attached_body(
                        self.py, frame, child,
                    );
                }
                return Ok(Effect::Done);
            }
            (OpCode::StateSet | OpCode::StateYield, _, _) => {
                crate::object::molt_obj_set_state_attached_body(
                    self.py,
                    self.poll.ok_or("no active poll")?,
                    op.resume_state().ok_or("no resume state")?,
                );
                return Ok(Effect::Done);
            }
            (OpCode::Copy, Some(OpKind::StatefulLocalsRegister), [names, layout]) => {
                let id = op.callee.ok_or("missing layout owner")?;
                let bits = frames::register_stateful_locals(
                    self.py,
                    crate::state::runtime_state::PollOwner::Interpreted(id),
                    names.0,
                    layout.0,
                );
                return self.finish_call(op, bits);
            }
            (OpCode::ClosureLoad | OpCode::ClosureStore, _, [object, tail @ ..]) => {
                use crate::builtins::functions;
                let ptr = MoltObject::from_bits(object.0)
                    .as_ptr()
                    .ok_or("missing closure owner")?;
                let offset = op
                    .activation_slot_offset()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("invalid closure offset")?;
                let (_, task) = Image::current(|image| {
                    image
                        .tasks
                        .lock()
                        .get(&ptr.addr())
                        .copied()
                        .ok_or("unknown closure layout".into())
                })?;
                let size = task.size as usize;
                if !offset.is_multiple_of(size_of::<u64>())
                    || offset
                        .checked_add(size_of::<u64>())
                        .is_none_or(|end| end > size)
                    || (offset < task.layout.payload_base_offset() as usize
                        && !molt_codegen_abi::GeneratorEdgeSlot::ALL
                            .iter()
                            .any(|slot| slot.byte_offset() == offset))
                {
                    return Err(format!(
                        "invalid task payload access at {offset} of {size} bytes"
                    ));
                }
                let address = crate::provenance::abi::expose_address(ptr);
                // SAFETY: the task is pinned, and the byte range is an
                // admitted owning slot, never the raw state word.
                let bits = unsafe {
                    match (op.opcode, tail) {
                        (OpCode::ClosureLoad, []) => functions::molt_closure_load_attached_body(
                            self.py,
                            address,
                            offset as u64,
                        ),
                        (OpCode::ClosureStore, [value]) => {
                            functions::molt_closure_store_attached_body(
                                self.py,
                                address,
                                offset as u64,
                                value.0,
                            )
                        }
                        _ => return Err("invalid closure operation".into()),
                    }
                };
                return self.finish_call(op, bits);
            }
            (OpCode::IterNext | OpCode::ForIter, _, [iterator]) => {
                let value =
                    crate::object::ops_iter::molt_iter_next_attached_body(self.py, iterator.0);
                return self.finish_call(op, value);
            }
            (OpCode::IterNextUnboxed | OpCode::IterNextUnpack2, _, [iterator])
            | (OpCode::Copy, Some(OpKind::IterNextUnboxed), [iterator]) => {
                use crate::object::ops_iter;
                let pair = op.opcode == OpCode::IterNextUnpack2;
                let mut output = [MoltObject::none().bits(); 2];
                let address = crate::provenance::abi::expose_address(output.as_mut_ptr());
                // SAFETY: both entries write at most two owned words into
                // this exclusive live array and return a boxed done flag.
                let done = unsafe {
                    if pair {
                        ops_iter::molt_iter_next_unpack2_attached_body(self.py, iterator.0, address)
                    } else {
                        ops_iter::molt_iter_next_unboxed_attached_body(self.py, iterator.0, address)
                    }
                };
                let mut results = Vec::with_capacity(op.results.len());
                for bits in output.into_iter().take(1 + usize::from(pair)).chain([done]) {
                    if results.len() < op.results.len() {
                        results.push(self.adopt(bits));
                    } else {
                        dec_ref_bits(self.py, bits);
                    }
                }
                return Ok(Effect::Many(results));
            }
            // A legal miss leaves the iterator untouched (iter_step G5).
            // The miss edge's IterNextUnboxed owns the item or exhaustion.
            (OpCode::SequenceIterStep, _, [_]) => {
                return Ok(Effect::Pair(
                    Object(MoltObject::none().bits(), Source::Stable),
                    Object(MoltObject::from_bool(false).bits(), Source::Stable),
                ));
            }
            (OpCode::LoadAttr, Some(OpKind::ExceptionFieldGet), [object]) => {
                let field = bindings::exception_field(op).ok_or("invalid exception member")?;
                let bits = crate::builtins::exceptions::molt_exception_field_get_attached_body(
                    self.py,
                    object.0,
                    u64::from(field as u8),
                );
                return self.finish_call(op, bits);
            }
            (OpCode::LoadAttr, Some(OpKind::Load | OpKind::GuardedLoad), [object, ..])
            | (OpCode::StoreAttr, Some(OpKind::Store), [object, _, ..]) => {
                use crate::object::{accessors, native_instance};
                let ptr = MoltObject::from_bits(object.0)
                    .as_ptr()
                    .ok_or("field access needs an instance")?;
                let offset = op
                    .field_offset()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("invalid field offset")?;
                // SAFETY: all operands are pinned. Prove the raw access fits
                // the instance, excluding its trailing namespace word.
                let bits = unsafe {
                    if !(crate::object_type_id(ptr) == crate::TYPE_ID_OBJECT
                        || native_instance::has_fields(ptr))
                        || !offset.is_multiple_of(size_of::<u64>())
                        || offset
                            .checked_add(2 * size_of::<u64>())
                            .is_none_or(|end| end > native_instance::field_payload_size(ptr))
                    {
                        return Err(format!("field offset {offset} outside instance payload"));
                    }
                    if op.opcode == OpCode::StoreAttr {
                        accessors::molt_object_field_set_attached_body(
                            self.py,
                            object.0,
                            offset as u64,
                            args[1].0,
                        )
                    } else {
                        accessors::molt_object_field_get_attached_body(
                            self.py,
                            object.0,
                            offset as u64,
                        )
                    }
                };
                return self.finish_call(op, bits);
            }
            (OpCode::ObjectNewBound | OpCode::ObjectAllocPlanned, _, [class, ..]) => {
                // Use the actual class, never a release plan being checked.
                let bits =
                    crate::builtins::types::molt_object_new_bound_attached_body(self.py, class.0);
                return self.finish_call(op, bits);
            }
            (OpCode::Copy, Some(OpKind::ObjectNew), []) => {
                return self.finish_call(
                    op,
                    crate::builtins::types::molt_object_new_attached_body(self.py),
                );
            }
            (
                _,
                Some(OpKind::GuardedFieldGet | OpKind::GuardedFieldSet),
                [object, version, rest @ ..],
            ) => {
                use crate::object::accessors;
                let definition = op
                    .routing()
                    .class_definition
                    .as_ref()
                    .ok_or("missing field owner")?;
                let slot = self.slots.resolve(definition.symbol(body.names()))?;
                let name = op.name(body.names()).ok_or("missing guarded field name")?;
                let pointer = crate::provenance::abi::expose_address(name.as_ptr());
                let size = name.len() as u64;
                let offset = op.field_offset().ok_or("missing field offset")? as u64;
                // SAFETY: the name is borrowed from the frozen body and
                // the caller holds all object credits across this access.
                let bits = unsafe {
                    match (op.origin, rest) {
                        (Some(OpKind::GuardedFieldGet), []) => {
                            accessors::molt_guarded_field_get_attached_body(
                                self.py, object.0, slot, version.0, offset, pointer, size,
                            )
                        }
                        (Some(OpKind::GuardedFieldSet), [value]) => {
                            accessors::molt_guarded_field_set_attached_body(
                                self.py, object.0, slot, version.0, offset, value.0, pointer, size,
                            )
                        }
                        _ => return Err("invalid guarded field arguments".into()),
                    }
                };
                return self.finish_call(op, bits);
            }
            _ => {}
        }
        let action = op.opcode.word_operation();
        if action != molt_ir::tir::op_kinds_generated::WordOperation::None {
            let [word] = args else {
                return Err("word operation requires one input".into());
            };
            let input = if action.takes_integer() {
                let object = MoltObject::from_bits(word.0);
                if !object.is_int() && !object.is_ptr() {
                    return Err("expected integer carrier".into());
                }
                crate::to_i64(object).ok_or("unavailable i64 carrier")? as u64
            } else {
                word.0
            };
            let bits =
                concrete::evaluate_word(action, input).ok_or("invalid representation guard")?;
            return self.finish_call(op, bits);
        }
        if let Some(checked) = op.opcode.checked_binary() {
            let [a, b] = args else {
                return Err("checked arithmetic requires two operands".into());
            };
            let integer = |value: &Object| {
                crate::to_i64(MoltObject::from_bits(value.0)).ok_or("expected i64")
            };
            let (low, overflow) = molt_ir::tir::op_semantics::Arithmetic::from(checked)
                .checked(integer(a)?, integer(b)?);
            let bits = crate::builtins::numbers::int_bits_from_i128(self.py, low.into());
            return Ok(Effect::Pair(
                self.adopt(bits),
                Object(MoltObject::from_bool(overflow).bits(), Source::Stable),
            ));
        }
        let (positive, negated) =
            molt_passes::tir::passes::value_identity::canonical_predicate(op.opcode);
        if positive == OpCode::Bool {
            let [word] = args else {
                return Err("truth requires one operand".into());
            };
            let truth = self.predicate(word).ok_or("indeterminate truth")?;
            return self.finish_call(op, MoltObject::from_bool(truth != negated).bits());
        }
        if positive == OpCode::Is {
            let [left, right] = args else {
                return Err("identity requires two object handles".into());
            };
            let same = crate::object::ops_compare::molt_is_attached_body(self.py, left.0, right.0);
            let truth = MoltObject::from_bits(same)
                .as_bool()
                .ok_or("identity returned a non-boolean")?;
            return self.finish_call(op, MoltObject::from_bool(truth != negated).bits());
        }
        if op.opcode == OpCode::ExceptionPending {
            let pending = exceptions::molt_exception_pending_attached_body(self.py) != 0;
            return self.finish_call(op, MoltObject::from_bool(pending).bits());
        }
        let change = op.reference_effect();
        if change.is_refcount_balance() {
            let [word] = args else {
                return Err("reference operation requires one input".into());
            };
            let result = if change == RefcountBalanceRole::Increment {
                self.retain(*word)
            } else {
                self.withdraw(*word, CreditEnd::Operation(op.into()))?;
                dec_ref_bits(self.py, word.0);
                Object(MoltObject::none().bits(), Source::Stable)
            };
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(result)
            });
        }
        if let Some(edge) = op.exception_edge_body() {
            let pending = if op.is_async_work_poll() {
                exceptions::molt_async_work_poll_and_exception_pending_attached_body(self.py)
            } else {
                exceptions::molt_exception_pending_attached_body(self.py)
            };
            if pending != 0 {
                if let molt_ir::tir::ops::ExceptionEdgeBody::Origin { location, capture } = edge {
                    if let Some(index) = location {
                        Self::publish_location(index)?;
                    }
                    let homes = frames::compiled_entry::linked_record()
                        .map_or(0, |record| record.base() as u64);
                    match capture {
                        RuntimeFn::ExceptionFrameOrigin => {
                            exceptions::molt_exception_frame_origin_attached_body(self.py, homes);
                        }
                        other => return Err(format!("unavailable frame capture {other:?}")),
                    }
                }
                return Ok(Effect::Taken(Object(pending, Source::Stable)));
            }
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(Object(pending, Source::Stable))
            });
        }
        if op.opcode == OpCode::GlobalSlotBase {
            let [layout] = args else {
                return Err("expected global slot layout".into());
            };
            let bits = crate::builtins::namespace_slots::molt_global_slot_base_attached_body(
                self.py, layout.0,
            );
            return self.finish_call(op, bits);
        }
        if matches!(
            op.opcode,
            OpCode::ModuleSlot
                | OpCode::StaticCellBase
                | OpCode::StaticCellLoad
                | OpCode::StaticCellSet
                | OpCode::GlobalSlotGet
        ) {
            use crate::builtins::{module_table, modules, namespace_slots};
            use molt_codegen_abi::static_cell::{
                generate_static_cell_load, generate_static_cell_store,
            };
            let registry = module_table::module_registry().ok_or("missing module registry")?;
            let slot = op.global_slot();
            let name = if let Some(slot) = slot {
                body.names().resolve(slot.module)
            } else {
                op.name(body.names()).ok_or("module slot without owner")?
            };
            let id = registry
                .id_of(name)
                .ok_or_else(|| format!("missing registry row {name}"))?;
            if op.opcode == OpCode::ModuleSlot {
                return self.finish_call(op, MoltObject::from_int(i64::from(id)).bits());
            }
            if op.opcode == OpCode::StaticCellBase {
                let base = Image::current(|image| slot_base(image.block(id)?))?;
                return self.finish_call(op, base);
            }
            let slot = slot.ok_or("absent global slot metadata")?;
            let index = slot.index;
            if op.opcode == OpCode::GlobalSlotGet {
                let [base, module, key] = args else {
                    return Err("expected global base, module and key".into());
                };
                let value = if slot.cell {
                    Image::current(|image| read_global(self.py, image.block(id)?, base.0, index))?
                } else {
                    namespace_slots::with_global_words(
                        self.py,
                        MoltObject::from_int(i64::from(id)).bits(),
                        |words| read_global(self.py, words, base.0, index),
                    )?
                };
                let bits = value.unwrap_or_else(|| {
                    modules::molt_module_get_global_attached_body(self.py, module.0, key.0)
                });
                return self.finish_call(op, bits);
            }
            return Image::current(|image| {
                let words = image.block(id)?;
                if index as usize >= words.len() {
                    return Err("static cell outside module block".into());
                }
                let mut memory = SlotMemory {
                    py: self.py,
                    words,
                    machine: molt_codegen_abi::boxed_word::Evaluate,
                };
                if op.opcode == OpCode::StaticCellLoad {
                    let bits = generate_static_cell_load(index, |offset| {
                        memory
                            .at(words.as_ptr().addr() as u64, offset)
                            .load(Ordering::Acquire)
                    });
                    if bits == NAMESPACE_SLOT_UNBOUND {
                        return Err("static cell read before initialization".into());
                    }
                    let source = if MoltObject::from_bits(bits).is_ptr() {
                        Source::StaticCell { module: id, index }
                    } else {
                        Source::Stable
                    };
                    return Ok(Effect::One(Object(bits, source)));
                }
                let [base, value] = args else {
                    return Err("expected cell base and value".into());
                };
                if slot_base(words)? != base.0 {
                    return Err("static cell base belongs to another module".into());
                }
                generate_static_cell_store(
                    &mut memory,
                    base.0,
                    index,
                    value.0,
                    molt_codegen_abi::MOLT_REFCOUNT_ATOMIC,
                );
                self.finish_call(op, MoltObject::none().bits())
            });
        }
        if matches!(op.opcode, OpCode::BoxVal | OpCode::UnboxVal) {
            // Every reference value already has its full runtime word.
            // A boxed result needs its own credit, independent of the source.
            let [input] = args else {
                return Err("invalid carrier conversion".into());
            };
            self.validate(*input)?;
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(self.retain(*input))
            });
        }
        if op.opcode == OpCode::ModuleImportClosed {
            use crate::builtins::module_table;
            let [id] = args else {
                return Err("expected a closed import coordinate".into());
            };
            let registry = module_table::module_registry().ok_or("missing module registry")?;
            let words = registry.ready_words();
            MoltObject::from_bits(id.0)
                .as_int()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n < words.len())
                .ok_or("invalid closed import coordinate")?;
            let mut memory = SlotMemory {
                py: self.py,
                words,
                machine: molt_codegen_abi::boxed_word::Evaluate,
            };
            let bits = molt_codegen_abi::module_ready::generate_module_import_closed(
                &mut memory,
                words.as_ptr().addr() as u64,
                id.0,
                |memory, boxed| module_table::molt_module_ensure_attached_body(memory.py, boxed),
            );
            return self.finish_call(op, bits);
        }
        match op.frame_dispatch_kind() {
            Some(kind) if op.frame_home_index().is_some() => {
                return self.home_op(body, op, kind, args);
            }
            // As in lowering, the return owns the exit, even when a
            // function has several return sites or borrows its caller.
            Some(OpKind::TraceExit | OpKind::Line) => return Ok(Effect::Done),
            Some(OpKind::TraceEnterSlot) => {
                let active = self.frames.last_mut().ok_or("missing activation")?;
                if active.linked {
                    return Err("frame already linked in this activation".into());
                }
                let slot = self
                    .slots
                    .resolve(op.name(body.names()).ok_or("missing frame owner")?)?;
                if op.frame_entry_value().map(FrameEntryKind::from_entry_value)
                    == Some(FrameEntryKind::Stateful)
                {
                    let task = self
                        .poll
                        .and_then(crate::provenance::abi::mut_ptr::<u8>)
                        .ok_or("stateful entry outside poll")?;
                    frames::compiled_entry::resume(self.py, slot, task);
                } else {
                    frames::compiled_entry::enter(self.py, slot);
                }
                active.linked = true;
                if exception_pending(self.py) {
                    return Err("failed to link compiled frame".into());
                }
                return Ok(Effect::Done);
            }
            Some(OpKind::FrameSetLocation) => {
                let index = op
                    .published_location()
                    .ok_or("missing published location")?;
                Self::publish_location(index)?;
                return Ok(Effect::Done);
            }
            _ => {}
        }
        use crate::call::bind;
        if matches!(
            op.opcode,
            OpCode::LoadMethod | OpCode::LoadSpecialMethod | OpCode::LoadSuperMethod
        ) {
            return self.load_method(body, op, args);
        }
        if op.opcode == OpCode::CallargsPushMethodReceiver {
            let [builder, receiver] = args else {
                return Err("missing method receiver".into());
            };
            if receiver.0 == molt_codegen_abi::loaded_method_null_bits() as u64 {
                return Ok(Effect::Done);
            }
            // SAFETY: the builder and receiver remain live during the push.
            let status = unsafe {
                bind::molt_callargs_push_pos_attached_body(self.py, builder.0, receiver.0)
            };
            self.withdraw(*receiver, CreditEnd::Operation(op.into()))?;
            dec_ref_bits(self.py, receiver.0);
            return self.finish_call(op, status);
        }
        if let Some((id, arity, closure)) = op.compiled_callable() {
            return self.construct_function(op, args, id, arity, closure);
        }
        if op.opcode == OpCode::Copy && op.origin == Some(OpKind::BuiltinFunc) {
            let (function, _, _) = op.builtin_callable()?;
            let [name] = args else {
                return Err(format!("unnamed {function:?} needs a callable trampoline"));
            };
            let bits = crate::builtins::functions::resolve_named_builtin(self.py, name.0)
                .ok_or_else(|| format!("raw {function:?} needs a callable trampoline"))?;
            return self.finish_call(op, bits);
        }
        if let Some(form) = op.call_argument_form() {
            let builder = match form.runtime_constructor() {
                RuntimeFn::CallargsNew => bind::molt_callargs_new_attached_body(self.py, 0, 0),
                RuntimeFn::CallargsNewExpanded => {
                    bind::molt_callargs_new_expanded_attached_body(self.py, 0, 0)
                }
                entry => return Err(format!("unknown builder entry {entry:?}")),
            };
            return self.finish_call(op, builder);
        }
        if let Some((kind, entry)) = op.builder_call() {
            let [callable, builder] = args else {
                return Err("builder call needs callable and builder".into());
            };
            let site = self.cache_site(body, op, kind)?;
            let site = MoltObject::from_int(site).bits();
            let invoke = match entry {
                RuntimeFn::CallBindIc => bind::molt_call_bind_ic_attached_body,
                RuntimeFn::CallIndirectIc => bind::molt_call_indirect_ic_attached_body,
                RuntimeFn::CallBindIcOwned => bind::molt_call_bind_ic_owned_attached_body,
                _ => return Err(format!("unknown builder consumer {entry:?}")),
            };
            // The single-use builder always leaves this frame. An ordinary
            // callable follows the same SSA custody as a positional call.
            // Check both claims before releasing either after drop placement.
            if entry == RuntimeFn::CallBindIcOwned {
                if callable.0 == builder.0 {
                    return Err("the argument builder cannot be its own callable".into());
                }
                if body.drop_placement.is_placed() {
                    self.transfer(body, op, args)?;
                } else {
                    self.withdraw(*builder, CreditEnd::Operation(op.into()))?;
                    self.transfer(body, op, std::slice::from_ref(callable))?;
                }
            } else {
                self.withdraw(*builder, CreditEnd::Operation(op.into()))?;
            }
            let bits = invoke(self.py, site, callable.0, builder.0);
            return self.finish_call(op, bits);
        }
        if let Some(call) = molt_ir::tir::ops::builtin_call_view(op, body.names(), args)
            && let Some(display) = call.display_entry()
        {
            for word in call.arguments {
                // SAFETY: the generated signature admits one borrowed object.
                let Some(Returned::Void) =
                    (unsafe { invoke_attached_words(self.py, display, &[word.0]) })
                else {
                    return Err(format!("invalid display ABI for {display:?}"));
                };
                if exception_pending(self.py) {
                    break;
                }
            }
            return Ok(if op.results.is_empty() {
                Effect::Done
            } else {
                Effect::One(Object(MoltObject::none().bits(), Source::Stable))
            });
        }
        if let Some(shape) = Unpack::of(op) {
            let [sequence] = args else {
                return Err("unpack requires one borrowed source".into());
            };
            let mut outputs = vec![MoltObject::none().bits(); op.results.len()];
            let address = crate::provenance::abi::expose_address(outputs.as_mut_ptr());
            // SAFETY: the verifier and the shared shape bind the count to
            // this writable range. The runtime rolls back partial writes.
            let status = unsafe {
                match shape {
                    Unpack::Exact => crate::object::ops::molt_unpack_sequence_attached_body(
                        self.py,
                        sequence.0,
                        outputs.len() as u64,
                        address,
                    ),
                    Unpack::Star { before, after } => {
                        crate::object::ops::molt_unpack_star_attached_body(
                            self.py,
                            sequence.0,
                            before as u64,
                            after as u64,
                            address,
                        )
                    }
                }
            };
            // Both unpack entries restore all slots to None on failure.
            // Publish those slots and let the TIR exception edge run.
            let none = MoltObject::none().bits();
            if status != 0
                && (status != none
                    || !exception_pending(self.py)
                    || outputs.iter().any(|&word| word != none))
            {
                return Err("invalid unpack failure state".into());
            }
            return Ok(Effect::Many(
                outputs.into_iter().map(|bits| self.adopt(bits)).collect(),
            ));
        }
        self.operands.clear();
        let slot_call = op.code_slot_call(body.names());
        if let Some((_, prefix)) = slot_call {
            use molt_ir::code_slots::CodeSlotWord;
            self.operands.push(match prefix {
                CodeSlotWord::Count(count) => count,
                CodeSlotWord::Slot(owner) => self.slots.resolve(owner)?,
            });
        }
        self.operands.extend(args.iter().map(|word| word.0));
        if op.opcode == OpCode::Copy {
            use crate::builtins::types;
            match (op.origin, args) {
                (
                    Some(
                        kind @ (OpKind::ConstEllipsis
                        | OpKind::ConstNotImplemented
                        | OpKind::Missing),
                    ),
                    [],
                ) => {
                    use crate::object::ops_sys;
                    let bits = match kind {
                        OpKind::ConstEllipsis => ops_sys::molt_ellipsis_attached_body(self.py),
                        OpKind::ConstNotImplemented => {
                            ops_sys::molt_not_implemented_attached_body(self.py)
                        }
                        OpKind::Missing => ops_sys::molt_missing_attached_body(self.py),
                        _ => unreachable!(),
                    };
                    // The runtime owns the immortal singleton.
                    return Ok(if op.results.is_empty() {
                        Effect::Done
                    } else {
                        Effect::One(Object(bits, Source::Stable))
                    });
                }
                (Some(OpKind::TypeOf), [value]) => {
                    return self
                        .finish_call(op, types::molt_type_of_attached_body(self.py, value.0));
                }
                (Some(OpKind::BuiltinType), [tag]) => {
                    return self
                        .finish_call(op, types::molt_builtin_type_attached_body(self.py, tag.0));
                }
                (Some(OpKind::ClassSetDefinition | OpKind::GuardLayout), [object, tail @ ..]) => {
                    let definition = op
                        .routing()
                        .class_definition
                        .as_ref()
                        .ok_or("missing class definition")?;
                    let slot = self.slots.resolve(definition.symbol(body.names()))?;
                    let bits = match (op.origin, tail) {
                        (Some(OpKind::ClassSetDefinition), []) => {
                            types::molt_class_set_definition_attached_body(self.py, object.0, slot)
                        }
                        // SAFETY: object and version are validated live words.
                        (Some(OpKind::GuardLayout), [version]) => unsafe {
                            crate::object::accessors::molt_guard_layout_attached_body(
                                self.py, object.0, slot, version.0,
                            )
                        },
                        _ => return Err("invalid class statement operands".into()),
                    };
                    return self.finish_call(op, bits);
                }
                (Some(OpKind::ClassDef), _) => {
                    let OpPayload::ClassLayout(layout) = &op.payload else {
                        return Err("missing class layout".into());
                    };
                    if layout.operand_count() != Some(args.len()) {
                        return Err("invalid class operand count".into());
                    }
                    let (bases, attrs) = self.operands[1..].split_at(layout.bases);
                    let address = |words: &[u64]| {
                        if words.is_empty() {
                            0
                        } else {
                            crate::provenance::abi::expose_address(words.as_ptr())
                        }
                    };
                    // SAFETY: checked layout partitions the pinned, borrowed word array.
                    let bits = unsafe {
                        crate::object::ops::molt_guarded_class_def_attached_body(
                            self.py,
                            args[0].0,
                            address(bases),
                            layout.bases as u64,
                            address(attrs),
                            layout.attributes as u64,
                            layout.size,
                            layout.version,
                            layout.flags as u64,
                        )
                    };
                    return self.finish_call(op, bits);
                }
                _ => {}
            }
        }
        let attribute = op.named_attribute(body.names());
        if let Some((entry, name)) = attribute {
            use crate::builtins::attributes;
            use molt_ir::tir::call_targets::AttributeName;
            match name {
                AttributeName::Operand => {}
                AttributeName::Literal(text) => {
                    if args.is_empty() {
                        return Err("attribute lacks receiver".into());
                    }
                    let name =
                        self.literal(molt_ir::literal_cell::LiteralKind::Str, text.as_bytes())?;
                    self.operands.insert(1, name.0);
                }
                AttributeName::Site(kind, text) => {
                    let site = MoltObject::from_int(self.cache_site(body, op, kind)?).bits();
                    let ptr = text.as_ptr();
                    let len = text.len() as u64;
                    // SAFETY: the interned bytes belong to this frozen row;
                    // all object inputs remain borrowed during the lookup.
                    let bits = unsafe {
                        match (entry, args) {
                            (RuntimeFn::GetAttrObjectIc, [receiver]) => {
                                attributes::molt_get_attr_object_ic_attached_body(
                                    self.py, receiver.0, ptr, len, site,
                                )
                            }
                            (RuntimeFn::SetAttrObjectIc, [receiver, value]) => {
                                attributes::molt_set_attr_object_ic_attached_body(
                                    self.py, receiver.0, ptr, len, value.0, site,
                                )
                            }
                            _ => return Err(format!("invalid attribute operands for {entry:?}")),
                        }
                    };
                    return self.finish_call(op, bits);
                }
            }
        }
        if let Some(names) = op.keyword_names()
            && let Some(prefix) = op.keyword_call_callee_words()
        {
            let positional = args
                .len()
                .checked_sub(prefix + names.len())
                .ok_or("short keyword call")?;
            let callable = args.first().ok_or("missing keyword callable")?.0;
            for &name in &names.0 {
                let text = body.names().resolve(name);
                let word =
                    self.literal(molt_ir::literal_cell::LiteralKind::Str, text.as_bytes())?;
                self.operands.push(word.0);
            }
            self.surrender(body, op, args)?;
            let address = crate::provenance::abi::expose_address(self.operands[1..].as_ptr());
            let invoke = if op.opcode == OpCode::CallLoadedMethod {
                bind::molt_call_loaded_method_vector_owned_attached_body
            } else {
                bind::molt_call_vector_owned_attached_body
            };
            let bits = invoke(
                self.py,
                callable,
                address,
                positional as u64,
                names.len() as u64,
            );
            return self.finish_call(op, bits);
        }
        if op.opcode == OpCode::CallLoadedMethod {
            let [callable, receiver, rest @ ..] = args else {
                return Err("missing loaded pair".into());
            };
            self.surrender(body, op, args)?;
            let address = crate::provenance::abi::expose_address(self.operands[2..].as_ptr());
            let bits = bind::molt_call_loaded_method_spilled_attached_body(
                self.py,
                callable.0,
                receiver.0,
                address,
                rest.len() as u64,
            );
            return self.finish_call(op, bits);
        }
        if op.is_positional_source_call()
            || molt_ir::tir::call_targets::guarded_dispatch(op)
                == Some(molt_ir::ir::GuardedDispatch::Speculative)
        {
            if op.argument_custody().is_some() {
                self.surrender(body, op, args)?;
            }
            let Some((&callable, positional)) = self.operands.split_first() else {
                return Err("source call lacks its callable".into());
            };
            let bits = if op.argument_custody().is_some() {
                let key = op.runtime_candidate_key();
                let address = crate::provenance::abi::expose_address(positional.as_ptr());
                crate::object::ops_builtins::molt_call_func_owned_attached_body(
                    self.py,
                    callable,
                    address,
                    positional.len() as u64,
                    key,
                )
            } else {
                // SAFETY: the invocation owns all operands for this call.
                unsafe { bind::call_bind_borrowed(self.py, callable, None, positional, &[], &[]) }
            };
            return self.finish_call(op, bits);
        }
        match (op.opcode, op.origin) {
            (OpCode::BuildDict, _) | (OpCode::Copy, Some(OpKind::DictNew)) => {
                let (pairs, tail) = self.operands.as_chunks::<2>();
                if !tail.is_empty() {
                    return Err("dictionary needs complete pairs".into());
                }
                let (keys, values): (Vec<_>, Vec<_>) = pairs
                    .iter()
                    .copied()
                    .map(|[key, value]| (key, value))
                    .unzip();
                // SAFETY: both arrays have the same length and borrow live credits.
                let bits = unsafe {
                    crate::c_api::molt_api::molt_dict_from_pairs_attached_body(
                        self.py,
                        keys.as_ptr(),
                        values.as_ptr(),
                        keys.len() as u64,
                    )
                };
                return self.finish_call(op, bits);
            }
            (OpCode::BuildSet, _) | (OpCode::Copy, Some(OpKind::SetNew | OpKind::FrozensetNew)) => {
                use crate::builtins::containers_alloc;
                let frozen = op.origin == Some(OpKind::FrozensetNew);
                let new = if frozen {
                    containers_alloc::molt_frozenset_new_attached_body
                } else {
                    containers_alloc::molt_set_new_attached_body
                };
                let insert = if frozen {
                    crate::object::ops_set::molt_frozenset_add_attached_body
                } else {
                    crate::object::ops_set::molt_set_add_attached_body
                };
                let set = new(self.py, args.len() as u64);
                for value in args {
                    if exception_pending(self.py) {
                        break;
                    }
                    let status = insert(self.py, set, value.0);
                    dec_ref_bits(self.py, status);
                }
                return self.finish_call(op, set);
            }
            (OpCode::Copy, Some(OpKind::Len)) => {
                let [value] = args else {
                    return Err("invalid length operands".into());
                };
                return self.finish_call(
                    op,
                    crate::object::ops_sys::molt_len_attached_body(self.py, value.0),
                );
            }
            _ => {}
        }
        if let Some(constructor) = op.fixed_sequence_constructor() {
            use crate::object::builders::{
                molt_list_from_values_attached_body, molt_tuple_from_values_attached_body,
            };
            let address = crate::provenance::abi::expose_address(self.operands.as_ptr());
            let count = self.operands.len() as u64;
            // SAFETY: this range stays live and borrowed for the synchronous
            // constructor call. The invocation owns all operand credits.
            let bits = unsafe {
                match constructor {
                    RuntimeFn::ListFromValues => {
                        molt_list_from_values_attached_body(self.py, address, count)
                    }
                    RuntimeFn::TupleFromValues => {
                        molt_tuple_from_values_attached_body(self.py, address, count)
                    }
                    other => return Err(format!("unbound sequence constructor {other:?}")),
                }
            };
            return self.finish_call(op, bits);
        }
        let (function, custody) = if let Some((function, _)) = slot_call {
            (function, RuntimeBoxedReturn::OwnedValue)
        } else {
            let abi = if let Some((function, _)) = attribute {
                function.boxed_abi()
            } else if positive == OpCode::In {
                RuntimeFn::Contains.boxed_abi()
            } else if let Some(entry) = op.item_runtime() {
                entry.boxed_abi()
            } else if let Some(abi) = op.unary_runtime_abi() {
                Some(abi)
            } else if op.opcode == OpCode::CallRuntime {
                op.runtime.and_then(RuntimeFn::boxed_abi)
            } else if let Some(function) = direct_boxed_runtime(op).or_else(|| op.numeric_runtime())
            {
                function.boxed_abi()
            } else if let Some(call) = molt_ir::runtime_calls::RuntimeCall::from_opcode(op.opcode) {
                Some(call.boxed_abi())
            } else if let Some(call) = op.builtin_call(body.names()) {
                molt_ir::runtime_calls::RuntimeCall::from_op(call.wire_kind)
                    .map(|entry| entry.boxed_abi())
            } else if op.opcode == OpCode::Copy
                && let Some(kind) = op.origin
            {
                op.preserved_boxed_abi(kind)
                    .map_err(|function| format!("non-positional runtime {function:?}"))?
            } else {
                None
            }
            .filter(|abi| abi.arity() == self.operands.len())
            .ok_or_else(|| {
                format!(
                    "no boxed positional ABI for {:?} {:?}",
                    op.opcode, op.runtime
                )
            })?;
            (abi.function, abi.result)
        };
        // SAFETY: the invocation holds the attached token and all credits.
        // Only typed slot coordinates precede the borrowed object words.
        // The generated call selects both target and signature.
        let returned = unsafe { invoke_attached_words(self.py, function, &self.operands) }
            .ok_or_else(|| format!("unavailable attached target {function:?}"))?;
        let result = match (custody, returned) {
            // Pending is an immediate. Only the ready heap result carries
            // a credit. The generated targets exclude raw frame callbacks.
            (
                RuntimeBoxedReturn::OwnedValue | RuntimeBoxedReturn::PollValue,
                Returned::Object(bits),
            ) => Some(self.adopt(bits)),
            (RuntimeBoxedReturn::BorrowedValue, Returned::Object(bits)) => {
                crate::inc_ref_bits(self.py, bits);
                Some(self.adopt(bits))
            }
            (RuntimeBoxedReturn::Void, Returned::Void) => None,
            _ => return Err(format!("incorrect return ABI for {function:?}")),
        };
        let Some(result) = result else {
            return Ok(Effect::Done);
        };
        if positive == OpCode::In && negated {
            let truth = self.predicate(&result).ok_or("indeterminate containment")?;
            self.withdraw(result, CreditEnd::Operation(op.into()))?;
            dec_ref_bits(self.py, result.0);
            return self.finish_call(op, MoltObject::from_bool(!truth).bits());
        }
        if op.results.is_empty() {
            self.discard_result(result)?;
            Ok(Effect::Done)
        } else {
            Ok(Effect::One(result))
        }
    }
}

// HF-829. Python finally saves and clears the raised slot. Exercise the
// stronger machine-state precondition directly: a pending exception at
// both truth tests must neither mask the break nor be replaced by it.
#[test]
fn boxed_loop_exit_preserves_pending_exception() {
    use crate::builtins::exceptions::{
        molt_exception_clear_attached_body, molt_exception_last_pending_attached_body,
    };
    use molt_passes::tir::{Terminator, TirBlock, TirModule, TirValue, ValueId, execute_with};

    let mut body = TirFunction::new(
        molt_ir::PROGRAM_ENTRY_SYMBOL.into(),
        vec![TirType::DynBox; 2],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let test = body.fresh_block();
    let exit = body.fresh_block();
    let flag = body.fresh_value();
    let truth = body.fresh_value();
    body.value_types.insert(flag, TirType::DynBox);
    body.value_types.insert(truth, TirType::Bool);
    body.block_mut(body.entry_block).terminator = Terminator::Branch {
        target: test,
        args: vec![ValueId(0)],
    };
    body.insert_block(TirBlock {
        id: test,
        args: vec![TirValue {
            id: flag,
            ty: TirType::DynBox,
        }],
        ops: vec![TirOp::new(OpCode::Bool, vec![flag], vec![truth])],
        terminator: Terminator::CondBranch {
            cond: truth,
            then_block: exit,
            then_args: vec![],
            else_block: test,
            else_args: vec![ValueId(1)],
        },
    });
    body.insert_block(TirBlock {
        id: exit,
        args: vec![],
        ops: vec![],
        terminator: Terminator::Return { values: vec![flag] },
    });
    let table = molt_ir::FunctionTable::of(&[molt_ir::FunctionIR {
        name: body.name.clone(),
        params: body.param_names.clone(),
        return_abi: body.return_abi,
        ..Default::default()
    }]);
    let entry = table.ids().next().unwrap();
    let module =
        TirModule::from_document(molt_ir::PROGRAM_ENTRY_SYMBOL, table, vec![(entry, body)]);
    RuntimeTestTransaction::with_explicit_capabilities("", |py| {
        let slots = Default::default();
        let literals = Default::default();
        let mut host = Invocation::new(py, &slots, &literals);
        let inputs = [false, true].map(|b| Object(MoltObject::from_bool(b).bits(), Source::Stable));
        let _ = crate::raise_exception::<u64>(py, crate::BuiltinExc::ValueError, "outer");
        assert!(exception_pending(py));
        let before = molt_exception_last_pending_attached_body(py);
        let mut tests = 0;
        let outcome = execute_with(&module, entry, &mut host, &inputs, 16, |op| {
            tests += usize::from(op == OpCode::Bool);
        });
        let after = molt_exception_last_pending_attached_body(py);
        molt_exception_clear_attached_body(py);
        dec_ref_bits(py, after);
        dec_ref_bits(py, before);
        assert_eq!(after, before);
        let Completion::Return(words) = outcome.expect("boxed true must leave the loop") else {
            panic!("truth test raised");
        };
        assert_eq!(tests, 2);
        assert_eq!(words.len(), 1);
        assert_eq!(words[0].0, inputs[1].0);
    });
}

// HF-1652. The word of a C initializer is a position in a table. Read as an
// object it is a small float, so each use but its call must be refused.
#[test]
fn a_c_initializer_has_one_use() {
    let mut body = TirFunction::new(
        molt_ir::PROGRAM_ENTRY_SYMBOL.into(),
        vec![TirType::DynBox; 4],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let result = body.fresh_value();
    let operand = molt_ir::tir::ValueId;
    RuntimeTestTransaction::with_explicit_capabilities("", |py| {
        let slots = Default::default();
        let literals = Default::default();
        let mut host = Invocation::new(py, &slots, &literals);
        let address = Object(0, Source::CInitializer);
        let none = Object(MoltObject::none().bits(), Source::Stable);
        let refused = |answer: Result<(), String>| {
            let error = answer.expect_err("a use of the address as an object");
            assert!(error.contains("outside the call that runs it"), "{error}");
        };
        for opcode in [
            OpCode::BoxVal,
            OpCode::UnboxVal,
            OpCode::IncRef,
            OpCode::DecRef,
            OpCode::Bool,
            OpCode::CheckException,
        ] {
            let op = TirOp::new(opcode, vec![operand(0)], vec![result]);
            refused(host.apply(&body, &op, &[address]).map(drop));
        }
        for opcode in [OpCode::And, OpCode::Or] {
            let op = TirOp::new(opcode, vec![operand(0), operand(1)], vec![result]);
            refused(host.apply(&body, &op, &[address, none]).map(drop));
            refused(host.apply(&body, &op, &[none, address]).map(drop));
        }
        let len = TirOp::new(OpCode::CallRuntime, vec![operand(0)], vec![result])
            .with_runtime(RuntimeFn::Len);
        refused(host.apply(&body, &len, &[address]).map(drop));
        let run = TirOp::new(
            OpCode::CallRuntime,
            (0..4).map(operand).collect(),
            vec![result],
        )
        .with_runtime(RuntimeFn::CpythonAbiRunStaticExtensionInit);
        refused(
            host.apply(&body, &run, &[none, address, none, none])
                .map(drop),
        );
        let copy = TirOp::new(OpCode::Copy, vec![operand(0)], vec![result]);
        refused(host.copy_value(&copy, &address).map(drop));
        refused(host.export_results(&body, &mut [address]));
        refused(host.discard_result(address));
        assert_eq!(host.predicate(&address), None);
        assert_eq!(host.switch_key(&address), None);
    });
}

#[test]
fn replay_arguments_belong_to_one_program() {
    use molt_passes::tir::ReplayInputs;
    let mut request = serde_json::json!({
        "environment": {}, "grants": "", "module_roots": "",
        "executable": "molt", "argv0": "guest.py",
        "args": ["", "two words", "π", "1"]
    });
    for expected in [
        &["guest.py", "", "two words", "π", "1"][..],
        &["guest.py"][..],
    ] {
        let inputs: ReplayInputs = serde_json::from_value(request.clone()).unwrap();
        RuntimeTestTransaction::with_program_inputs(&inputs, |py| {
            crate::object::ops_sys::with_process_argv(py, |args| {
                assert!(
                    args.iter()
                        .map(Vec::as_slice)
                        .eq(expected.iter().map(|s| s.as_bytes()))
                );
            });
        });
        request.as_object_mut().unwrap().remove("args");
    }
}

// HF-204 (95ef454b96). The existing firing fixture cannot tell whether a
// retained length observes a mutation through a second SSA handle.
#[cfg_attr(not(unix), test)]
fn length_after_alias_append_observes_the_writer() {
    let mut body = TirFunction::new(
        molt_ir::PROGRAM_ENTRY_SYMBOL.into(),
        vec![],
        TirType::DynBox,
        molt_ir::FunctionReturnAbi::Value,
    );
    let [
        list,
        item,
        pair,
        unpacked,
        value,
        alias,
        before,
        ignored,
        after,
        observed,
    ] = std::array::from_fn(|_| {
        let id = body.fresh_value();
        body.value_types.insert(id, TirType::DynBox);
        id
    });
    let entry = body.block_mut(body.entry_block);
    entry.ops = vec![
        TirOp::new(OpCode::BuildList, vec![], vec![list]),
        TirOp::new(OpCode::ConstInt, vec![], vec![item]).with_payload(OpPayload::Int(7)),
        TirOp::new(OpCode::BuildTuple, vec![list, item], vec![pair]),
        TirOp::new(OpCode::UnpackSequence, vec![pair], vec![unpacked, value]),
        TirOp::new(OpCode::Copy, vec![unpacked], vec![alias]),
        TirOp::new(OpCode::CallRuntime, vec![list], vec![before]).with_runtime(RuntimeFn::Len),
        TirOp::new(OpCode::CallRuntime, vec![alias, value], vec![ignored])
            .with_runtime(RuntimeFn::ListAppend),
        TirOp::new(OpCode::CallRuntime, vec![list], vec![after]).with_runtime(RuntimeFn::Len),
        TirOp::new(OpCode::BuildTuple, vec![before, after], vec![observed]),
    ];
    entry.terminator = molt_passes::tir::Terminator::Return {
        values: vec![observed],
    };
    let headers = [
        molt_ir::FunctionIR {
            name: "external".into(),
            is_extern: true,
            ..Default::default()
        },
        molt_ir::FunctionIR {
            name: body.name.clone(),
            params: body.param_names.clone(),
            return_abi: body.return_abi,
            ..Default::default()
        },
    ];
    let table = molt_ir::FunctionTable::of(&headers);
    let wire = molt_ir::tir::serialize::serialize_tir_function(&body, &table).unwrap();
    RuntimeTestTransaction::with_explicit_capabilities("", |py| {
        let slots = Default::default();
        let literals = Default::default();
        let mut host = Invocation::new(py, &slots, &literals);
        let outcome = execute_terminal(&headers, vec![None, Some(wire)], &mut host, 64, |_| {})
            .expect("execute the length writer");
        let Completion::Return(words) = outcome else {
            panic!("unexpected exception")
        };
        let [pair] = words.as_slice() else {
            panic!("one Python return object required");
        };
        let lengths = [0, 1].map(|index| {
            let item = crate::object::ops::molt_tuple_getitem_borrowed_attached_body(
                py,
                pair.0,
                MoltObject::from_int(index).bits(),
            );
            MoltObject::from_bits(item).as_int()
        });
        assert_eq!(lengths, [Some(0), Some(1)]);
    });
}

#[cfg(unix)]
fn read_source_rows(path: &std::path::Path) -> Result<molt_ir::BackendIrDocument, String> {
    use molt_backend::module_registry::ApplicationRegistryPacker;
    use molt_ir::addressed_program::AddressedProgram;

    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    AddressedProgram::from_msgpack_reader_with_registry::<ApplicationRegistryPacker>(
        &mut file, false,
    )?
    .into_complete_document()
}

#[cfg(all(unix, feature = "stdlib_fs_extra"))]
#[test]
fn replay_requires_the_declared_format_and_all_bodies() {
    use molt_ir::addressed_program::{encode_complete_lease, encode_lease};
    let file = tempfile::NamedTempFile::new().unwrap();
    let path = file.path();
    let read = || read_source_rows(path);
    let json = br#"{"functions":[{"name":"molt_main","params":[],"return_abi":"void","ops":[{"kind":"ret_void"}]}]}"#;
    std::fs::write(path, json).unwrap();
    assert!(read().is_err());
    let document = molt_ir::BackendIrDocument::deserialize_with_registry::<
        molt_backend::module_registry::ApplicationRegistryPacker,
        _,
    >(&mut serde_json::Deserializer::from_slice(json))
    .unwrap();

    // A daemon could fill this hole from its store. A judge cannot.
    std::fs::write(path, encode_lease(&document, |_| false).unwrap()).unwrap();
    assert!(read().is_err());
    std::fs::write(path, encode_complete_lease(&document).unwrap()).unwrap();
    let rows = read().unwrap();
    assert_eq!(rows.ir.functions[0].name, molt_ir::PROGRAM_ENTRY_SYMBOL);
}

/// Admit a final file. The map reads no body before a program enters it.
#[cfg(unix)]
fn open_final(
    path: &std::path::Path,
    digest: &[u8; 32],
) -> Result<molt_ir::tir::final_program::FinalProgram, String> {
    let admit = || {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        // SAFETY: a writer gives a complete file its name and never writes it
        // again. A replacement is another file.
        let map = unsafe { memmap2::Mmap::map(&file) }.map_err(|e| e.to_string())?;
        molt_ir::tir::final_program::FinalProgram::read(map, digest)
    };
    admit().map_err(|error| format!("{}: {error}", path.display()))
}

/// The time of one replay by phase. A caller that stops this process gets no
/// report, so the channel also gets a line when a phase begins.
#[cfg(unix)]
struct Effort {
    row: usize,
    channel: std::os::unix::net::UnixStream,
    now: molt_passes::tir::ReplayPhase,
    since: std::time::Instant,
    seconds: std::collections::BTreeMap<molt_passes::tir::ReplayPhase, f64>,
    functions: usize,
    steps: usize,
}

#[cfg(unix)]
impl Effort {
    /// End the present phase and return it, so that a nested one can go back.
    fn enter(&mut self, phase: molt_passes::tir::ReplayPhase) -> molt_passes::tir::ReplayPhase {
        use std::io::Write;
        let first = !self.seconds.contains_key(&phase);
        let now = std::time::Instant::now();
        let spent = now.duration_since(std::mem::replace(&mut self.since, now));
        *self.seconds.entry(self.now).or_default() += spent.as_secs_f64();
        let before = std::mem::replace(&mut self.now, phase);
        if first {
            self.seconds.entry(phase).or_default();
            let line = serde_json::json!({
                "row": self.row, "running": phase, "effort": self.report(),
            });
            // The report fails on the same channel if its reader has gone.
            let _ = writeln!(self.channel, "{line}");
        }
        before
    }

    /// The verifier runs inside the execution, which gives up that time.
    fn executed(&mut self, verified: std::time::Duration, steps: usize) {
        use molt_passes::tir::ReplayPhase::{Execute, Verify};
        *self.seconds.entry(Execute).or_default() -= verified.as_secs_f64();
        *self.seconds.entry(Verify).or_default() += verified.as_secs_f64();
        self.steps += steps;
    }

    fn end(&mut self) -> serde_json::Value {
        self.enter(self.now);
        self.report()
    }

    fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "seconds": self.seconds, "functions": self.functions, "steps": self.steps,
        })
    }
}

// HF-204 (95ef454b96). A correct pre-pass pair of lengths cannot rule out
// an iterator bound cached across a writer. Only the guest's complete trace
// through the transforming pass distinguishes those cases. The differential
// driver supplies its actual build input and pinned interpreter observations.
// Run as the sole test so unrelated tests cannot write to the capture files.
#[cfg(unix)]
#[test]
#[ignore = "tests/molt_diff supplies the backend input and owns both output streams"]
fn guest_output_survives_optimization() -> Result<(), String> {
    use molt_ir::tir::final_program::{FinalBodies, FinalProgram};
    use molt_passes::tir::{
        ProgramStage, ProgramView, ReplayPhase, ReplaySubject, TargetInfo, replay_document,
    };
    use std::fs::File;
    use std::io::{self, BufRead, Read, Seek, Write};
    use std::os::fd::AsFd;
    use std::os::unix::fs::{FileExt, MetadataExt};

    enum Judged<'a> {
        Source(Box<molt_ir::BackendIrDocument>),
        Final(FinalBodies<'a>),
    }

    // The memory guard already provides two seekable anonymous files.
    // Positional reads leave their write offsets alone. Neither libtest
    // banners nor compiler diagnostics are part of the observed guest.
    fn mark(stream: &mut (impl Write + AsFd)) -> io::Result<(File, u64)> {
        stream.flush()?;
        let mut file = File::from(stream.as_fd().try_clone_to_owned()?);
        let start = file.stream_position()?;
        Ok((file, start))
    }

    use sha2::{Digest, Sha256};

    fn sha256(text: &str) -> Result<[u8; 32], String> {
        let mut digest = [0; 32];
        let (digits, rest) = text.as_bytes().as_chunks::<2>();
        let hex = |digit: u8| char::from(digit).to_digit(16);
        if !rest.is_empty() || digits.len() != digest.len() {
            return Err("invalid digest of a final program".into());
        }
        for (byte, &[high, low]) in digest.iter_mut().zip(digits) {
            let value = hex(high).zip(hex(low)).map(|(high, low)| high * 16 + low);
            *byte = value.ok_or("invalid digest of a final program")? as u8;
        }
        Ok(digest)
    }

    // The same pass over the anonymous file checks the oracle, compares the
    // compiled guest when available and fingerprints the full observation.
    // A prefix mismatch must not hide a later difference between two runs.
    fn compare(
        (mut file, start): (File, u64),
        expected: &[u8],
        stream: &str,
        compiled: Option<&[u8]>,
        mut digest: Option<&mut Sha256>,
    ) -> Result<(Option<String>, bool), String> {
        let end = file.stream_position().map_err(|error| error.to_string())?;
        let len = end.checked_sub(start).ok_or("guest rewound output")?;
        let mut matched = compiled.is_some_and(|b| b.len() as u64 == len);
        let mut difference = None;
        if let Some(hash) = &mut digest {
            hash.update(len.to_be_bytes());
        }
        let mut buf = [0; 8192];
        let mut pos = 0;
        while pos < len {
            let count = (len - pos).min(buf.len() as u64) as usize;
            file.read_exact_at(&mut buf[..count], start + pos)
                .map_err(|error| error.to_string())?;
            let chunk = &buf[..count];
            let offset = pos as usize;
            if let Some(hash) = &mut digest {
                hash.update(chunk);
            }
            if let Some(guest) = compiled
                && matched
            {
                matched = guest[offset..offset + count] == *chunk;
            }
            if difference.is_none()
                && let Some(rest) = expected.get(offset..)
                && let Some(i) = chunk.iter().zip(rest).position(|(a, b)| a != b)
            {
                difference = Some(format!(
                    "{stream} differs at byte {}: expected {}, got {}",
                    offset + i,
                    rest[i],
                    chunk[i]
                ));
            }
            pos += count as u64;
        }
        if difference.is_none() && len != expected.len() as u64 {
            difference = Some(format!(
                "{stream} differs at byte {}: expected {} bytes, got {len}",
                len.min(expected.len() as u64),
                expected.len()
            ));
        }
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        // The row owns the comparison now. Keeping mismatched output in
        // these anonymous files would accumulate every failure in a shard.
        if len > 0 && metadata.is_file() && metadata.nlink() == 0 {
            file.set_len(start).map_err(|e| e.to_string())?;
            file.seek(io::SeekFrom::Start(start))
                .map_err(|e| e.to_string())?;
        }
        Ok((difference, matched))
    }

    use std::os::unix::net::UnixStream;
    // Keep the response channel separate from byte-exact guest output.
    let mut endpoint = String::new();
    if io::stdin()
        .read_line(&mut endpoint)
        .map_err(|e| e.to_string())?
        == 0
    {
        length_after_alias_append_observes_the_writer();
        return Ok(());
    }
    let channel = UnixStream::connect(endpoint.trim_end()).map_err(|e| e.to_string())?;
    let mut stream = io::BufReader::new(channel);
    let mut row = 0usize;
    // The library of the last program that links one, with the verdict on each
    // of its bodies. The next program that links it does not check them again.
    let mut library: Option<FinalProgram> = None;
    loop {
        let mut header = String::new();
        if stream.read_line(&mut header).map_err(|e| e.to_string())? == 0 {
            return Ok(());
        }
        // One binary frame per observation: status and the lengths of
        // stdout and stderr. The oracle always precedes the optional guest.
        type ObservationHeader = (i32, usize, usize);
        type Request = (
            ReplaySubject,
            String,
            molt_passes::tir::ReplayInputs,
            ObservationHeader,
            std::num::NonZeroU32,
            Option<ObservationHeader>,
        );
        let (subject, pipeline, inputs, (exit, stdout_len, stderr_len), steps, compiled): Request =
            serde_json::from_str(&header).map_err(|e| e.to_string())?;
        let mut expected = vec![
            0;
            stdout_len
                .checked_add(stderr_len)
                .ok_or("output length overflow")?
        ];
        stream
            .read_exact(&mut expected)
            .map_err(|e| e.to_string())?;
        let (stdout, stderr) = expected.split_at(stdout_len);
        let compiled = match compiled {
            Some((status, out, err)) => {
                let mut bytes = vec![
                    0;
                    out.checked_add(err)
                        .ok_or("compiled output length overflow")?
                ];
                stream
                    .read_exact(&mut bytes)
                    .map_err(|error| error.to_string())?;
                Some((status, out, bytes))
            }
            None => None,
        };
        let mut compiled_match = None;
        let mut fingerprint = None;
        let mut reached = std::collections::HashSet::new();
        let mut observations = 0usize;
        let mut difference = None;
        let mut limited = false;
        let mut checks = 0usize;
        let mut unchecked = 0usize;
        let effort = std::cell::RefCell::new(Effort {
            row,
            channel: stream.get_ref().try_clone().map_err(|e| e.to_string())?,
            now: ReplayPhase::Read,
            since: std::time::Instant::now(),
            seconds: Default::default(),
            functions: 0,
            steps: 0,
        });
        let enter = |phase| effort.borrow_mut().enter(phase);
        enter(ReplayPhase::Read);
        let verdict = (|| -> Result<(), String> {
            let target = [
                TargetInfo::native_release_fast(),
                TargetInfo::llvm_release_fast(),
            ]
            .into_iter()
            .find(|info| info.target.as_str() == pipeline)
            .ok_or("unknown target pipeline")?;
            // Read inside the verdict after both output frames. Bad input
            // refuses just this row without losing the following request.
            let opened;
            let program = match subject {
                ReplaySubject::Source(path) => {
                    let mut document = read_source_rows(&path)?;
                    // The backend resolves structured merge operands on their
                    // incoming edges before constructing SSA. An uninterpreted Phi
                    // cannot be forwarded as a Copy of its first input.
                    let environment = molt_ir::backend_environment::BackendEnvironment::default();
                    for function in &mut document.ir.functions {
                        let mut input = std::borrow::Cow::Owned(std::mem::take(function));
                        molt_backend::tir::pipeline_cache::preprocess_native_tir_input(
                            &environment,
                            &mut input,
                        );
                        *function = input.into_owned();
                    }
                    Judged::Source(Box::new(document))
                }
                ReplaySubject::Final { path, digest } => {
                    opened = open_final(&path, &sha256(&digest)?)?;
                    if let Some(named) = &opened.library
                        && library.as_ref().map(FinalProgram::digest) != Some(&named.digest)
                    {
                        library = None;
                        library = Some(open_final(named.path.as_ref(), &named.digest)?);
                    }
                    let library = library.as_ref().filter(|_| opened.library.is_some());
                    Judged::Final(FinalBodies::of(&opened, library)?)
                }
            };
            use crate::builtins::module_table::install_document;
            let (declarations, initializers) = match &program {
                Judged::Source(document) => {
                    let functions = &document.ir.functions;
                    let ids = molt_ir::function_table::function_ids_by_symbol(functions);
                    let body = |symbol: &str| ids.get(symbol).copied();
                    let registry = document.module_registry.as_ref();
                    (functions, install_document(body, registry)?)
                }
                Judged::Final(bodies) => {
                    let own = bodies.program();
                    let body = |symbol: &str| bodies.id(symbol);
                    let registry = own.module_registry.as_ref();
                    (&own.declarations, install_document(body, registry)?)
                }
            };
            let mut reads = molt_ir::deterministic_hash::HashSet::default();
            effort.borrow_mut().functions = declarations.iter().filter(|f| !f.is_extern).count();
            // Only a program that runs once has a whole observation to compare
            // with another build's.
            let whole = matches!(program, Judged::Final(_));
            let begin = |phase| {
                enter(phase);
            };
            let mut observe = |stage: ProgramStage,
                               program: ProgramView<'_>,
                               slots: &_,
                               layout: &_| {
                if program.changed_row().is_some_and(|id| !reads.contains(&id)) {
                    // Until a previously read row changes, execution makes the
                    // same selections. Keep the last real observation's read set.
                    return Ok(());
                }
                // A previous failed comparison may belong to a splice the driver
                // discarded. An accepted difference stops the observer immediately.
                difference = None;
                limited = false;
                let out = mark(&mut io::stdout()).map_err(|e| e.to_string())?;
                let err = mark(&mut io::stderr()).map_err(|e| e.to_string())?;
                let mut result = Err("runtime transaction did not execute".to_string());
                let image = Image {
                    program: Program::new(program)?,
                    initializers: &initializers,
                    layout,
                    blocks: (0..layout.len()).map(|_| OnceLock::new()).collect(),
                    slots,
                    cells: Default::default(),
                    methods: Mutex::default(),
                    functions: Mutex::default(),
                    reached: Mutex::default(),
                    fuel: AtomicUsize::new(steps.get() as usize),
                    exhausted: AtomicBool::default(),
                    cache_sites: Default::default(),
                    checks: AtomicUsize::default(),
                    unchecked: AtomicUsize::default(),
                    contradicted: AtomicBool::default(),
                    observed_objects: Mutex::default(),
                    tasks: Default::default(),
                    constructors: Default::default(),
                    class_slots: OnceLock::new(),
                    workers: Arc::default(),
                };
                image.with_workers(|| {
                    RuntimeTestTransaction::with_program_inputs(&inputs, |py| {
                        result = (|| {
                            crate::runtime_state(py)
                                .reference_document
                                .set(Arc::clone(&image.workers))
                                .map_err(|_| "reference transaction already bound")?;
                            let mut host = Invocation::new(py, slots, &image.cells);
                            let returned = image.invoke(&mut host, image.program.entry(), &[])?;
                            dec_ref_bits(py, returned);
                            drop(host);
                            // Reporting consumes the pending exception. Observe its
                            // stored type first, without calling guest formatting.
                            let pending =
                                crate::builtins::exceptions::pending_exception_diagnostic(py)
                                    .map(|(kind, _)| kind);
                            let status = crate::builtins::exceptions::molt_main_exit_status();
                            Ok((status as u8 as i32, pending))
                        })();
                    });
                });
                limited = image.exhausted.load(Ordering::Relaxed);
                effort.borrow_mut().executed(
                    image.program.verify_time(),
                    steps.get() as usize - image.fuel.load(Ordering::Relaxed),
                );
                let retirement = crate::builtins::module_table::check_document_retired()
                    .and_then(|()| image.check_retired());
                if let Err(retirement) = retirement {
                    let failure = image.workers.failure.get();
                    return Err(match failure.or(result.as_ref().err()) {
                        Some(reason) => format!("{reason} (retirement: {retirement})"),
                        None => retirement,
                    });
                }
                reads.clear();
                reads.extend(image.program.into_reads());
                if matches!(
                    stage,
                    ProgramStage::Final
                        | ProgramStage::Module(
                            molt_passes::tir::module_phase::ModuleBoundary::FinalizeDrops
                        )
                ) {
                    reached.extend(image.reached.into_inner());
                }
                checks += image.checks.load(Ordering::Relaxed);
                unchecked += image.unchecked.load(Ordering::Relaxed)
                    + image
                        .observed_objects
                        .lock()
                        .values()
                        .flatten()
                        .map(|claim| {
                            usize::from(claim.release) + usize::from(claim.stable.is_some())
                        })
                        .sum::<usize>();
                if image.contradicted.load(Ordering::Relaxed) && !limited {
                    difference = Some(format!("{stage:?}"));
                }
                if let Some(reason) = image.workers.failure.get() {
                    return Err(reason.clone());
                }
                let (actual_exit, pending) = result?;
                // Include writes from finalizers and the runtime's atexit phase.
                io::stdout().flush().map_err(|e| e.to_string())?;
                io::stderr().flush().map_err(|e| e.to_string())?;
                let guest = compiled.as_ref().map(|(_, n, bytes)| bytes.split_at(*n));
                let mut digest = whole.then(Sha256::new);
                let (first, out_equal) =
                    compare(out, stdout, "stdout", guest.map(|g| g.0), digest.as_mut())?;
                let (second, err_equal) =
                    compare(err, stderr, "stderr", guest.map(|g| g.1), digest.as_mut())?;
                compiled_match = compiled
                    .as_ref()
                    .map(|(status, _, _)| *status == actual_exit && out_equal && err_equal);
                fingerprint = digest.map(|mut hash| {
                    hash.update(actual_exit.to_be_bytes());
                    use std::fmt::Write as _;
                    let mut hex = String::with_capacity(64);
                    for byte in hash.finalize() {
                        write!(hex, "{byte:02x}").expect("writing to a string");
                    }
                    hex
                });
                // Keep the first mismatch in each channel at this boundary.
                // A short stdout prefix often accompanies an exceptional exit.
                let status = (exit != actual_exit).then(|| match pending {
                    Some(kind) => format!("expected exit {exit}, got {actual_exit} with {kind}"),
                    None => format!("expected exit {exit}, got {actual_exit}"),
                });
                let mismatches = [first, second, status];
                if mismatches.iter().any(Option::is_some) {
                    difference = Some(format!("{stage:?}"));
                    return Err(mismatches
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(", "));
                }
                observations += 1;
                Ok(())
            };
            let mut compare = |stage, view: ProgramView<'_>, slots: &_, layout: &[Option<u32>]| {
                let before = enter(ReplayPhase::Execute);
                let outcome = observe(stage, view, slots, layout);
                enter(before);
                outcome
            };
            match program {
                Judged::Source(document) => replay_document(*document, &target, begin, compare),
                Judged::Final(bodies) => {
                    let program = bodies.program();
                    let layout: Vec<_> = (program.module_registry.iter())
                        .flat_map(|registry| &registry.rows)
                        .map(|row| row.static_cells)
                        .collect();
                    let view = ProgramView::of_final(&bodies)?;
                    compare(ProgramStage::Final, view, &program.code_slots, &layout)
                        .map_err(|reason| format!("{:?}: {reason}", ProgramStage::Final))
                }
            }
        })();
        let mut opcodes: Vec<_> = reached.iter().map(|op| format!("{op:?}")).collect();
        opcodes.sort_unstable();
        let report = serde_json::json!({
            "row": row, "limited": limited, "checks": checks, "unchecked": unchecked, "observations": observations, "opcodes": opcodes,
            "difference": difference, "error": verdict.as_ref().err(),
            "compiled_match": compiled_match, "fingerprint": fingerprint,
            "effort": effort.borrow_mut().end(),
        });
        writeln!(stream.get_mut(), "{report}").map_err(|e| e.to_string())?;
        row += 1;
    }
}
