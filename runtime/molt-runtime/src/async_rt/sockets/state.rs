// Socket state, registry, timeout, refcount, and runtime-custody authority.
// Owns socket handles, fd maps, WASM socket metadata, and RuntimeState integration.

#[cfg(all(molt_has_net_io, not(unix)))]
use super::ancillary::AncillaryItem;
#[cfg(molt_has_net_io)]
use super::raw::NativeSocketDescriptor;
use super::*;
use crate::runtime_flags::{self, RuntimeFlag};
#[cfg(molt_has_net_io)]
use socket2::Socket;
#[cfg(molt_net)]
use std::collections::HashMap;
#[cfg(all(molt_has_net_io, not(unix)))]
use std::collections::VecDeque;
#[cfg(all(molt_has_net_io, unix))]
use std::os::unix::io::{AsRawFd, RawFd};
#[cfg(all(molt_has_net_io, windows))]
use std::os::windows::io::{AsRawSocket, RawSocket};
#[cfg(molt_net)]
use std::sync::Mutex;
#[cfg(molt_has_net_io)]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
#[cfg(molt_net)]
use std::time::Duration;

#[cfg(molt_has_net_io)]
pub(super) enum MoltSocketKind {
    Closed,
    Pending(Socket),
    TcpStream(mio::net::TcpStream),
    TcpListener(mio::net::TcpListener),
    UdpSocket(mio::net::UdpSocket),
    #[cfg(unix)]
    UnixStream(mio::net::UnixStream),
    #[cfg(unix)]
    UnixListener(mio::net::UnixListener),
    #[cfg(unix)]
    UnixDatagram(mio::net::UnixDatagram),
}

#[cfg(molt_has_net_io)]
pub(crate) struct MoltSocketInner {
    pub(super) kind: MoltSocketKind,
    pub(super) family: i32,
    pub(super) connect_pending: bool,
}

#[cfg(molt_has_net_io)]
pub(super) struct MoltSocket {
    pub(super) inner: Mutex<MoltSocketInner>,
    pub(super) timeout: Mutex<Option<Duration>>,
    pub(super) closed: AtomicBool,
    // Only socket handles and file views keep the descriptor open. Poller
    // references pin the allocation, but must not postpone deregistration.
    pub(super) owners: AtomicUsize,
    pub(super) refs: AtomicUsize,
}

#[cfg(molt_net)]
pub(crate) struct SocketRuntimeState {
    #[cfg(molt_has_net_io)]
    descriptor_map: Mutex<HashMap<NativeSocketDescriptor, PtrSlot>>,
    #[cfg(target_arch = "wasm32")]
    wasm_meta: Mutex<HashMap<i64, WasmSocketMeta>>,
    #[cfg(all(molt_has_net_io, not(unix)))]
    peer_map: Mutex<HashMap<NativeSocketDescriptor, NativeSocketDescriptor>>,
    #[cfg(all(molt_has_net_io, not(unix)))]
    ancillary_queue_map: Mutex<HashMap<NativeSocketDescriptor, VecDeque<PendingAncillaryChunk>>>,
}

#[cfg(all(molt_has_net_io, not(unix)))]
#[derive(Clone)]
struct PendingAncillaryChunk {
    remaining: usize,
    items: Vec<AncillaryItem>,
}

