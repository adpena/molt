use crate::abi_types::{CThreadWaitMode, CTssKey, CTssState, Py_tss_t};
use parking_lot::{Condvar, Mutex};
use std::ffi::c_void;
use std::os::raw::c_int;
use std::ptr;
use std::sync::atomic::{AtomicU8, Ordering};

struct AbiLock {
    held: Mutex<bool>,
    available: Condvar,
}

#[unsafe(no_mangle)]
pub extern "C" fn PyThread_allocate_lock() -> *mut c_void {
    Box::into_raw(Box::new(AbiLock {
        held: Mutex::new(false),
        available: Condvar::new(),
    }))
    .cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_free_lock(lock: *mut c_void) {
    if !lock.is_null() {
        drop(unsafe { Box::from_raw(lock.cast::<AbiLock>()) });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_acquire_lock(
    lock: *mut c_void,
    waitflag: CThreadWaitMode,
) -> c_int {
    if lock.is_null() {
        return 0;
    }
    let lock = unsafe { &*lock.cast::<AbiLock>() };
    let mut held = lock.held.lock();
    if !*held {
        *held = true;
        return 1;
    }
    if !waitflag.waits() {
        return 0;
    }
    // The owner may need the GIL before it can publish the unlock.
    drop(held);
    crate::api::object::without_attached_gil(|| {
        let mut held = lock.held.lock();
        while *held {
            lock.available.wait(&mut held);
        }
        *held = true;
    });
    1
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_release_lock(lock: *mut c_void) {
    if lock.is_null() {
        return;
    }
    let lock = unsafe { &*lock.cast::<AbiLock>() };
    *lock.held.lock() = false;
    lock.available.notify_one();
}

#[unsafe(no_mangle)]
pub extern "C" fn PyThread_tss_alloc() -> *mut Py_tss_t {
    unsafe { crate::api::memory::PyMem_Calloc(1, std::mem::size_of::<Py_tss_t>()).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_tss_free(key: *mut Py_tss_t) {
    if !key.is_null() {
        unsafe { PyThread_tss_delete(key) };
        unsafe { crate::api::memory::PyMem_Free(key.cast()) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_tss_create(key: *mut Py_tss_t) -> c_int {
    let Some(key) = (unsafe { key.as_mut() }) else {
        return -1;
    };
    if !key._is_initialized.is_initialized() {
        let Some(native_key) = (unsafe { platform_tss::create() }) else {
            return -1;
        };
        key._key = native_key;
        key._is_initialized = CTssState::INITIALIZED;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_tss_delete(key: *mut Py_tss_t) {
    if let Some(key) = unsafe { key.as_mut() }
        && key._is_initialized.is_initialized()
    {
        unsafe { platform_tss::delete(key._key) };
        key._is_initialized = CTssState::UNINITIALIZED;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_tss_is_created(key: *mut Py_tss_t) -> c_int {
    c_int::from(unsafe { key.as_ref() }.is_some_and(|key| key._is_initialized.is_initialized()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_tss_set(key: *mut Py_tss_t, value: *mut c_void) -> c_int {
    unsafe { initialized_key(key) }.map_or(-1, |key| unsafe { platform_tss::set(key, value) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn PyThread_tss_get(key: *mut Py_tss_t) -> *mut c_void {
    unsafe { initialized_key(key) }.map_or(ptr::null_mut(), |key| unsafe { platform_tss::get(key) })
}

unsafe fn initialized_key(key: *mut Py_tss_t) -> Option<CTssKey> {
    let key = unsafe { key.as_ref() }?;
    key._is_initialized.is_initialized().then_some(key._key)
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
mod platform_tss {
    use super::*;

    pub(super) unsafe fn create() -> Option<CTssKey> {
        let mut key = std::mem::MaybeUninit::uninit();
        let status = unsafe { libc::pthread_key_create(key.as_mut_ptr(), None) };
        (status == 0).then(|| CTssKey(unsafe { key.assume_init() }))
    }

    pub(super) unsafe fn delete(key: CTssKey) {
        unsafe { libc::pthread_key_delete(key.0) };
    }

    pub(super) unsafe fn set(key: CTssKey, value: *mut c_void) -> c_int {
        if unsafe { libc::pthread_setspecific(key.0, value) } == 0 {
            0
        } else {
            -1
        }
    }

    pub(super) unsafe fn get(key: CTssKey) -> *mut c_void {
        unsafe { libc::pthread_getspecific(key.0) }
    }
}

#[cfg(windows)]
mod platform_tss {
    use super::*;
    use crate::abi_types::TssPlatformKey;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn TlsAlloc() -> TssPlatformKey;
        fn TlsFree(index: TssPlatformKey) -> c_int;
        fn TlsSetValue(index: TssPlatformKey, value: *mut c_void) -> c_int;
        fn TlsGetValue(index: TssPlatformKey) -> *mut c_void;
        fn GetLastError() -> TssPlatformKey;
        fn SetLastError(code: TssPlatformKey);
    }

    pub(super) unsafe fn create() -> Option<CTssKey> {
        let key = unsafe { TlsAlloc() };
        (key != TssPlatformKey::MAX).then_some(CTssKey(key))
    }

    pub(super) unsafe fn delete(key: CTssKey) {
        unsafe { TlsFree(key.0) };
    }

    pub(super) unsafe fn set(key: CTssKey, value: *mut c_void) -> c_int {
        if unsafe { TlsSetValue(key.0, value) } != 0 {
            0
        } else {
            -1
        }
    }

    pub(super) unsafe fn get(key: CTssKey) -> *mut c_void {
        unsafe {
            let prior = GetLastError();
            let value = TlsGetValue(key.0);
            if !value.is_null() || GetLastError() == 0 {
                SetLastError(prior);
            }
            value
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod platform_tss {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT_TSS_KEY: AtomicU32 = AtomicU32::new(1);
    thread_local! {
        static TSS_VALUES: RefCell<HashMap<CTssKey, *mut c_void>> = RefCell::new(HashMap::new());
    }

    pub(super) unsafe fn create() -> Option<CTssKey> {
        NEXT_TSS_KEY
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(1)
            })
            .ok()
            .map(CTssKey)
    }

    pub(super) unsafe fn delete(key: CTssKey) {
        TSS_VALUES.with(|values| values.borrow_mut().remove(&key));
    }

    pub(super) unsafe fn set(key: CTssKey, value: *mut c_void) -> c_int {
        if value.is_null() {
            unsafe { delete(key) };
        } else {
            TSS_VALUES.with(|values| values.borrow_mut().insert(key, value));
        }
        0
    }

    pub(super) unsafe fn get(key: CTssKey) -> *mut c_void {
        TSS_VALUES.with(|values| {
            values
                .borrow()
                .get(&key)
                .copied()
                .unwrap_or(ptr::null_mut())
        })
    }
}

/// CPython's `_PyOnceFlag` states. A C caller tests `ONCE_DONE` itself.
const ONCE_NEW: u8 = 0;
const ONCE_RUNNING: u8 = 1;
const ONCE_DONE: u8 = 4;

/// Threads that wait for a running once function. One wait point serves every
/// flag: a flag is one byte in the module's data and has no room for its own.
static ONCE_FINISHED: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());

/// Run `function` until it succeeds once. A thread that waits for another one
/// detaches first, because that one can need the runtime lock to finish.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn _PyOnceFlag_CallOnceSlow(
    flag: *mut u8,
    function: unsafe extern "C" fn(*mut c_void) -> c_int,
    argument: *mut c_void,
) -> c_int {
    let state = unsafe { AtomicU8::from_ptr(flag) };
    loop {
        match state.compare_exchange(ONCE_NEW, ONCE_RUNNING, Ordering::Acquire, Ordering::Acquire) {
            Ok(_) => {
                let result = unsafe { function(argument) };
                let next = if result == 0 { ONCE_DONE } else { ONCE_NEW };
                let waiters = ONCE_FINISHED.0.lock();
                state.store(next, Ordering::Release);
                drop(waiters);
                ONCE_FINISHED.1.notify_all();
                return result;
            }
            Err(ONCE_DONE) => return 0,
            Err(_) => unsafe {
                let thread = crate::api::object::PyEval_SaveThread();
                let mut waiters = ONCE_FINISHED.0.lock();
                while state.load(Ordering::Acquire) == ONCE_RUNNING {
                    ONCE_FINISHED.1.wait(&mut waiters);
                }
                drop(waiters);
                crate::api::object::PyEval_RestoreThread(thread);
            },
        }
    }
}
