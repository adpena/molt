use std::any::TypeId;
use std::sync::Arc;

use crate::{PyToken, TYPE_ID_NATIVE_HANDLE};

use super::{alloc_object, bits_from_ptr, object_type_id, ptr_from_bits};

mod sealed {
    pub trait Sealed {}
}

struct NativeHandlePayload {
    type_id: TypeId,
    data: *const (),
    drop_fn: unsafe fn(*const ()),
}

pub(crate) struct DetachedNativeHandle(*mut NativeHandlePayload);

/// Safety contract for opaque Rust payloads admitted to `TYPE_ID_NATIVE_HANDLE`.
/// Implementors must not own MoltObject/NaN-boxed reference edges. Such edges must
/// use a traced heap kind instead; the native handle is intentionally GREEN.
///
/// # Safety
///
/// Implementors must contain no direct or indirect Molt-managed reference edges.
/// They must also uphold the `Send + Sync + 'static` bounds for the entire time
/// their type-erased payload is owned by the runtime.
pub(crate) unsafe trait NativeHandleNoMoltEdges:
    sealed::Sealed + Send + Sync + 'static
{
}

impl sealed::Sealed for std::sync::Mutex<crate::builtins::array_mod::ArrayHandle> {}
unsafe impl NativeHandleNoMoltEdges for std::sync::Mutex<crate::builtins::array_mod::ArrayHandle> {}
impl sealed::Sealed for crate::builtins::array_mod::ArrayBufferLease {}
unsafe impl NativeHandleNoMoltEdges for crate::builtins::array_mod::ArrayBufferLease {}
impl sealed::Sealed for crate::concurrency::locks::MoltCondition {}
unsafe impl NativeHandleNoMoltEdges for crate::concurrency::locks::MoltCondition {}
impl sealed::Sealed for crate::concurrency::locks::ConditionWait {}
unsafe impl NativeHandleNoMoltEdges for crate::concurrency::locks::ConditionWait {}
#[cfg(feature = "stdlib_crypto")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_crypto::hashlib::HashHandle> {}
#[cfg(feature = "stdlib_crypto")]
unsafe impl NativeHandleNoMoltEdges for std::sync::Mutex<molt_runtime_crypto::hashlib::HashHandle> {}
#[cfg(feature = "stdlib_crypto")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_crypto::hmac::HmacHandle> {}
#[cfg(feature = "stdlib_crypto")]
unsafe impl NativeHandleNoMoltEdges for std::sync::Mutex<molt_runtime_crypto::hmac::HmacHandle> {}
// Regex patterns are immutable Rust-owned data. Scanners add their existing
// mutex around Rust-owned incremental state; neither payload may retain a Molt
// object, runtime edge or exported buffer lease.
#[cfg(feature = "stdlib_regex")]
impl sealed::Sealed for molt_runtime_regex::regex::PatternHandle {}
#[cfg(feature = "stdlib_regex")]
unsafe impl NativeHandleNoMoltEdges for molt_runtime_regex::regex::PatternHandle {}
#[cfg(feature = "stdlib_regex")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_regex::regex::ScannerHandle> {}
#[cfg(feature = "stdlib_regex")]
unsafe impl NativeHandleNoMoltEdges for std::sync::Mutex<molt_runtime_regex::regex::ScannerHandle> {}
#[cfg(feature = "stdlib_regex")]
impl sealed::Sealed for molt_runtime_regex::regex::MatchResult {}
#[cfg(feature = "stdlib_regex")]
unsafe impl NativeHandleNoMoltEdges for molt_runtime_regex::regex::MatchResult {}

#[cfg(not(target_arch = "wasm32"))]
impl sealed::Sealed for crate::concurrency::isolates::MoltThreadHandle {}
#[cfg(not(target_arch = "wasm32"))]
unsafe impl NativeHandleNoMoltEdges for crate::concurrency::isolates::MoltThreadHandle {}

#[cfg(feature = "stdlib_compression")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::zlib::CompressorHandle> {}
#[cfg(feature = "stdlib_compression")]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::zlib::CompressorHandle>
{
}

#[cfg(feature = "stdlib_compression")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::zlib::DecompressorHandle> {}
#[cfg(feature = "stdlib_compression")]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::zlib::DecompressorHandle>
{
}

#[cfg(feature = "stdlib_compression")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::bz2::Bz2CompressorHandle> {}
#[cfg(feature = "stdlib_compression")]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::bz2::Bz2CompressorHandle>
{
}

#[cfg(feature = "stdlib_compression")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::bz2::Bz2DecompressorHandle> {}
#[cfg(feature = "stdlib_compression")]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::bz2::Bz2DecompressorHandle>
{
}

#[cfg(feature = "stdlib_compression")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::bz2::Bz2FileHandle> {}
#[cfg(feature = "stdlib_compression")]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::bz2::Bz2FileHandle>
{
}

