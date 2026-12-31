//! Open files on their way between processes of this computer.

use std::io::{Error, Result};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;

/// Sends data together with an open file, and tells how much of the data went.
pub fn send(to: &UnixStream, data: &[u8], file: BorrowedFd) -> Result<usize> {
    const SIZE: u32 = size_of::<libc::c_int>() as u32;
    let mut part = libc::iovec { iov_base: data.as_ptr().cast_mut().cast(), iov_len: data.len() };
    // Numbers of 8 bytes, because the header has to be aligned.
    let mut space = [0u64; 8];
    // SAFETY: zeros are a valid empty message, `space` has room for the header
    // and one number, and everything lives until the call is over.
    let sent = unsafe {
        let mut m: libc::msghdr = std::mem::zeroed();
        m.msg_iov = &raw mut part;
        m.msg_iovlen = 1;
        m.msg_control = space.as_mut_ptr().cast();
        m.msg_controllen = libc::CMSG_SPACE(SIZE) as _;
        let head = libc::CMSG_FIRSTHDR(&raw const m);
        (*head).cmsg_level = libc::SOL_SOCKET;
        (*head).cmsg_type = libc::SCM_RIGHTS;
        (*head).cmsg_len = libc::CMSG_LEN(SIZE) as _;
        libc::CMSG_DATA(head).cast::<libc::c_int>().write_unaligned(file.as_raw_fd());
        libc::sendmsg(to.as_raw_fd(), &raw const m, 0)
    };
    usize::try_from(sent).map_err(|_| Error::last_os_error())
}

/// Waits for an open file. `None`: the other side is gone and sent none.
pub fn receive(from: &UnixStream) -> Result<Option<OwnedFd>> {
    loop {
        let mut data = [0u8; 64];
        let mut part = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: data.len() };
        let mut space = [0u64; 8];
        // SAFETY: the buffers live until the call is over, and a file that came
        // along belongs to nobody else.
        let (n, file) = unsafe {
            let mut m: libc::msghdr = std::mem::zeroed();
            m.msg_iov = &raw mut part;
            m.msg_iovlen = 1;
            m.msg_control = space.as_mut_ptr().cast();
            m.msg_controllen = size_of_val(&space) as _;
            let n = libc::recvmsg(from.as_raw_fd(), &raw mut m, 0);
            let head = if n < 0 { std::ptr::null_mut() } else { libc::CMSG_FIRSTHDR(&raw const m) };
            let ours = !head.is_null() && (*head).cmsg_level == libc::SOL_SOCKET && (*head).cmsg_type == libc::SCM_RIGHTS;
            let file = ours.then(|| {
                let fd = libc::CMSG_DATA(head).cast::<libc::c_int>().read_unaligned();
                // Programs that we start later have no business with it.
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                OwnedFd::from_raw_fd(fd)
            });
            (n, file)
        };
        match (n, file) {
            (_, Some(f)) => return Ok(Some(f)),
            (0, None) => return Ok(None),
            (1.., None) => {}
            _ => {
                let e = Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek, Write};
    use std::os::fd::AsFd;

    #[test]
    fn a_file_arrives_open() {
        let path = std::env::temp_dir().join(format!("boxolotl-fd-{}", std::process::id()));
        let mut f = std::fs::File::options().create(true).truncate(true).read(true).write(true).open(&path).unwrap();
        f.write_all(b"hello").unwrap();
        f.rewind().unwrap();
        let (ours, theirs) = UnixStream::pair().unwrap();
        (&theirs).write_all(b"nothing yet").unwrap();
        assert_eq!(send(&theirs, b"x", f.as_fd()).unwrap(), 1);
        drop(theirs);
        let mut got = std::fs::File::from(receive(&ours).unwrap().unwrap());
        let mut s = String::new();
        got.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello");
        assert!(receive(&ours).unwrap().is_none());
        std::fs::remove_file(path).unwrap();
    }
}
