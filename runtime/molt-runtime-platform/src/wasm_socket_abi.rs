//! The declared WASM socket ABI, independent of the native host.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

include!("wasm_socket_abi_generated.rs");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestSocketAddressError {
    ShortPrefix,
    ShortIpv4,
    ShortIpv6,
    UnknownFamily,
    UnsupportedFamily(GuestAddressFamily),
}

pub enum GuestSocketAddressBytes {
    Ipv4([u8; wire::V4_BYTES]),
    Ipv6([u8; wire::V6_BYTES]),
}

impl AsRef<[u8]> for GuestSocketAddressBytes {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Ipv4(bytes) => bytes,
            Self::Ipv6(bytes) => bytes,
        }
    }
}

struct WireField<const N: usize>(usize);

impl<const N: usize> WireField<N> {
    fn read(self, bytes: &[u8]) -> [u8; N] {
        bytes[self.0..self.0 + N]
            .try_into()
            .expect("validated socket address geometry")
    }

    fn write(self, bytes: &mut [u8], value: [u8; N]) {
        bytes[self.0..self.0 + N].copy_from_slice(&value);
    }
}

pub fn decode_guest_socket_address(bytes: &[u8]) -> Result<SocketAddr, GuestSocketAddressError> {
    use GuestAddressFamily as Family;
    use GuestSocketAddressError as Error;

    if bytes.len() < wire::PREFIX_BYTES {
        return Err(Error::ShortPrefix);
    }
    let family = i32::from(u16::from_le_bytes(wire::FAMILY.read(bytes)));
    let port = u16::from_le_bytes(wire::PORT.read(bytes));
    match Family::from_wire(family) {
        Some(Family::AF_INET) if bytes.len() >= wire::V4_BYTES => {
            let ip = Ipv4Addr::from(wire::V4_OCTETS.read(bytes));
            Ok(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        }
        Some(Family::AF_INET6) if bytes.len() >= wire::V6_BYTES => {
            let ip = Ipv6Addr::from(wire::V6_OCTETS.read(bytes));
            let flow = u32::from_le_bytes(wire::V6_FLOWINFO.read(bytes));
            let scope = u32::from_le_bytes(wire::V6_SCOPE_ID.read(bytes));
            Ok(SocketAddr::V6(SocketAddrV6::new(ip, port, flow, scope)))
        }
        Some(Family::AF_INET) => Err(Error::ShortIpv4),
        Some(Family::AF_INET6) => Err(Error::ShortIpv6),
        Some(family) => Err(Error::UnsupportedFamily(family)),
        None => Err(Error::UnknownFamily),
    }
}

pub fn encode_guest_socket_address(address: SocketAddr) -> GuestSocketAddressBytes {
    match address {
        SocketAddr::V4(address) => {
            let mut bytes = [0; wire::V4_BYTES];
            wire::FAMILY.write(&mut bytes, (AF_INET as u16).to_le_bytes());
            wire::PORT.write(&mut bytes, address.port().to_le_bytes());
            wire::V4_OCTETS.write(&mut bytes, address.ip().octets());
            GuestSocketAddressBytes::Ipv4(bytes)
        }
        SocketAddr::V6(address) => {
            let mut bytes = [0; wire::V6_BYTES];
            wire::FAMILY.write(&mut bytes, (AF_INET6 as u16).to_le_bytes());
            wire::PORT.write(&mut bytes, address.port().to_le_bytes());
            wire::V6_FLOWINFO.write(&mut bytes, address.flowinfo().to_le_bytes());
            wire::V6_SCOPE_ID.write(&mut bytes, address.scope_id().to_le_bytes());
            wire::V6_OCTETS.write(&mut bytes, address.ip().octets());
            GuestSocketAddressBytes::Ipv6(bytes)
        }
    }
}
