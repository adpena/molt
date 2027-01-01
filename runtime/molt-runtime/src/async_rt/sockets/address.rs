// Socket address conversion authority for native SockAddr and WASM wire buffers.
// Owns host/service parsing, sockaddr materialization, and runtime tuple encoding.

use super::*;
use crate::TypeNameForm;
use crate::builtins::type_names::object_type_name;
#[cfg(molt_net)]
#[cfg(target_arch = "wasm32")]
use molt_runtime_platform::wasm_socket_abi::{
    GuestAddressFamily, GuestSocketAddressBytes, GuestSocketAddressError,
    decode_guest_socket_address, encode_guest_socket_address,
};
#[cfg(molt_has_net_io)]
use socket2::SockAddr;
#[cfg(molt_has_net_io)]
use std::net::{IpAddr, ToSocketAddrs};
#[cfg(molt_net)]
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

#[cfg(molt_net)]
pub(crate) use super::super::socket_pure::host_from_bits;

#[cfg(molt_net)]
pub(crate) enum SocketAddressError {
    Host(super::super::socket_pure::HostAddressError),
    PortOutOfRange,
    PortNotInteger,
    InvalidPortType(String),
    ServiceNotUtf8,
    InvalidServiceType(String),
    #[cfg(all(molt_has_net_io, unix))]
    InvalidUnixPathType(String),
    #[cfg(all(molt_has_net_io, unix))]
    NativeIo(std::io::Error),
    #[cfg(not(unix))]
    UnixUnsupported,
    ExpectedTuple,
    SnapshotFailed,
    MissingHostPort,
    InvalidIpv4,
    InvalidIpv6,
    UnsupportedFamily,
    #[cfg(target_arch = "wasm32")]
    ShortAddress,
    #[cfg(target_arch = "wasm32")]
    ShortIpv4,
    #[cfg(target_arch = "wasm32")]
    ShortIpv6,
}

#[cfg(molt_net)]
impl From<super::super::socket_pure::HostAddressError> for SocketAddressError {
    fn from(error: super::super::socket_pure::HostAddressError) -> Self {
        Self::Host(error)
    }
}

#[cfg(molt_net)]
impl std::fmt::Display for SocketAddressError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(error) => std::fmt::Display::fmt(error, out),
            Self::PortOutOfRange => out.write_str("port out of range"),
            Self::PortNotInteger => out.write_str("port must be int"),
            Self::InvalidPortType(class) => write!(out, "port must be int or str, not {class}"),
            Self::ServiceNotUtf8 => out.write_str("service bytes must be utf-8"),
            Self::InvalidServiceType(class) => {
                write!(out, "service must be int or str, not {class}")
            }
            #[cfg(all(molt_has_net_io, unix))]
            Self::InvalidUnixPathType(class) => {
                write!(out, "a bytes-like object is required, not '{class}'")
            }
            #[cfg(all(molt_has_net_io, unix))]
            Self::NativeIo(error) => std::fmt::Display::fmt(error, out),
            #[cfg(not(unix))]
            Self::UnixUnsupported => out.write_str("AF_UNIX is unsupported"),
            Self::ExpectedTuple => out.write_str("address must be tuple"),
            Self::SnapshotFailed => out.write_str("socket address snapshot allocation failed"),
            Self::MissingHostPort => out.write_str("address must be (host, port)"),
            Self::InvalidIpv4 => out.write_str("invalid IPv4 address"),
            Self::InvalidIpv6 => out.write_str("invalid IPv6 address"),
            Self::UnsupportedFamily => out.write_str("unsupported address family"),
            #[cfg(target_arch = "wasm32")]
            Self::ShortAddress => out.write_str("invalid sockaddr"),
            #[cfg(target_arch = "wasm32")]
            Self::ShortIpv4 => out.write_str("invalid IPv4 sockaddr"),
            #[cfg(target_arch = "wasm32")]
            Self::ShortIpv6 => out.write_str("invalid IPv6 sockaddr"),
        }
    }
}

