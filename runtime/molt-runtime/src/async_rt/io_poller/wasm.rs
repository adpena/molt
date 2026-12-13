use super::*;
use molt_codegen_abi::IoEvents;

#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
enum WaitTransport {
    Socket(i64),
    Websocket(i64),
}

struct IoWaiter {
    transport: WaitTransport,
    events: IoEvents,
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct IoPoller {
    waiters: Mutex<HashMap<PtrSlot, IoWaiter>>,
    ready: Mutex<HashMap<PtrSlot, IoEvents>>,
}

#[cfg(target_arch = "wasm32")]
impl IoPoller {
    pub(crate) fn new() -> Self {
        Self {
            waiters: Mutex::new(HashMap::new()),
            ready: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn shutdown(&self) {}

    pub(crate) fn register_wait(
        &self,
        future_ptr: *mut u8,
        socket_handle: i64,
        events: IoEvents,
    ) -> Result<(), std::io::Error> {
        if future_ptr.is_null() || socket_handle < 0 {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "invalid io wait",
            ));
        }
        let waiter_key = PtrSlot(future_ptr);
        let mut waiters = self.waiters.lock().unwrap();
        if waiters.contains_key(&waiter_key) {
            return Ok(());
        }
        waiters.insert(
            waiter_key,
            IoWaiter {
                transport: WaitTransport::Socket(socket_handle),
                events,
            },
        );
        Ok(())
    }

    pub(crate) fn register_ws_wait(
        &self,
        future_ptr: *mut u8,
        ws_handle: i64,
        events: IoEvents,
    ) -> Result<(), std::io::Error> {
        if future_ptr.is_null() || ws_handle < 0 {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "invalid ws wait",
            ));
        }
        let waiter_key = PtrSlot(future_ptr);
        let mut waiters = self.waiters.lock().unwrap();
        if waiters.contains_key(&waiter_key) {
            return Ok(());
        }
        waiters.insert(
            waiter_key,
            IoWaiter {
                transport: WaitTransport::Websocket(ws_handle),
                events,
            },
        );
        Ok(())
    }

    pub(crate) fn cancel_waiter(&self, future_ptr: *mut u8) {
        if future_ptr.is_null() {
            return;
        }
        let waiter_key = PtrSlot(future_ptr);
        let mut waiters = self.waiters.lock().unwrap();
        waiters.remove(&waiter_key);
        let mut ready = self.ready.lock().unwrap();
        ready.remove(&waiter_key);
    }

    fn mark_ready(&self, future_ptr: PtrSlot, ready: IoEvents) {
        let mut ready_map = self.ready.lock().unwrap();
        ready_map
            .entry(future_ptr)
            .and_modify(|val| *val |= ready)
            .or_insert(ready);
    }

    pub(crate) fn take_ready(&self, future_ptr: *mut u8) -> Option<IoEvents> {
        if future_ptr.is_null() {
            return None;
        }
        let mut ready_map = self.ready.lock().unwrap();
        ready_map.remove(&PtrSlot(future_ptr))
    }

    pub(crate) fn poll_host(&self, _py: &PyToken<'_>) {
        let snapshot: Vec<(PtrSlot, WaitTransport, IoEvents)> = {
            let waiters = self.waiters.lock().unwrap();
            waiters
                .iter()
                .map(|(key, waiter)| (*key, waiter.transport, waiter.events))
                .collect()
        };
        if snapshot.is_empty() {
            return;
        }
        let mut ready: Vec<(PtrSlot, IoEvents)> = Vec::new();
        for (future, transport, events) in snapshot {
            let rc = unsafe {
                match transport {
                    WaitTransport::Socket(handle) => {
                        crate::molt_socket_poll_host(handle, events.bits())
                    }
                    WaitTransport::Websocket(handle) => {
                        crate::molt_ws_poll_host(handle, events.bits())
                    }
                }
            };
            if rc == 0 {
                continue;
            }
            let mask = if rc < 0 {
                IoEvents::ALL
            } else {
                IoEvents::from_bits(rc as u32)
            };
            ready.push((future, mask));
        }
        if ready.is_empty() {
            return;
        }
        {
            let mut waiters = self.waiters.lock().unwrap();
            for (future, _) in &ready {
                waiters.remove(future);
            }
        }
        for (future, mask) in ready {
            self.mark_ready(future, mask);
            let _ = wake_await_waiters(_py, future.0);
        }
    }

    /// Idle wait of the only guest thread (`LoopParker::park` on wasm32):
    /// nothing else can publish loop work while it blocks. Without host
    /// readiness waiters the wait lasts exactly until the loop's next deadline;
    /// with them it is one bounded slice followed by a readiness poll whose
    /// wakes land in the loop's ready queue before the wait is re-evaluated.
    pub(crate) fn idle_wait(&self, py: &PyToken<'_>, timeout: Option<Duration>) {
        let host_waiters = !self.waiters.lock().unwrap().is_empty();
        std::thread::sleep(crate::async_rt::host_progress::idle_wait_duration(
            host_waiters,
            timeout,
        ));
        if host_waiters {
            self.poll_host(py);
        }
    }
}