#[cfg(molt_net)]
impl SocketRuntimeState {
    pub(crate) fn new() -> Self {
        Self {
            #[cfg(molt_has_net_io)]
            descriptor_map: Mutex::new(HashMap::new()),
            #[cfg(target_arch = "wasm32")]
            wasm_meta: Mutex::new(HashMap::new()),
            #[cfg(all(molt_has_net_io, not(unix)))]
            peer_map: Mutex::new(HashMap::new()),
            #[cfg(all(molt_has_net_io, not(unix)))]
            ancillary_queue_map: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn clear(&self) {
        #[cfg(molt_has_net_io)]
        self.descriptor_map.lock().unwrap().clear();
        #[cfg(target_arch = "wasm32")]
        self.wasm_meta.lock().unwrap().clear();
        #[cfg(all(molt_has_net_io, not(unix)))]
        {
            self.peer_map.lock().unwrap().clear();
            self.ancillary_queue_map.lock().unwrap().clear();
        }
    }

    #[cfg(molt_has_net_io)]
    fn register_descriptor(&self, descriptor: NativeSocketDescriptor, socket_ptr: *mut u8) {
        self.descriptor_map
            .lock()
            .unwrap()
            .insert(descriptor, PtrSlot(socket_ptr));
    }

    #[cfg(molt_has_net_io)]
    fn unregister_descriptor(&self, descriptor: NativeSocketDescriptor, socket_ptr: *mut u8) {
        let mut descriptors = self.descriptor_map.lock().unwrap();
        if let std::collections::hash_map::Entry::Occupied(entry) = descriptors.entry(descriptor)
            && entry.get().0 == socket_ptr
        {
            entry.remove();
        }
    }

    #[cfg(molt_has_net_io)]
    fn ptr_from_descriptor(&self, descriptor: NativeSocketDescriptor) -> Option<*mut u8> {
        self.descriptor_map
            .lock()
            .unwrap()
            .get(&descriptor)
            .map(|slot| slot.0)
    }

    #[cfg(target_arch = "wasm32")]
    fn wasm_meta_insert(&self, handle: i64, meta: WasmSocketMeta) {
        self.wasm_meta.lock().unwrap().insert(handle, meta);
    }

    #[cfg(target_arch = "wasm32")]
    fn wasm_meta_remove(&self, handle: i64) {
        self.wasm_meta.lock().unwrap().remove(&handle);
    }

    #[cfg(target_arch = "wasm32")]
    fn with_wasm_meta_mut<R, F>(&self, handle: i64, f: F) -> Result<R, WasmSocketStateError>
    where
        F: FnOnce(&mut WasmSocketMeta) -> R,
    {
        let mut guard = self.wasm_meta.lock().unwrap();
        let Some(meta) = guard.get_mut(&handle) else {
            return Err(WasmSocketStateError::Closed);
        };
        Ok(f(meta))
    }

    #[cfg(target_arch = "wasm32")]
    fn wasm_meta_clone(&self, handle: i64) -> Option<WasmSocketMeta> {
        self.wasm_meta.lock().unwrap().get(&handle).cloned()
    }

    #[cfg(all(test, molt_has_net_io))]
    fn descriptor_map_len(&self) -> usize {
        self.descriptor_map.lock().unwrap().len()
    }

    #[cfg(all(molt_has_net_io, not(unix)))]
    fn register_peer_pair(&self, left: NativeSocketDescriptor, right: NativeSocketDescriptor) {
        let mut map = self.peer_map.lock().unwrap();
        map.insert(left, right);
        map.insert(right, left);
    }

    #[cfg(all(molt_has_net_io, not(unix)))]
    fn unregister_peer_state(&self, fd: NativeSocketDescriptor) {
        {
            let mut map = self.peer_map.lock().unwrap();
            let peer = map.remove(&fd);
            if let Some(peer_fd) = peer {
                map.remove(&peer_fd);
            }
        }
        self.ancillary_queue_map.lock().unwrap().remove(&fd);
    }

    #[cfg(all(molt_has_net_io, not(unix)))]
    fn peer_available(&self, fd: NativeSocketDescriptor) -> bool {
        self.peer_map.lock().unwrap().contains_key(&fd)
    }

    #[cfg(all(molt_has_net_io, not(unix)))]
    fn peer_for_fd(&self, fd: NativeSocketDescriptor) -> Option<NativeSocketDescriptor> {
        self.peer_map.lock().unwrap().get(&fd).copied()
    }

    #[cfg(all(molt_has_net_io, not(unix)))]
    fn push_ancillary(&self, fd: NativeSocketDescriptor, chunk: PendingAncillaryChunk) {
        self.ancillary_queue_map
            .lock()
            .unwrap()
            .entry(fd)
            .or_default()
            .push_back(chunk);
    }

    #[cfg(all(molt_has_net_io, not(unix)))]
    fn take_stream_ancillary(
        &self,
        fd: NativeSocketDescriptor,
        data_len: usize,
        peek: bool,
    ) -> Vec<AncillaryItem> {
        let mut map = self.ancillary_queue_map.lock().unwrap();
        let Some(queue) = map.get_mut(&fd) else {
            return Vec::new();
        };
        let mut remaining = data_len;
        let mut out: Vec<AncillaryItem> = Vec::new();
        for chunk in queue.iter_mut() {
            if remaining == 0 {
                break;
            }
            if chunk.remaining == 0 {
                continue;
            }
            let take = remaining.min(chunk.remaining);
            if take == 0 {
                continue;
            }
            if !chunk.items.is_empty() {
                if peek {
                    out.extend(chunk.items.iter().cloned());
                } else {
                    out.extend(std::mem::take(&mut chunk.items));
                }
            }
            if !peek {
                chunk.remaining -= take;
            }
            remaining -= take;
        }
        if !peek {
            while queue
                .front()
                .map(|chunk| chunk.remaining == 0)
                .unwrap_or(false)
            {
                queue.pop_front();
            }
        }
        out
    }
}

#[cfg(molt_net)]
pub(super) fn socket_runtime_state_for_gil() -> Option<&'static SocketRuntimeState> {
    crate::state::runtime_state::runtime_state_for_gil().map(|state| &state.socket_state)
}

#[cfg(molt_net)]
pub(crate) fn socket_runtime_state_clear(state: &crate::state::runtime_state::RuntimeState) {
    state.socket_state.clear();
}

#[cfg(molt_has_net_io)]
pub(super) fn trace_socket_recv() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_SOCKET_RECV)
}