#[cfg(molt_net)]
impl SocketAddressError {
    pub(crate) fn raise(self, py: &PyToken<'_>) -> u64 {
        raise_exception(py, BuiltinExc::TypeError, &self.to_string())
    }
}

#[cfg(molt_net)]
pub(crate) fn port_from_bits(_py: &PyToken<'_>, bits: u64) -> Result<u16, SocketAddressError> {
    let obj = obj_from_bits(bits);
    if let Some(port) = to_i64(obj) {
        if port < 0 || port > u16::MAX as i64 {
            return Err(SocketAddressError::PortOutOfRange);
        }
        return Ok(port as u16);
    }
    if let Some(text) = string_obj_to_owned(obj) {
        let port = text
            .parse::<u16>()
            .map_err(|_| SocketAddressError::PortNotInteger)?;
        return Ok(port);
    }
    let obj_type = object_type_name(_py, TypeNameForm::TpName, bits);
    Err(SocketAddressError::InvalidPortType(obj_type))
}

#[cfg(molt_net)]
pub(crate) fn service_from_bits(
    _py: &PyToken<'_>,
    bits: u64,
) -> Result<Option<String>, SocketAddressError> {
    let obj = obj_from_bits(bits);
    if obj.is_none() {
        return Ok(None);
    }
    if let Some(port) = to_i64(obj) {
        if port < 0 || port > u16::MAX as i64 {
            return Err(SocketAddressError::PortOutOfRange);
        }
        return Ok(Some(port.to_string()));
    }
    if let Some(text) = string_obj_to_owned(obj) {
        return Ok(Some(text));
    }
    if let Some(ptr) = obj.as_ptr() {
        unsafe {
            if object_type_id(ptr) == TYPE_ID_BYTES {
                let len = bytes_len(ptr);
                let bytes = std::slice::from_raw_parts(bytes_data(ptr), len);
                let text =
                    std::str::from_utf8(bytes).map_err(|_| SocketAddressError::ServiceNotUtf8)?;
                return Ok(Some(text.to_string()));
            }
        }
    }
    let obj_type = object_type_name(_py, TypeNameForm::TpName, bits);
    Err(SocketAddressError::InvalidServiceType(obj_type))
}

#[cfg(all(molt_has_net_io, unix))]
fn unix_path_from_bits(
    _py: &PyToken<'_>,
    addr_bits: u64,
) -> Result<std::path::PathBuf, SocketAddressError> {
    let obj = obj_from_bits(addr_bits);
    if let Some(text) = string_obj_to_owned(obj) {
        return Ok(std::path::PathBuf::from(text));
    }
    if let Some(ptr) = obj.as_ptr() {
        unsafe {
            if object_type_id(ptr) == TYPE_ID_BYTES {
                let len = bytes_len(ptr);
                let bytes = std::slice::from_raw_parts(bytes_data(ptr), len);
                use std::os::unix::ffi::OsStringExt;
                let path = std::ffi::OsString::from_vec(bytes.to_vec());
                return Ok(std::path::PathBuf::from(path));
            }
        }
    }
    let obj_type = object_type_name(_py, TypeNameForm::TpName100, addr_bits);
    Err(SocketAddressError::InvalidUnixPathType(obj_type))
}

