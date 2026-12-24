//! The addresses that a source-tier extension registered as its own storage.
//!
//! Such an address holds a Molt C-heap header, never a CPython object prefix.
//! This is a list of refused addresses. It proves no layout: an address that it
//! does not hold can still be freed or forged. Few programs register one, so
//! the answer "not registered" costs one load while the list is empty.

use molt_lang_obj_model::address_hash::RegistryAddressHash;
use parking_lot::Mutex;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

type Addresses = HashSet<usize, RegistryAddressHash>;

static ADDRESSES: Mutex<Addresses> = Mutex::new(Addresses::with_hasher(RegistryAddressHash::new()));
/// The length of `ADDRESSES`, written under its lock. A thread learns a
/// registered address only through a synchronized handover after `register`
/// returned, so a relaxed load sees that registration.
static COUNT: AtomicUsize = AtomicUsize::new(0);

fn change(edit: impl FnOnce(&mut Addresses)) {
    let mut addresses = ADDRESSES.lock();
    edit(&mut addresses);
    COUNT.store(addresses.len(), Ordering::Relaxed);
}

pub fn register(address: usize) {
    change(|addresses| {
        addresses.insert(address);
    });
}

pub fn unregister(address: usize) {
    change(|addresses| {
        addresses.remove(&address);
    });
}

#[inline]
pub fn contains(address: usize) -> bool {
    COUNT.load(Ordering::Relaxed) != 0 && is_listed(address)
}

#[cold]
fn is_listed(address: usize) -> bool {
    ADDRESSES.lock().contains(&address)
}