#[cfg(molt_has_net_io)]
pub(super) fn trace_socket_send() -> bool {
    runtime_flags::enabled(RuntimeFlag::MOLT_TRACE_SOCKET_SEND)
}

#[cfg(molt_has_net_io)]
pub(super) fn socket_debug_fd(socket_ptr: *mut u8) -> Option<i64> {
    with_socket_mut(socket_ptr, |inner| {
        inner
            .native_descriptor()
            .map(|descriptor| descriptor as i64)
            .ok_or_else(|| std::io::Error::new(ErrorKind::NotConnected, "socket closed"))
    })
    .ok()
}

#[cfg(molt_has_net_io)]
fn socket_register_descriptor(socket_ptr: *mut u8) {
    if socket_ptr.is_null() {
        return;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    let guard = socket.inner.lock().unwrap();
    let descriptor = guard.native_descriptor();
    drop(guard);
    if let Some(descriptor) = descriptor {
        socket_runtime_state_for_gil()
            .expect("socket descriptor registration requires an active RuntimeState")
            .register_descriptor(descriptor, socket_ptr);
    }
}

#[cfg(molt_has_net_io)]
fn socket_unregister_descriptor(socket_ptr: *mut u8) {
    if socket_ptr.is_null() {
        return;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    let guard = socket.inner.lock().unwrap();
    let descriptor = guard.native_descriptor();
    drop(guard);
    if let Some(descriptor) = descriptor {
        if let Some(state) = socket_runtime_state_for_gil() {
            state.unregister_descriptor(descriptor, socket_ptr);
        }
        #[cfg(not(unix))]
        socket_unregister_peer_state(descriptor);
    }
}

#[cfg(molt_has_net_io)]
fn socket_ptr_from_descriptor(descriptor: NativeSocketDescriptor) -> Option<*mut u8> {
    socket_runtime_state_for_gil().and_then(|state| state.ptr_from_descriptor(descriptor))
}

#[cfg(molt_has_net_io)]
pub(crate) fn socket_ptr_from_bits_or_fd(socket_bits: u64) -> *mut u8 {
    if let Some(fd) = to_i64(obj_from_bits(socket_bits)).or({
        if socket_bits <= i64::MAX as u64 {
            Some(socket_bits as i64)
        } else {
            None
        }
    }) {
        if fd < 0 {
            return std::ptr::null_mut();
        }
        #[cfg(unix)]
        {
            let descriptor = NativeSocketDescriptor::try_from(fd).ok();
            return descriptor
                .and_then(socket_ptr_from_descriptor)
                .unwrap_or(std::ptr::null_mut());
        }
        #[cfg(all(windows, molt_has_net_io))]
        {
            let descriptor = NativeSocketDescriptor::try_from(fd).ok();
            return descriptor
                .and_then(socket_ptr_from_descriptor)
                .unwrap_or(std::ptr::null_mut());
        }
    }
    let ptr = ptr_from_bits(socket_bits);
    if !ptr.is_null() {
        return ptr;
    }
    std::ptr::null_mut()
}

#[cfg(molt_has_net_io)]
impl MoltSocket {
    pub(super) fn new(
        kind: MoltSocketKind,
        family: i32,
        connect_pending: bool,
        timeout: Option<Duration>,
    ) -> Self {
        Self {
            inner: Mutex::new(MoltSocketInner {
                kind,
                family,
                connect_pending,
            }),
            timeout: Mutex::new(timeout),
            closed: AtomicBool::new(false),
            owners: AtomicUsize::new(1),
            refs: AtomicUsize::new(1),
        }
    }
}

#[cfg(molt_has_net_io)]
pub(super) fn socket_alloc(
    kind: MoltSocketKind,
    family: i32,
    timeout: Option<Duration>,
    connect_pending: bool,
) -> *mut u8 {
    let socket = Box::new(MoltSocket::new(kind, family, connect_pending, timeout));
    let socket_ptr = Box::into_raw(socket) as *mut u8;
    socket_register_descriptor(socket_ptr);
    socket_ptr
}

#[cfg(molt_has_net_io)]
impl MoltSocketInner {
    fn native_descriptor(&self) -> Option<NativeSocketDescriptor> {
        #[cfg(unix)]
        {
            self.raw_fd()
        }
        #[cfg(windows)]
        {
            self.raw_socket()
        }
    }

    pub(crate) fn source_mut(&mut self) -> Option<&mut dyn mio::event::Source> {
        match &mut self.kind {
            MoltSocketKind::Closed => None,
            MoltSocketKind::TcpStream(stream) => Some(stream),
            MoltSocketKind::TcpListener(listener) => Some(listener),
            MoltSocketKind::UdpSocket(sock) => Some(sock),
            #[cfg(all(unix, molt_has_net_io))]
            MoltSocketKind::UnixStream(stream) => Some(stream),
            #[cfg(all(unix, molt_has_net_io))]
            MoltSocketKind::UnixListener(listener) => Some(listener),
            #[cfg(all(unix, molt_has_net_io))]
            MoltSocketKind::UnixDatagram(sock) => Some(sock),
            MoltSocketKind::Pending(_) => None,
        }
    }

    #[cfg(windows)]
    fn is_stream(&self) -> bool {
        match self.kind {
            MoltSocketKind::TcpStream(_)
            | MoltSocketKind::Pending(_)
            | MoltSocketKind::TcpListener(_) => true,
            #[cfg(all(unix, molt_has_net_io))]
            MoltSocketKind::UnixStream(_) | MoltSocketKind::UnixListener(_) => true,
            _ => false,
        }
    }

    #[cfg(all(unix, molt_has_net_io))]
    pub(crate) fn raw_fd(&self) -> Option<RawFd> {
        let fd = match &self.kind {
            MoltSocketKind::Pending(sock) => sock.as_raw_fd(),
            MoltSocketKind::TcpStream(sock) => sock.as_raw_fd(),
            MoltSocketKind::TcpListener(sock) => sock.as_raw_fd(),
            MoltSocketKind::UdpSocket(sock) => sock.as_raw_fd(),
            MoltSocketKind::UnixStream(sock) => sock.as_raw_fd(),
            MoltSocketKind::UnixListener(sock) => sock.as_raw_fd(),
            MoltSocketKind::UnixDatagram(sock) => sock.as_raw_fd(),
            MoltSocketKind::Closed => return None,
        };
        Some(fd)
    }

    #[cfg(all(windows, molt_has_net_io))]
    pub(crate) fn raw_socket(&self) -> Option<RawSocket> {
        let sock = match &self.kind {
            MoltSocketKind::Pending(sock) => sock.as_raw_socket(),
            MoltSocketKind::TcpStream(sock) => sock.as_raw_socket(),
            MoltSocketKind::TcpListener(sock) => sock.as_raw_socket(),
            MoltSocketKind::UdpSocket(sock) => sock.as_raw_socket(),
            MoltSocketKind::Closed => return None,
        };
        Some(sock)
    }
}

#[cfg(molt_has_net_io)]
pub(crate) fn with_socket_mut<R, F>(socket_ptr: *mut u8, f: F) -> Result<R, std::io::Error>
where
    F: FnOnce(&mut MoltSocketInner) -> Result<R, std::io::Error>,
{
    if socket_ptr.is_null() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "invalid socket",
        ));
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    if socket.closed.load(AtomicOrdering::Acquire) {
        return Err(std::io::Error::new(
            ErrorKind::NotConnected,
            "socket is closed",
        ));
    }
    let mut guard = socket.inner.lock().unwrap();
    f(&mut guard)
}