#[cfg(molt_has_net_io)]
pub(crate) fn sockaddr_from_bits(
    _py: &PyToken<'_>,
    addr_bits: u64,
    family: i32,
) -> Result<SockAddr, SocketAddressError> {
    if family == libc::AF_UNIX {
        #[cfg(all(unix, molt_has_net_io))]
        {
            let path = unix_path_from_bits(_py, addr_bits)?;
            return SockAddr::unix(path).map_err(SocketAddressError::NativeIo);
        }
        #[cfg(not(unix))]
        {
            return Err(SocketAddressError::UnixUnsupported);
        }
    }
    let obj = obj_from_bits(addr_bits);
    let Some(ptr) = obj.as_ptr() else {
        return Err(SocketAddressError::ExpectedTuple);
    };
    unsafe {
        let type_id = object_type_id(ptr);
        if type_id != TYPE_ID_TUPLE && type_id != TYPE_ID_LIST {
            return Err(SocketAddressError::ExpectedTuple);
        }
        let Some(elems) = crate::object::seq_access::snapshot(
            _py,
            ptr,
            "socket address snapshot allocation failed",
        ) else {
            return Err(SocketAddressError::SnapshotFailed);
        };
        if elems.len() < 2 {
            return Err(SocketAddressError::MissingHostPort);
        }
        let host = host_from_bits(_py, elems[0])?;
        let port = port_from_bits(_py, elems[1])?;
        if family == libc::AF_INET {
            let host = host.unwrap_or_else(|| "0.0.0.0".to_string());
            let ip = host
                .parse::<Ipv4Addr>()
                .or_else(|_| {
                    (host.as_str(), port)
                        .to_socket_addrs()
                        .ok()
                        .and_then(|mut iter| {
                            iter.find_map(|addr| match addr.ip() {
                                IpAddr::V4(v4) => Some(v4),
                                _ => None,
                            })
                        })
                        .ok_or(())
                })
                .map_err(|_| SocketAddressError::InvalidIpv4)?;
            return Ok(SockAddr::from(SocketAddr::new(IpAddr::V4(ip), port)));
        }
        if family == libc::AF_INET6 {
            let host = host.unwrap_or_else(|| "::".to_string());
            let mut flowinfo = 0u32;
            let mut scope_id = 0u32;
            if elems.len() >= 3 {
                flowinfo = to_i64(obj_from_bits(elems[2])).unwrap_or(0) as u32;
            }
            if elems.len() >= 4 {
                scope_id = to_i64(obj_from_bits(elems[3])).unwrap_or(0) as u32;
            }
            let ip = host
                .parse::<Ipv6Addr>()
                .or_else(|_| {
                    (host.as_str(), port)
                        .to_socket_addrs()
                        .ok()
                        .and_then(|mut iter| {
                            iter.find_map(|addr| match addr.ip() {
                                IpAddr::V6(v6) => Some(v6),
                                _ => None,
                            })
                        })
                        .ok_or(())
                })
                .map_err(|_| SocketAddressError::InvalidIpv6)?;
            let addr = SocketAddr::V6(std::net::SocketAddrV6::new(ip, port, flowinfo, scope_id));
            return Ok(SockAddr::from(addr));
        }
    }
    Err(SocketAddressError::UnsupportedFamily)
}

fn inet_socket_address_to_bits(py: &PyToken<'_>, addr: SocketAddr) -> u64 {
    let host = addr.ip().to_string();
    let host_ptr = alloc_string(py, host.as_bytes());
    if host_ptr.is_null() {
        return MoltObject::none().bits();
    }
    let host_bits = MoltObject::from_ptr(host_ptr).bits();
    let port_bits = MoltObject::from_int(i64::from(addr.port())).bits();
    let tuple = match addr {
        SocketAddr::V4(_) => alloc_tuple(py, &[host_bits, port_bits]),
        SocketAddr::V6(addr) => {
            let flow_bits = MoltObject::from_int(i64::from(addr.flowinfo())).bits();
            let scope_bits = MoltObject::from_int(i64::from(addr.scope_id())).bits();
            alloc_tuple(py, &[host_bits, port_bits, flow_bits, scope_bits])
        }
    };
    dec_ref_bits(py, host_bits);
    if tuple.is_null() {
        MoltObject::none().bits()
    } else {
        MoltObject::from_ptr(tuple).bits()
    }
}