#[cfg(all(feature = "stdlib_compression", not(target_arch = "wasm32")))]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::lzma::LzmaCompressorHandle> {}
#[cfg(all(feature = "stdlib_compression", not(target_arch = "wasm32")))]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::lzma::LzmaCompressorHandle>
{
}

#[cfg(all(feature = "stdlib_compression", not(target_arch = "wasm32")))]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::lzma::LzmaDecompressorHandle> {}
#[cfg(all(feature = "stdlib_compression", not(target_arch = "wasm32")))]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::lzma::LzmaDecompressorHandle>
{
}

#[cfg(all(feature = "stdlib_compression", not(target_arch = "wasm32")))]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::lzma::LzmaFileHandle> {}
#[cfg(all(feature = "stdlib_compression", not(target_arch = "wasm32")))]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::lzma::LzmaFileHandle>
{
}

#[cfg(feature = "stdlib_compression")]
impl sealed::Sealed for std::sync::Mutex<molt_runtime_compression::gzip::GzipFileHandle> {}
#[cfg(feature = "stdlib_compression")]
unsafe impl NativeHandleNoMoltEdges
    for std::sync::Mutex<molt_runtime_compression::gzip::GzipFileHandle>
{
}

unsafe fn drop_arc_payload<T: Send + Sync + 'static>(data: *const ()) {
    unsafe {
        drop(Arc::<T>::from_raw(data.cast::<T>()));
    }
}

pub(crate) fn native_handle_new<T: NativeHandleNoMoltEdges>(
    _py: &PyToken<'_>,
    handle: Arc<T>,
) -> u64 {
    let total =
        std::mem::size_of::<crate::MoltHeader>() + std::mem::size_of::<*mut NativeHandlePayload>();
    let ptr = alloc_object(_py, total, TYPE_ID_NATIVE_HANDLE);
    if ptr.is_null() {
        return 0;
    }
    let payload = Box::new(NativeHandlePayload {
        type_id: TypeId::of::<T>(),
        data: Arc::into_raw(handle).cast::<()>(),
        drop_fn: drop_arc_payload::<T>,
    });
    unsafe {
        *(ptr as *mut *mut NativeHandlePayload) = Box::into_raw(payload);
    }
    bits_from_ptr(ptr)
}

pub(crate) fn native_handle_arc<T: NativeHandleNoMoltEdges>(bits: u64) -> Option<Arc<T>> {
    let ptr = ptr_from_bits(bits);
    if ptr.is_null() {
        return None;
    }
    unsafe {
        if object_type_id(ptr) != TYPE_ID_NATIVE_HANDLE {
            return None;
        }
        let payload_ptr = *(ptr as *mut *mut NativeHandlePayload);
        if payload_ptr.is_null() {
            return None;
        }
        let payload = &*payload_ptr;
        if payload.type_id != TypeId::of::<T>() {
            return None;
        }
        let arc = Arc::from_raw(payload.data.cast::<T>());
        let cloned = Arc::clone(&arc);
        let _ = Arc::into_raw(arc);
        Some(cloned)
    }
}

pub(crate) fn native_handle_detach(ptr: *mut u8) -> DetachedNativeHandle {
    let payload = unsafe { (ptr as *mut *mut NativeHandlePayload).replace(std::ptr::null_mut()) };
    DetachedNativeHandle(payload)
}

pub(crate) fn native_handle_release(detached: DetachedNativeHandle) {
    unsafe {
        let payload_ptr = detached.0;
        if payload_ptr.is_null() {
            return;
        }
        let payload = Box::from_raw(payload_ptr);
        (payload.drop_fn)(payload.data);
    }
}