#[cfg(molt_has_net_io)]
pub(crate) fn socket_timeout(socket_ptr: *mut u8) -> Option<Duration> {
    if socket_ptr.is_null() {
        return None;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    let guard = socket.timeout.lock().unwrap();
    *guard
}

#[cfg(molt_has_net_io)]
pub(super) fn socket_set_timeout(socket_ptr: *mut u8, timeout: Option<Duration>) {
    if socket_ptr.is_null() {
        return;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    let mut guard = socket.timeout.lock().unwrap();
    *guard = timeout;
}

#[cfg(target_arch = "wasm32")]
#[derive(Clone)]
pub(crate) struct WasmSocketMeta {
    pub(super) family: i32,
    pub(super) sock_type: i32,
    pub(super) proto: i32,
    timeout: Option<Duration>,
    pub(super) connect_pending: bool,
}

#[cfg(target_arch = "wasm32")]
impl WasmSocketMeta {
    pub(crate) fn new(family: i32, sock_type: i32, proto: i32, timeout: Option<Duration>) -> Self {
        Self {
            family,
            sock_type,
            proto,
            timeout,
            connect_pending: false,
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn wasm_socket_meta_insert(handle: i64, meta: WasmSocketMeta) {
    socket_runtime_state_for_gil()
        .expect("wasm socket metadata registration requires an active RuntimeState")
        .wasm_meta_insert(handle, meta);
}

#[cfg(target_arch = "wasm32")]
pub(super) fn wasm_socket_meta_clone(handle: i64) -> Option<WasmSocketMeta> {
    socket_runtime_state_for_gil().and_then(|state| state.wasm_meta_clone(handle))
}

#[cfg(target_arch = "wasm32")]
pub(super) fn wasm_socket_meta_remove(handle: i64) {
    if let Some(state) = socket_runtime_state_for_gil() {
        state.wasm_meta_remove(handle);
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) enum WasmSocketStateError {
    Closed,
    RuntimeUnavailable,
}

#[cfg(target_arch = "wasm32")]
impl WasmSocketStateError {
    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Closed => "socket closed",
            Self::RuntimeUnavailable => "socket runtime unavailable",
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn with_wasm_socket_meta_mut<R, F>(handle: i64, f: F) -> Result<R, WasmSocketStateError>
where
    F: FnOnce(&mut WasmSocketMeta) -> R,
{
    socket_runtime_state_for_gil()
        .ok_or(WasmSocketStateError::RuntimeUnavailable)?
        .with_wasm_meta_mut(handle, f)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn wasm_socket_family(handle: i64) -> Result<i32, WasmSocketStateError> {
    socket_runtime_state_for_gil()
        .and_then(|state| state.wasm_meta_clone(handle))
        .map(|meta| meta.family)
        .ok_or(WasmSocketStateError::Closed)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn socket_timeout(handle: i64) -> Option<Duration> {
    socket_runtime_state_for_gil()
        .and_then(|state| state.wasm_meta_clone(handle))
        .and_then(|meta| meta.timeout)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn socket_set_timeout(
    handle: i64,
    timeout: Option<Duration>,
) -> Result<(), WasmSocketStateError> {
    with_wasm_socket_meta_mut(handle, |meta| {
        meta.timeout = timeout;
    })
}

#[cfg(target_arch = "wasm32")]
pub(super) fn socket_connect_pending(handle: i64) -> bool {
    socket_runtime_state_for_gil()
        .and_then(|state| state.wasm_meta_clone(handle))
        .map(|meta| meta.connect_pending)
        .unwrap_or(false)
}

#[cfg(target_arch = "wasm32")]
pub(super) fn socket_set_connect_pending(
    handle: i64,
    pending: bool,
) -> Result<(), WasmSocketStateError> {
    with_wasm_socket_meta_mut(handle, |meta| {
        meta.connect_pending = pending;
    })
}

#[cfg(molt_has_net_io)]
pub(super) fn socket_close_ptr(_py: &PyToken<'_>, socket_ptr: *mut u8) {
    if socket_ptr.is_null() {
        return;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    if socket.closed.swap(true, AtomicOrdering::AcqRel) {
        return;
    }
    socket_unregister_descriptor(socket_ptr);
    if let Some(poller) = runtime_state(_py).io_poller.get() {
        poller.deregister_socket(_py, socket_ptr);
    }
    let mut guard = socket.inner.lock().unwrap();
    guard.kind = MoltSocketKind::Closed;
}

#[cfg(molt_has_net_io)]
pub(super) fn socket_detach_raw(_py: &PyToken<'_>, socket_ptr: *mut u8) -> i64 {
    if socket_ptr.is_null() {
        return -1;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    if socket.closed.swap(true, AtomicOrdering::AcqRel) {
        return -1;
    }
    socket_unregister_descriptor(socket_ptr);
    if let Some(poller) = runtime_state(_py).io_poller.get() {
        poller.deregister_socket(_py, socket_ptr);
    }
    let mut guard = socket.inner.lock().unwrap();
    let kind = std::mem::replace(&mut guard.kind, MoltSocketKind::Closed);
    #[cfg(all(unix, molt_has_net_io))]
    {
        match kind {
            MoltSocketKind::Pending(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::TcpStream(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::TcpListener(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::UdpSocket(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::UnixStream(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::UnixListener(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::UnixDatagram(sock) => sock.into_raw_fd() as i64,
            MoltSocketKind::Closed => -1,
        }
    }
    #[cfg(all(windows, molt_has_net_io))]
    {
        match kind {
            MoltSocketKind::Pending(sock) => sock.into_raw_socket() as i64,
            MoltSocketKind::TcpStream(sock) => sock.into_raw_socket() as i64,
            MoltSocketKind::TcpListener(sock) => sock.into_raw_socket() as i64,
            MoltSocketKind::UdpSocket(sock) => sock.into_raw_socket() as i64,
            MoltSocketKind::Closed => -1,
        }
    }
}

#[cfg(molt_has_net_io)]
pub(crate) fn socket_ref_inc(socket_ptr: *mut u8) {
    if socket_ptr.is_null() {
        return;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    socket.refs.fetch_add(1, AtomicOrdering::AcqRel);
}

#[cfg(molt_has_net_io)]
pub(crate) fn socket_ref_dec(_py: &PyToken<'_>, socket_ptr: *mut u8) {
    if socket_ptr.is_null() {
        return;
    }
    let socket = unsafe { &*(socket_ptr as *mut MoltSocket) };
    if socket.refs.fetch_sub(1, AtomicOrdering::AcqRel) != 1 {
        return;
    }
    socket_close_ptr(_py, socket_ptr);
    release_ptr(socket_ptr);
    unsafe {
        drop(Box::from_raw(socket_ptr as *mut MoltSocket));
    }
}

#[cfg(all(molt_has_net_io, not(unix)))]
pub(crate) fn socket_register_peer_pair(
    left: NativeSocketDescriptor,
    right: NativeSocketDescriptor,
) {
    socket_runtime_state_for_gil()
        .expect("socket peer registration requires an active RuntimeState")
        .register_peer_pair(left, right);
}

#[cfg(all(molt_has_net_io, not(unix)))]
pub(super) fn socket_unregister_peer_state(fd: NativeSocketDescriptor) {
    if let Some(state) = socket_runtime_state_for_gil() {
        state.unregister_peer_state(fd);
    }
}

#[cfg(all(molt_has_net_io, not(unix)))]
pub(super) fn socket_peer_available(fd: NativeSocketDescriptor) -> bool {
    socket_runtime_state_for_gil()
        .map(|state| state.peer_available(fd))
        .unwrap_or(false)
}

#[cfg(all(molt_has_net_io, not(unix)))]
pub(super) fn socket_enqueue_stream_ancillary(
    fd: NativeSocketDescriptor,
    data_len: usize,
    items: &[AncillaryItem],
) -> Result<(), std::io::Error> {
    if data_len == 0 || items.is_empty() {
        return Ok(());
    }
    let state = socket_runtime_state_for_gil()
        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))?;
    let peer = state
        .peer_for_fd(fd)
        .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EOPNOTSUPP))?;
    state.push_ancillary(
        peer,
        PendingAncillaryChunk {
            remaining: data_len,
            items: items.to_vec(),
        },
    );
    Ok(())
}

#[cfg(all(molt_has_net_io, not(unix)))]
pub(super) fn socket_take_stream_ancillary(
    fd: NativeSocketDescriptor,
    data_len: usize,
    peek: bool,
) -> Vec<AncillaryItem> {
    if data_len == 0 {
        return Vec::new();
    }
    socket_runtime_state_for_gil()
        .map(|state| state.take_stream_ancillary(fd, data_len, peek))
        .unwrap_or_default()
}

#[cfg(all(test, molt_has_net_io))]
mod socket_runtime_state_tests {
    use super::{NativeSocketDescriptor, SocketRuntimeState};
    use molt_codegen_abi::IoEvents;

    #[test]
    #[ignore = "mutates the process-global runtime lifecycle; run with serialized lifecycle shard"]
    fn cold_socket_and_websocket_retirement_never_starts_services() {
        crate::test_support::RuntimeTestTransaction::with_explicit_capabilities("net.poll", |py| {
            let state = crate::runtime_state(py);
            assert!(state.io_poller.get().is_none());
            assert!(state.scheduler.get().is_none());
            let sockets = std::array::from_fn::<_, 3, _>(|_| {
                super::socket_alloc(
                    super::MoltSocketKind::Pending(
                        socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)
                            .unwrap(),
                    ),
                    libc::AF_INET,
                    None,
                    false,
                )
            });
            let mut left = 0;
            let mut right = 0;
            assert_eq!(
                unsafe { crate::molt_ws_pair_attached_body(py, 0, &mut left, &mut right) },
                0
            );
            let socket_bits =
                crate::MoltObject::from_int(super::socket_debug_fd(sockets[0]).unwrap()).bits();
            let futures = std::array::from_fn::<_, 2, _>(|_| {
                crate::molt_io_wait_new_attached_body(
                    py,
                    socket_bits,
                    crate::MoltObject::from_int(i64::from(IoEvents::READ.bits())).bits(),
                    crate::MoltObject::none().bits(),
                )
            });
            assert!(!crate::exception_pending(py));
            let waiter = crate::ptr_from_bits(futures[0]);
            let awaited = crate::ptr_from_bits(futures[1]);
            assert!(!waiter.is_null() && !awaited.is_null());
            crate::async_rt::await_waiter_register(py, waiter, awaited);
            state.close_thread_borrow_admission();
            // Neither future has registered I/O: cancellation must clear
            // both await-graph paths without constructing a worker.
            unsafe {
                crate::molt_future_cancel_attached_body(py, futures[0]);
            }
            assert!(crate::async_rt::task_cancel_pending(waiter));
            assert!(
                !crate::async_rt::task_waiting_on(py)
                    .lock()
                    .unwrap()
                    .contains_key(&crate::PtrSlot(waiter))
            );
            for future in futures {
                crate::dec_ref_bits(py, future);
            }
            super::socket_close_ptr(py, sockets[0]);
            assert!(super::socket_debug_fd(sockets[0]).is_none());
            let descriptor = super::socket_detach_raw(py, sockets[1]);
            assert!(descriptor >= 0);
            assert!(super::socket_debug_fd(sockets[1]).is_none());
            #[cfg(unix)]
            unsafe {
                use std::os::fd::FromRawFd;
                drop(std::os::fd::OwnedFd::from_raw_fd(descriptor as i32));
            }
            #[cfg(windows)]
            unsafe {
                use std::os::windows::io::FromRawSocket;
                drop(std::os::windows::io::OwnedSocket::from_raw_socket(
                    descriptor as usize,
                ));
            }
            for socket in sockets {
                super::socket_ref_dec(py, socket);
            }
            unsafe {
                crate::molt_ws_close_attached_body(py, left);
                crate::molt_ws_drop_attached_body(py, left);
                crate::molt_ws_drop_attached_body(py, right);
            }
            assert!(!crate::exception_pending(py));
            assert!(state.io_poller.get().is_none());
            assert!(state.scheduler.get().is_none());
            assert_eq!(state.socket_state.descriptor_map_len(), 0);
        });
    }

    fn test_descriptor(value: i32) -> NativeSocketDescriptor {
        #[cfg(unix)]
        {
            value
        }
        #[cfg(windows)]
        {
            value as usize
        }
    }

    #[test]
    fn descriptor_map_is_runtime_scoped_and_clearable() {
        let state = SocketRuntimeState::new();
        let socket_ptr = 0x1000usize as *mut u8;
        let descriptor = test_descriptor(41);

        state.register_descriptor(descriptor, socket_ptr);
        assert_eq!(state.ptr_from_descriptor(descriptor), Some(socket_ptr));
        assert_eq!(state.descriptor_map_len(), 1);

        state.clear();
        assert_eq!(state.ptr_from_descriptor(descriptor), None);
        assert_eq!(state.descriptor_map_len(), 0);
    }

    #[test]
    fn fd_unregister_removes_only_requested_socket() {
        let state = SocketRuntimeState::new();
        let first_ptr = 0x1000usize as *mut u8;
        let second_ptr = 0x2000usize as *mut u8;
        let first_descriptor = test_descriptor(41);
        let second_descriptor = test_descriptor(42);

        state.register_descriptor(first_descriptor, first_ptr);
        state.register_descriptor(second_descriptor, second_ptr);
        state.unregister_descriptor(first_descriptor, first_ptr);

        assert_eq!(state.ptr_from_descriptor(first_descriptor), None);
        assert_eq!(
            state.ptr_from_descriptor(second_descriptor),
            Some(second_ptr)
        );
        assert_eq!(state.descriptor_map_len(), 1);
    }

    #[test]
    fn stale_owner_cannot_unregister_reused_descriptor() {
        let state = SocketRuntimeState::new();
        let descriptor = test_descriptor(41);
        let stale_ptr = 0x1000usize as *mut u8;
        let current_ptr = 0x2000usize as *mut u8;

        state.register_descriptor(descriptor, stale_ptr);
        state.register_descriptor(descriptor, current_ptr);
        state.unregister_descriptor(descriptor, stale_ptr);

        assert_eq!(state.ptr_from_descriptor(descriptor), Some(current_ptr));
        assert_eq!(state.descriptor_map_len(), 1);
    }
}
