//! Pure socket utility intrinsics.
//!
//! These operations do not require live sockets or host networking. Keep them
//! available for native net, native no-net, and WASM builds through this single
//! authority so feature gates cannot turn pure byte/order/address conversions
//! into unsupported-network stubs.

use crate::BuiltinExc;
use crate::PyToken;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
use crate::socket_constants::{AF_INET, AF_INET6};
use crate::*;
use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive};
use std::net::{Ipv4Addr, Ipv6Addr};

#[cfg(target_arch = "wasm32")]
use crate::libc_compat as libc;

pub(crate) enum HostAddressError {
    InvalidUtf8,
    InvalidType(String),
}

impl std::fmt::Display for HostAddressError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUtf8 => out.write_str("host bytes must be utf-8"),
            Self::InvalidType(class) => {
                write!(out, "host must be str, bytes, or None, not {class}")
            }
        }
    }
}

impl HostAddressError {
    pub(crate) fn raise(self, py: &PyToken<'_>) -> u64 {
        raise_exception(py, BuiltinExc::TypeError, &self.to_string())
    }
}

pub(crate) fn host_from_bits(
    _py: &PyToken<'_>,
    bits: u64,
) -> Result<Option<String>, HostAddressError> {
    let obj = obj_from_bits(bits);
    if obj.is_none() {
        return Ok(None);
    }
    if let Some(text) = string_obj_to_owned(obj) {
        return Ok(Some(text));
    }
    if let Some(ptr) = obj.as_ptr() {
        unsafe {
            if object_type_id(ptr) == TYPE_ID_BYTES {
                let len = bytes_len(ptr);
                let bytes = std::slice::from_raw_parts(bytes_data(ptr), len);
                let text = std::str::from_utf8(bytes).map_err(|_| HostAddressError::InvalidUtf8)?;
                return Ok(Some(text.to_string()));
            }
        }
    }
    let obj_type = object_type_name(_py, TypeNameForm::TpName, bits);
    Err(HostAddressError::InvalidType(obj_type))
}

pub(crate) fn molt_socket_inet_pton_attached_body(
    _py: &crate::PyToken<'_>,
    family_bits: u64,
    address_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let family = to_i64(obj_from_bits(family_bits)).unwrap_or(0) as i32;
        let addr = match host_from_bits(_py, address_bits) {
            Ok(Some(val)) => val,
            Ok(None) => {
                return raise_exception::<_>(_py, BuiltinExc::TypeError, "address cannot be None");
            }
            Err(error) => return error.raise(_py),
        };
        if family == AF_INET {
            let ip: Ipv4Addr = match addr.parse() {
                Ok(ip) => ip,
                Err(_) => {
                    return raise_os_error_errno::<u64>(
                        _py,
                        libc::EINVAL as i64,
                        "invalid IPv4 address",
                    );
                }
            };
            let ptr = alloc_bytes(_py, &ip.octets());
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(ptr).bits();
        }
        if family == AF_INET6 {
            let ip: Ipv6Addr = match addr.parse() {
                Ok(ip) => ip,
                Err(_) => {
                    return raise_os_error_errno::<u64>(
                        _py,
                        libc::EINVAL as i64,
                        "invalid IPv6 address",
                    );
                }
            };
            let ptr = alloc_bytes(_py, &ip.octets());
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(ptr).bits();
        }
        raise_exception::<_>(_py, BuiltinExc::ValueError, "unsupported address family")
    })
}