/// Typed satellite projection of the existing Arc payload authority. The
/// declaring root crate still supplies the sealed green-edge admission.
/// Each bridge declares its complete Arc payload type, including any mutex.
#[cfg(any(
    feature = "stdlib_compression",
    feature = "stdlib_crypto",
    feature = "stdlib_regex"
))]
macro_rules! native_handle_bridge {
    ($new:ident => $new_symbol:tt, $clone:ident => $clone_symbol:tt, $payload:ty) => {
        /// Consumes one Arc<Payload> raw reference on every outcome.
        #[unsafe(export_name = molt_codegen_abi::attached_symbol!($new_symbol))]
        pub unsafe extern "C" fn $new(context: u64, pointer: *const std::ffi::c_void) -> u64 {
            let py = unsafe { $crate::PyToken::from_attached_context(context) };
            let payload = unsafe { std::sync::Arc::<$payload>::from_raw(pointer.cast()) };
            let bits = $crate::object::native_handle::native_handle_new(py, payload);
            if bits == 0 {
                $crate::MoltObject::none().bits()
            } else {
                bits
            }
        }

        /// Returns one owned Arc raw reference, or null on typed mismatch.
        #[unsafe(export_name = molt_codegen_abi::attached_symbol!($clone_symbol))]
        pub unsafe extern "C" fn $clone(context: u64, bits: u64) -> *const std::ffi::c_void {
            let _py = unsafe { $crate::PyToken::from_attached_context(context) };
            $crate::object::native_handle::native_handle_arc::<$payload>(bits)
                .map(|payload| std::sync::Arc::into_raw(payload).cast())
                .unwrap_or(std::ptr::null())
        }
    };
}
#[cfg(any(
    feature = "stdlib_compression",
    feature = "stdlib_crypto",
    feature = "stdlib_regex"
))]
pub(crate) use native_handle_bridge;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::{dec_ref_bits, inc_ref_bits};

    use super::{NativeHandleNoMoltEdges, native_handle_arc, native_handle_new};

    struct DropCounter {
        drops: Arc<AtomicUsize>,
    }

    impl super::sealed::Sealed for DropCounter {}
    unsafe impl NativeHandleNoMoltEdges for DropCounter {}

    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct OrderedDrop {
        id: usize,
        trace: Arc<Mutex<Vec<usize>>>,
    }

    impl super::sealed::Sealed for OrderedDrop {}
    unsafe impl NativeHandleNoMoltEdges for OrderedDrop {}

    impl Drop for OrderedDrop {
        fn drop(&mut self) {
            self.trace.lock().unwrap().push(self.id);
        }
    }

    #[test]
    fn detached_aggregate_release_preserves_scalar_order_and_native_precedence() {
        use crate::object::heap_lifecycle::{
            DetachedEdgeSink, clear_cycle_edges_with_sink, detach_terminal_owned_edges,
            terminal_detach_capacity,
        };

        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(py, {
            unsafe {
                let trace = Arc::new(Mutex::new(Vec::new()));
                let values: Vec<_> = (0..8)
                    .map(|id| {
                        let bits = native_handle_new(
                            py,
                            Arc::new(OrderedDrop {
                                id,
                                trace: Arc::clone(&trace),
                            }),
                        );
                        assert_ne!(bits, 0);
                        bits
                    })
                    .collect();
                let dict = crate::alloc_dict_with_pairs(
                    py,
                    &[crate::MoltObject::from_int(0).bits(), values[2]],
                );
                let set = crate::object::builders::alloc_set_with_entries(py, &[values[4]]);
                let frozen = crate::object::builders::alloc_set_like_with_entries(
                    py,
                    &[values[6]],
                    crate::TYPE_ID_FROZENSET,
                );
                assert!(!dict.is_null() && !set.is_null() && !frozen.is_null());
                assert!(!crate::exception_pending(py));
                for index in [2, 4, 6] {
                    dec_ref_bits(py, values[index]);
                }
                let native = crate::obj_from_bits(values[0]).as_ptr().unwrap();
                let (edges, resources) = [dict, set, frozen, native]
                    .into_iter()
                    .map(|ptr| terminal_detach_capacity(py, ptr))
                    .fold(
                        (4, 0),
                        |(edges, resources), (next_edges, next_resources)| {
                            (edges + next_edges, resources + next_resources)
                        },
                    );
                let mut sink = DetachedEdgeSink::terminal_with_capacities(edges, resources);
                sink.detach_if_heap(values[1]);
                clear_cycle_edges_with_sink(py, dict, &mut sink);
                sink.detach_if_heap(values[3]);
                clear_cycle_edges_with_sink(py, set, &mut sink);
                sink.detach_if_heap(values[5]);
                detach_terminal_owned_edges(py, frozen, &mut sink);
                sink.detach_if_heap(values[7]);
                // Native resources already precede all managed edges, even
                // when detached last. Aggregate payloads must stay interleaved.
                clear_cycle_edges_with_sink(py, native, &mut sink);
                assert!(trace.lock().unwrap().is_empty());
                sink.release_all(py);
                assert_eq!(*trace.lock().unwrap(), [0, 1, 2, 3, 4, 5, 6, 7]);
                for ptr in [dict, set, frozen, native] {
                    dec_ref_bits(py, crate::MoltObject::from_ptr(ptr).bits());
                }
                assert_eq!(*trace.lock().unwrap(), [0, 1, 2, 3, 4, 5, 6, 7]);
                assert!(!crate::exception_pending(py));
            }
        });
    }

    #[test]
    fn native_handle_participates_in_object_refcounting() {
        let _guard = crate::test_support::RuntimeTestTransaction::new();
        crate::with_gil_entry_nopanic!(_py, {
            let drops = Arc::new(AtomicUsize::new(0));
            let bits = native_handle_new(
                _py,
                Arc::new(DropCounter {
                    drops: Arc::clone(&drops),
                }),
            );
            assert_ne!(bits, 0);

            inc_ref_bits(_py, bits);
            let cloned = native_handle_arc::<DropCounter>(bits).expect("native handle clone");
            drop(cloned);
            dec_ref_bits(_py, bits);
            assert_eq!(drops.load(Ordering::Relaxed), 0);

            dec_ref_bits(_py, bits);
            assert_eq!(drops.load(Ordering::Relaxed), 1);
        });
    }
}
