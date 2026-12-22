//! Private Unix socket pairs. No pathname, listener or rendezvous.
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use tokio::process::{Child, Command};

/// Only meaningful in the provider process. Never a persistent scope identifier.
pub const USP_FD: &str = "BDP_USP_FD";
pub const UDS_BASE: &str = "http://uds.invalid";
pub const USP_BASE: &str = "http://usp.invalid";

pub(crate) fn launch(mut command: Command) -> io::Result<(Child, tokio::net::UnixStream)> {
    let (parent, peer) = UnixStream::pair()?;
    parent.set_nonblocking(true)?;
    let parent = tokio::net::UnixStream::from_std(parent)?;
    let fd = peer.as_raw_fd();
    if fd < 3 {
        return Err(io::Error::other("pipe: requires open standard descriptors"));
    }
    command.env(USP_FD, fd.to_string()).kill_on_drop(true);
    // SAFETY: only async-signal-safe fcntl in the forked process. Move the
    // endpoint into the hook so the descriptor remains valid until exec.
    // Both ends stay close-on-exec in the parent, including during other spawns.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(peer.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    Ok((child, parent))
}

/// Adopt the launcher's connected Unix stream. The inherited number is
/// untrusted. Duplicate into an owned fd before constructing a Rust handle.
pub fn inherited_socket() -> io::Result<UnixStream> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "BDP_USP_FD must name an inherited connected Unix stream",
        )
    };
    let fd = std::env::var(USP_FD)
        .ok()
        .and_then(|s| s.parse::<RawFd>().ok())
        .filter(|n| *n >= 3)
        .ok_or_else(invalid)?;
    // SAFETY: fcntl checks validity. Only the fresh duplicate is owned by
    // Rust. The launch descriptor remains reserved until process exit and
    // cannot be adopted a second time or inherited across another exec.
    let stream = unsafe {
        if libc::fcntl(fd, libc::F_GETFD) != 0 {
            return Err(invalid());
        }
        let owned = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3);
        if owned < 0 {
            return Err(io::Error::last_os_error());
        }
        let stream = UnixStream::from_raw_fd(owned);
        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut kind: libc::c_int = 0;
        let mut len = std::mem::size_of_val(&kind) as libc::socklen_t;
        if libc::getsockopt(
            owned,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&mut kind as *mut libc::c_int).cast(),
            &mut len,
        ) < 0
            || kind != libc::SOCK_STREAM
        {
            return Err(invalid());
        }
        stream
    };
    stream.peer_addr().map_err(|_| invalid())?;
    stream.set_nonblocking(true)?;
    Ok(stream)
}
