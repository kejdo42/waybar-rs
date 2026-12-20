// scoped_fd.hpp — owning file descriptor.

use std::io;
use std::os::unix::io::RawFd;

pub struct ScopedFd {
    fd: RawFd,
}

impl ScopedFd {
    pub fn new(fd: RawFd) -> Self {
        Self { fd }
    }

    pub fn get(&self) -> RawFd {
        self.fd
    }

    pub fn reset(&mut self, fd: RawFd) {
        if self.fd != -1 {
            // SAFETY: `self.fd` is an open descriptor owned by this wrapper
            // and is replaced immediately afterwards, so it is closed once.
            unsafe {
                libc::close(self.fd);
            }
        }
        self.fd = fd;
    }

    pub fn release(&mut self) -> RawFd {
        let fd = self.fd;
        self.fd = -1;
        fd
    }

    /// Close now and return the OS error, if any.
    pub fn close(&mut self) -> io::Result<()> {
        if self.fd == -1 {
            return Ok(());
        }
        let fd = self.fd;
        self.fd = -1;
        // SAFETY: `fd` was taken from `self.fd` above, which is now -1, so
        // this wrapper no longer owns it and closes it exactly once.
        let r = unsafe { libc::close(fd) };
        if r == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

impl Default for ScopedFd {
    fn default() -> Self {
        Self::new(-1)
    }
}

impl Drop for ScopedFd {
    fn drop(&mut self) {
        if self.fd != -1 {
            // SAFETY: `self.fd` is a non-negative descriptor owned by this
            // wrapper and has not been closed or released yet.
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

impl From<RawFd> for ScopedFd {
    fn from(fd: RawFd) -> Self {
        Self::new(fd)
    }
}

impl std::os::unix::io::AsRawFd for ScopedFd {
    fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}
