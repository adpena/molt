//! Private framed channels between the launcher and its Python child.

use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

pub(crate) fn inherit_endpoint(command: &mut Command, socket: &UnixStream) {
    let descriptor = socket.as_raw_fd();
    // SAFETY: fcntl is async-signal-safe. Only the child clears close-on-exec;
    // its decoder restores it before starting any further process.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(descriptor, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

fn read_part(
    reader: &mut UnixStream,
    child: &mut Child,
    mut part: &mut [u8],
    incomplete_message: &'static str,
    on_poll: &mut impl FnMut(&mut Child) -> io::Result<()>,
) -> io::Result<()> {
    let incomplete = || io::Error::new(io::ErrorKind::UnexpectedEof, incomplete_message);
    let mut producer_exited = false;
    while !part.is_empty() {
        on_poll(child)?;
        match reader.read(part) {
            Ok(0) => return Err(incomplete()),
            Ok(read) => part = &mut part[read..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if producer_exited {
                    return Err(incomplete());
                }
                // Recheck once after observing exit so a concurrent final
                // write can still satisfy the frame. A forked holder cannot
                // make the launcher wait for a truncated frame.
                producer_exited = child.try_wait()?.is_some();
                if !producer_exited {
                    let mut readiness = libc::pollfd {
                        fd: reader.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: readiness names one initialized poll descriptor.
                    if unsafe { libc::poll(&mut readiness, 1, 20) } < 0 {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(crate) fn read_frame(
    reader: &mut UnixStream,
    child: &mut Child,
    maximum: u32,
    incomplete_message: &'static str,
    invalid_message: &'static str,
    mut on_poll: impl FnMut(&mut Child) -> io::Result<()>,
) -> io::Result<Vec<u8>> {
    reader.set_nonblocking(true)?;
    let mut header = [0; 4];
    read_part(reader, child, &mut header, incomplete_message, &mut on_poll)?;
    let length = u32::from_be_bytes(header);
    if length == 0 || length > maximum {
        return Err(io::Error::new(io::ErrorKind::InvalidData, invalid_message));
    }
    let mut payload = vec![0; length as usize];
    read_part(
        reader,
        child,
        &mut payload,
        incomplete_message,
        &mut on_poll,
    )?;
    Ok(payload)
}
