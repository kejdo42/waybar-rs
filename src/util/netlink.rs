// netlink.cpp — send a netlink request and keep reading until the kernel ACK.
//
// Upstream wraps libnl. The port talks the netlink wire format directly over a
// raw socket, which keeps the same semantics without a C dependency: a
// non-dump request whose reply and ACK arrive in separate datagrams must not
// leave the ACK queued.

use std::mem;

pub const NLMSG_NOOP: u16 = 1;
pub const NLMSG_ERROR: u16 = 2;
pub const NLMSG_DONE: u16 = 3;
pub const NLMSG_OVERRUN: u16 = 4;

pub const NLM_F_REQUEST: u16 = 0x01;
pub const NLM_F_MULTI: u16 = 0x02;
pub const NLM_F_ACK: u16 = 0x04;
pub const NLM_F_ECHO: u16 = 0x08;
pub const NLM_F_DUMP_INTR: u16 = 0x10;
pub const NLM_F_DUMP_FILTERED: u16 = 0x20;

pub const NLM_F_ROOT: u16 = 0x100;
pub const NLM_F_MATCH: u16 = 0x200;
pub const NLM_F_ATOMIC: u16 = 0x400;
pub const NLM_F_DUMP: u16 = NLM_F_ROOT | NLM_F_MATCH;

pub const NLE_NOMEM: i32 = -12;

/// libc's `struct nlmsghdr`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NlMsgHdr {
    pub len: u32,
    pub type_: u16,
    pub flags: u16,
    pub seq: u32,
    pub pid: u32,
}

/// libc's `struct nlmsgerr`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct NlMsgerr {
    pub error: i32,
    pub msg: NlMsgHdr,
}

pub const NLMSG_HDRLEN: usize = mem::size_of::<NlMsgHdr>();
pub const NLMSG_ALIGNTO: usize = 4;

pub fn nlmsg_align(len: usize) -> usize {
    (len + NLMSG_ALIGNTO - 1) & !(NLMSG_ALIGNTO - 1)
}

pub fn nlmsg_length(len: usize) -> usize {
    nlmsg_align(NLMSG_HDRLEN + len)
}

/// A bound netlink socket.
pub struct NlSocket {
    fd: i32,
}

impl NlSocket {
    /// Open a netlink socket for `protocol` (e.g. `libc::NETLINK_ROUTE`) and
    /// bind it with the given groups.
    pub fn open(protocol: i32, groups: u32) -> Result<Self, i32> {
        // SAFETY: standard socket creation.
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                protocol,
            )
        };
        if fd < 0 {
            return Err(-std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::ENOMEM));
        }

        // SAFETY: `sockaddr_nl` is plain-old-data and fully initialized below.
        let mut addr: libc::sockaddr_nl = unsafe { mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        addr.nl_pid = 0;
        addr.nl_groups = groups;

        // SAFETY: `addr` is initialized and its length is correct.
        let rc = unsafe {
            libc::bind(
                fd,
                &addr as *const libc::sockaddr_nl as *const libc::sockaddr,
                mem::size_of::<libc::sockaddr_nl>() as libc::socklen_t,
            )
        };
        if rc < 0 {
            let err = -std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::ENOMEM);
            // SAFETY: `fd` is owned here.
            unsafe { libc::close(fd) };
            return Err(err);
        }

        Ok(Self { fd })
    }

    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// Send raw netlink bytes.
    pub fn send(&self, buf: &[u8]) -> Result<(), i32> {
        // SAFETY: `buf` is a valid slice and `fd` is open.
        let n = unsafe { libc::send(self.fd, buf.as_ptr() as *const libc::c_void, buf.len(), 0) };
        if n < 0 {
            return Err(-std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::ENOMEM));
        }
        if (n as usize) != buf.len() {
            return Err(-libc::EIO);
        }
        Ok(())
    }

    /// Receive one datagram into `buf`, returning its length.
    pub fn recv(&self, buf: &mut [u8]) -> Result<usize, i32> {
        // SAFETY: `buf` is a valid writable slice and `fd` is open.
        let n = unsafe { libc::recv(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
        if n < 0 {
            return Err(-std::io::Error::last_os_error()
                .raw_os_error()
                .unwrap_or(libc::ENOMEM));
        }
        Ok(n as usize)
    }

    /// Send `msg` and read until the kernel's ACK (error 0) or an error reply.
    ///
    /// Takes ownership of the message bytes, mirroring `nlmsg_free` inside the
    /// C++ helper.
    pub fn send_and_wait_for_ack(&self, msg: Vec<u8>) -> Result<(), i32> {
        self.send(&msg)?;

        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let len = self.recv(&mut buf)?;
            let mut offset = 0usize;
            while offset + NLMSG_HDRLEN <= len {
                // SAFETY: the header is fully inside `buf`.
                let hdr: NlMsgHdr =
                    unsafe { std::ptr::read_unaligned(buf[offset..].as_ptr() as *const NlMsgHdr) };
                let msg_len = hdr.len as usize;
                if msg_len < NLMSG_HDRLEN || offset + msg_len > len {
                    return Err(-libc::EINVAL);
                }

                match hdr.type_ {
                    NLMSG_ERROR => {
                        // SAFETY: the error payload follows the header.
                        let err: NlMsgerr = unsafe {
                            std::ptr::read_unaligned(
                                buf[offset + NLMSG_HDRLEN..].as_ptr() as *const NlMsgerr
                            )
                        };
                        return if err.error == 0 {
                            Ok(())
                        } else {
                            Err(err.error)
                        };
                    }
                    NLMSG_DONE => return Ok(()),
                    _ => {}
                }
                offset += nlmsg_align(msg_len);
            }
        }
    }
}

impl Drop for NlSocket {
    fn drop(&mut self) {
        if self.fd >= 0 {
            // SAFETY: `fd` is owned by this socket.
            unsafe { libc::close(self.fd) };
        }
    }
}

/// Parity wrapper around the upstream free function.
pub fn nl_send_and_wait_for_ack(sock: &NlSocket, msg: Vec<u8>) -> Result<(), i32> {
    sock.send_and_wait_for_ack(msg)
}