pub(crate) fn molt_socket_inet_ntop_attached_body(
    _py: &crate::PyToken<'_>,
    family_bits: u64,
    packed_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let family = to_i64(obj_from_bits(family_bits)).unwrap_or(0) as i32;
        let obj = obj_from_bits(packed_bits);
        let data = if let Some(ptr) = obj.as_ptr() {
            unsafe {
                if object_type_id(ptr) == TYPE_ID_MEMORYVIEW && memoryview_released(ptr) {
                    return raise_released_memoryview(_py);
                }
                if let Some(slice) = bytes_like_slice_raw(ptr) {
                    slice.to_vec()
                } else if let Some(slice) = memoryview_bytes_slice(ptr) {
                    slice.to_vec()
                } else if let Some(vec) = memoryview_collect_bytes(ptr) {
                    vec
                } else {
                    return raise_exception::<_>(
                        _py,
                        BuiltinExc::TypeError,
                        "packed address must be bytes-like",
                    );
                }
            }
        } else {
            return raise_exception::<_>(
                _py,
                BuiltinExc::TypeError,
                "packed address must be bytes-like",
            );
        };
        if family == AF_INET {
            if data.len() != 4 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "invalid IPv4 packed length",
                );
            }
            let mut octets = [0u8; 4];
            octets.copy_from_slice(&data[..4]);
            let addr = Ipv4Addr::from(octets);
            let text = addr.to_string();
            let ptr = alloc_string(_py, text.as_bytes());
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(ptr).bits();
        }
        if family == AF_INET6 {
            if data.len() != 16 {
                return raise_exception::<_>(
                    _py,
                    BuiltinExc::ValueError,
                    "invalid IPv6 packed length",
                );
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&data[..16]);
            let addr = Ipv6Addr::from(octets);
            let text = addr.to_string();
            let ptr = alloc_string(_py, text.as_bytes());
            if ptr.is_null() {
                return MoltObject::none().bits();
            }
            return MoltObject::from_ptr(ptr).bits();
        }
        raise_exception::<_>(_py, BuiltinExc::ValueError, "unsupported address family")
    })
}

fn socket_u16_from_index(_py: &PyToken<'_>, value_bits: u64, func: &str) -> Option<u16> {
    let value = index_bigint_from_obj(
        _py,
        value_bits,
        crate::builtins::numbers::not_an_integer(_py, value_bits),
    )?;
    if value.is_negative() {
        let msg = format!("{func}: can't convert negative Python int to C 16-bit unsigned integer");
        raise_exception::<Option<u16>>(_py, BuiltinExc::OverflowError, &msg);
        return None;
    }
    if value > BigInt::from(u16::MAX) {
        let msg = format!("{func}: Python int too large to convert to C 16-bit unsigned integer");
        raise_exception::<Option<u16>>(_py, BuiltinExc::OverflowError, &msg);
        return None;
    }
    let Some(out) = value.to_u16() else {
        let msg = format!("{func}: Python int too large to convert to C 16-bit unsigned integer");
        raise_exception::<Option<u16>>(_py, BuiltinExc::OverflowError, &msg);
        return None;
    };
    Some(out)
}

fn socket_u32_from_int_only(_py: &PyToken<'_>, value_bits: u64) -> Option<u32> {
    let obj = obj_from_bits(value_bits);
    let Some(value) = to_bigint(obj) else {
        let msg = if crate::object::ops_sys::runtime_target_at_least(_py, 3, 14) {
            let class = object_type_name(_py, TypeNameForm::TpName200, value_bits);
            format!("'{class}' object cannot be interpreted as an integer")
        } else {
            let class = object_type_name(_py, TypeNameForm::TpName, value_bits);
            format!("expected int, {class} found")
        };
        raise_exception::<Option<u32>>(_py, BuiltinExc::TypeError, &msg);
        return None;
    };
    if value.is_negative() {
        raise_exception::<Option<u32>>(
            _py,
            BuiltinExc::OverflowError,
            "can't convert negative value to unsigned int",
        );
        return None;
    }
    // CPython's socket_htonl converts with PyLong_AsUnsignedLong, then keeps
    // the trailing 32 bits of a 64-bit `unsigned long` or refuses the rest.
    if value > BigInt::from(u64::MAX) {
        raise_exception::<Option<u32>>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C unsigned long",
        );
        return None;
    }
    if value > BigInt::from(u32::MAX) {
        raise_exception::<Option<u32>>(_py, BuiltinExc::OverflowError, "int larger than 32 bits");
        return None;
    }
    let Some(out) = value.to_u32() else {
        raise_exception::<Option<u32>>(
            _py,
            BuiltinExc::OverflowError,
            "Python int too large to convert to C unsigned long",
        );
        return None;
    };
    Some(out)
}

