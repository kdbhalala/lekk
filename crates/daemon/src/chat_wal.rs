//! FSEvents can miss writes to an open SQLite WAL. Watch the vnode until the
//! writer closes it, and watch its directory so a replacement is picked up.

use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    path::Path,
    ptr, thread,
};

fn event(fd: RawFd, filter: i16, notes: u32) -> libc::kevent {
    libc::kevent {
        ident: fd as _,
        filter,
        flags: libc::EV_ADD | libc::EV_CLEAR,
        fflags: notes,
        data: 0,
        udata: ptr::null_mut(),
    }
}

fn register(queue: RawFd, change: libc::kevent) -> io::Result<()> {
    // The kernel copies the change before returning.
    if unsafe { libc::kevent(queue, &change, 1, ptr::null_mut(), 0, ptr::null()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn watch(db: &Path, changed: impl Fn() + Send + 'static) -> io::Result<UnixStream> {
    let dir = File::open(db.parent().ok_or(io::ErrorKind::NotFound)?)?;
    let path = db.with_extension("db-wal");
    let (stop, wake) = UnixStream::pair()?;
    // Own the queue so all vnode watches are released when the thread exits.
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let queue = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    register(fd, event(wake.as_raw_fd(), libc::EVFILT_READ, 0))?;
    register(
        fd,
        event(dir.as_raw_fd(), libc::EVFILT_VNODE, libc::NOTE_WRITE),
    )?;

    let open_wal = move || {
        let file = File::open(&path).ok()?;
        let notes = libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_DELETE | libc::NOTE_RENAME;
        register(fd, event(file.as_raw_fd(), libc::EVFILT_VNODE, notes)).ok()?;
        Some(file)
    };
    let mut wal = open_wal();
    thread::Builder::new().spawn(move || {
        let _keep_open = (queue, dir);
        loop {
            let mut ready = event(0, 0, 0);
            // A null timeout blocks until a vnode changes or the stop socket closes.
            let count = unsafe { libc::kevent(fd, ptr::null(), 0, &mut ready, 1, ptr::null()) };
            if count < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                break;
            }
            if ready.ident == wake.as_raw_fd() as usize {
                break;
            }
            if ready.fflags & (libc::NOTE_DELETE | libc::NOTE_RENAME) != 0 {
                wal = None;
            }
            if wal.is_none() {
                wal = open_wal();
            }
            changed();
        }
    })?;
    Ok(stop)
}