#[cfg(molt_has_net_io)]
pub(crate) fn sockaddr_to_bits(_py: &PyToken<'_>, addr: &SockAddr) -> u64 {
    if let Some(sockaddr) = addr.as_socket() {
        inet_socket_address_to_bits(_py, sockaddr)
    } else {
        #[cfg(unix)]
        {
            if let Some(path) = addr.as_pathname() {
                let text = path.to_string_lossy();
                let ptr = alloc_string(_py, text.as_bytes());
                if ptr.is_null() {
                    MoltObject::none().bits()
                } else {
                    MoltObject::from_ptr(ptr).bits()
                }
            } else {
                MoltObject::none().bits()
            }
        }
        #[cfg(not(unix))]
        {
            MoltObject::none().bits()
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) fn encode_sockaddr(
    _py: &PyToken<'_>,
    addr_bits: u64,
    family: i32,
) -> Result<GuestSocketAddressBytes, SocketAddressError> {
    let family = GuestAddressFamily::from_wire(family);
    if family == Some(GuestAddressFamily::AF_UNIX) {
        return Err(SocketAddressError::UnixUnsupported);
    }
    let obj = obj_from_bits(addr_bits);
    let Some(ptr) = obj.as_ptr() else {
        return Err(SocketAddressError::ExpectedTuple);
    };
    unsafe {
        let type_id = object_type_id(ptr);
        if type_id != TYPE_ID_TUPLE && type_id != TYPE_ID_LIST {
            return Err(SocketAddressError::ExpectedTuple);
        }
        let Some(elems) = crate::object::seq_access::snapshot(
            _py,
            ptr,
            "socket address snapshot allocation failed",
        ) else {
            return Err(SocketAddressError::SnapshotFailed);
        };
        if elems.len() < 2 {
            return Err(SocketAddressError::MissingHostPort);
        }
        let host = host_from_bits(_py, elems[0])?;
        let port = port_from_bits(_py, elems[1])?;
        let address = match family {
            Some(GuestAddressFamily::AF_INET) => {
                let ip = host
                    .as_deref()
                    .map_or(Ok(Ipv4Addr::UNSPECIFIED), str::parse)
                    .map_err(|_| SocketAddressError::InvalidIpv4)?;
                SocketAddr::from((ip, port))
            }
            Some(GuestAddressFamily::AF_INET6) => {
                let ip = host
                    .as_deref()
                    .map_or(Ok(Ipv6Addr::UNSPECIFIED), str::parse)
                    .map_err(|_| SocketAddressError::InvalidIpv6)?;
                let flowinfo = elems
                    .get(2)
                    .and_then(|&bits| to_i64(obj_from_bits(bits)))
                    .unwrap_or(0) as u32;
                let scope_id = elems
                    .get(3)
                    .and_then(|&bits| to_i64(obj_from_bits(bits)))
                    .unwrap_or(0) as u32;
                SocketAddr::V6(std::net::SocketAddrV6::new(ip, port, flowinfo, scope_id))
            }
            _ => return Err(SocketAddressError::UnsupportedFamily),
        };
        Ok(encode_guest_socket_address(address))
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn decode_sockaddr(_py: &PyToken<'_>, buf: &[u8]) -> Result<u64, SocketAddressError> {
    let address = decode_guest_socket_address(buf).map_err(|error| match error {
        GuestSocketAddressError::ShortPrefix => SocketAddressError::ShortAddress,
        GuestSocketAddressError::ShortIpv4 => SocketAddressError::ShortIpv4,
        GuestSocketAddressError::ShortIpv6 => SocketAddressError::ShortIpv6,
        GuestSocketAddressError::UnsupportedFamily(GuestAddressFamily::AF_UNIX) => {
            SocketAddressError::UnixUnsupported
        }
        GuestSocketAddressError::UnsupportedFamily(_) | GuestSocketAddressError::UnknownFamily => {
            SocketAddressError::UnsupportedFamily
        }
    })?;
    Ok(inet_socket_address_to_bits(_py, address))
}