pub(crate) fn molt_socket_htons_attached_body(_py: &crate::PyToken<'_>, value_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value) = socket_u16_from_index(_py, value_bits, "htons") else {
            return MoltObject::none().bits();
        };
        MoltObject::from_int(u16::to_be(value) as i64).bits()
    })
}

pub(crate) fn molt_socket_ntohs_attached_body(_py: &crate::PyToken<'_>, value_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value) = socket_u16_from_index(_py, value_bits, "ntohs") else {
            return MoltObject::none().bits();
        };
        MoltObject::from_int(u16::to_be(value) as i64).bits()
    })
}

pub(crate) fn molt_socket_htonl_attached_body(_py: &crate::PyToken<'_>, value_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value) = socket_u32_from_int_only(_py, value_bits) else {
            return MoltObject::none().bits();
        };
        MoltObject::from_int(u32::to_be(value) as i64).bits()
    })
}

pub(crate) fn molt_socket_ntohl_attached_body(_py: &crate::PyToken<'_>, value_bits: u64) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let Some(value) = socket_u32_from_int_only(_py, value_bits) else {
            return MoltObject::none().bits();
        };
        MoltObject::from_int(u32::to_be(value) as i64).bits()
    })
}

#[cfg(not(unix))]
fn emulated_control_extent(data_bytes: i64, padded: bool) -> Option<i64> {
    let alignment = std::mem::size_of::<usize>() as i64;
    let header_bytes = alignment * 3;
    let bytes = header_bytes.checked_add(data_bytes)?;
    let extent = if padded {
        bytes.checked_add(alignment - 1)? & !(alignment - 1)
    } else {
        bytes
    };
    (extent <= i64::from(i32::MAX)).then_some(extent)
}

pub(crate) fn molt_socket_cmsg_len_attached_body(
    _py: &crate::PyToken<'_>,
    datalen_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let datalen = match to_i64(obj_from_bits(datalen_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "datalen must be an integer",
                );
            }
        };
        if datalen < 0 {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::OverflowError,
                "CMSG_LEN() argument out of range",
            );
        }
        #[cfg(unix)]
        {
            let Some(result) = usize::try_from(datalen)
                .ok()
                .and_then(molt_runtime_platform::msghdr::control_message_len)
            else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::OverflowError,
                    "CMSG_LEN() argument out of range",
                );
            };
            MoltObject::from_int(result as i64).bits()
        }
        #[cfg(not(unix))]
        {
            let Some(result) = emulated_control_extent(datalen, false) else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::OverflowError,
                    "CMSG_LEN() argument out of range",
                );
            };
            MoltObject::from_int(result).bits()
        }
    })
}

pub(crate) fn molt_socket_cmsg_space_attached_body(
    _py: &crate::PyToken<'_>,
    datalen_bits: u64,
) -> u64 {
    crate::with_attached_entry_nopanic!(_py, _py, {
        let datalen = match to_i64(obj_from_bits(datalen_bits)) {
            Some(v) => v,
            None => {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::TypeError,
                    "datalen must be an integer",
                );
            }
        };
        if datalen < 0 {
            return raise_exception::<u64>(
                _py,
                BuiltinExc::OverflowError,
                "CMSG_SPACE() argument out of range",
            );
        }
        #[cfg(unix)]
        {
            let Some(result) = usize::try_from(datalen)
                .ok()
                .and_then(molt_runtime_platform::msghdr::control_message_space)
            else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::OverflowError,
                    "CMSG_SPACE() argument out of range",
                );
            };
            MoltObject::from_int(result as i64).bits()
        }
        #[cfg(not(unix))]
        {
            let Some(result) = emulated_control_extent(datalen, true) else {
                return raise_exception::<u64>(
                    _py,
                    BuiltinExc::OverflowError,
                    "CMSG_SPACE() argument out of range",
                );
            };
            MoltObject::from_int(result).bits()
        }
    })
}

include!("../attached_exports_generated/async_rt/socket_pure.rs");
