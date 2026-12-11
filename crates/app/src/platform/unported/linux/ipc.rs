//! Single-instance residency over a Unix domain socket in `$XDG_RUNTIME_DIR`, with an exclusive
//! `flock` lock file so a stale socket left by `SIGKILL` is replaced cleanly.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::instance::{
    Asked, QUITS_LATER, Quit, Reply, Request, SendOutcome, decode, encode, same_file,
};

const MAX_MESSAGE_BYTES: usize = 128 * 1024;

fn socket_paths() -> (PathBuf, PathBuf) {
    let profile = if cfg!(debug_assertions) { "-dbg" } else { "" };
    let portable = crate::platform::paths::portable_dir().map_or_else(String::new, |dir| {
        let key = dir.to_string_lossy();
        format!("-p{:016x}", arke_core::hash::fnv1a(key.as_bytes()))
    });
    let dir = super::runtime_dir();
    let base = format!("arke{profile}{portable}");
    (
        dir.join(format!("{base}.sock")),
        dir.join(format!("{base}.lock")),
    )
}

/// Holds the exclusive lock and bound Unix domain socket of the resident Arke process.
pub(crate) struct Listener {
    listener: UnixListener,
    sock_path: PathBuf,
    _lock_file: File,
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

fn try_lock_exclusive(file: &File) -> bool {
    // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

fn unlock(file: &File) {
    // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
    let _ = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
}

/// Whether a live resident Arke holds the instance lock, without connecting to its socket.
pub(crate) fn resident_exists() -> bool {
    let (sock_path, lock_path) = socket_paths();
    resident_exists_at(&sock_path, &lock_path)
}

fn resident_exists_at(sock_path: &Path, lock_path: &Path) -> bool {
    if !sock_path.exists() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).write(true).open(lock_path) else {
        return false;
    };
    if try_lock_exclusive(&file) {
        unlock(&file);
        false
    } else {
        true
    }
}

/// Attempts to become the resident Arke process; `None` if another live instance already holds it.
pub(crate) fn listen() -> Option<Listener> {
    let (sock_path, lock_path) = socket_paths();
    listen_at(sock_path, &lock_path)
}

fn listen_at(sock_path: PathBuf, lock_path: &Path) -> Option<Listener> {
    if let Some(parent) = lock_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .ok()?;
    let _ = std::fs::set_permissions(lock_path, std::fs::Permissions::from_mode(0o600));
    if !try_lock_exclusive(&lock_file) {
        return None;
    }
    let _ = std::fs::remove_file(&sock_path);
    let listener = UnixListener::bind(&sock_path).ok()?;
    let _ = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600));
    Some(Listener {
        listener,
        sock_path,
        _lock_file: lock_file,
    })
}

/// Serves incoming resident requests on a background thread until `listener` is dropped.
pub(crate) fn serve<R: Into<Reply>>(
    listener: Listener,
    handler: impl Fn(Request) -> R + Send + 'static,
) {
    let spawned = std::thread::Builder::new()
        .name("arke-instance-server".into())
        .spawn(move || {
            for accepted in listener.listener.incoming() {
                match accepted {
                    Ok(mut stream) => handle_client(&mut stream, &handler),
                    Err(err) => {
                        log::debug!("resident socket accept failed: {err}");
                    }
                }
            }
            drop(listener);
        });
    if let Err(err) = spawned {
        log::error!("cannot start resident service thread: {err}");
    }
}

fn handle_client<R: Into<Reply>>(stream: &mut UnixStream, handler: &impl Fn(Request) -> R) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let reply = match read_framed(stream) {
        Some(buf) => match decode(&buf) {
            Some(req) => handler(req).into(),
            None => {
                log::warn!(
                    "resident socket got an unparsable message ({} bytes)",
                    buf.len()
                );
                Reply::Status(false)
            }
        },
        None => Reply::Status(false),
    };
    let bytes = match reply {
        Reply::Status(ok) => vec![u8::from(ok)],
        Reply::Data(data) => data,
    };
    if let Err(err) = stream.write_all(&bytes) {
        log::debug!("resident socket reply failed: {err}");
    }
}

fn read_framed(stream: &mut UnixStream) -> Option<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).ok()?;
    let len = usize::try_from(u32::from_le_bytes(len_buf)).ok()?;
    if len > MAX_MESSAGE_BYTES {
        return None;
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn write_framed(stream: &mut UnixStream, payload: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(payload.len())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    stream.write_all(&len.to_le_bytes())?;
    stream.write_all(payload)?;
    let _ = stream.shutdown(Shutdown::Write);
    Ok(())
}

fn connect_to(sock_path: &Path) -> Result<UnixStream, SendOutcome> {
    match UnixStream::connect(sock_path) {
        Ok(stream) => Ok(stream),
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Err(SendOutcome::NoServer)
        }
        Err(err) => {
            log::warn!("resident socket connect failed: {err}");
            Err(SendOutcome::Failed)
        }
    }
}

/// Sends `req` to the resident Arke, waiting at most `timeout`.
pub(crate) fn send(req: &Request, timeout: Duration) -> SendOutcome {
    let (sock_path, _) = socket_paths();
    send_to(sock_path, req, timeout)
}

fn send_to(sock_path: PathBuf, req: &Request, timeout: Duration) -> SendOutcome {
    let payload = encode(req);
    let (tx, rx) = flume::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("arke-instance-client".into())
        .spawn(move || {
            let outcome = match connect_to(&sock_path) {
                Ok(mut stream) => {
                    let _ = stream.set_read_timeout(Some(timeout));
                    let _ = stream.set_write_timeout(Some(timeout));
                    if write_framed(&mut stream, &payload).is_err() {
                        SendOutcome::Failed
                    } else {
                        let mut status = [0u8; 1];
                        match stream.read_exact(&mut status) {
                            Ok(()) if status[0] == 1 => SendOutcome::Delivered,
                            _ => SendOutcome::Failed,
                        }
                    }
                }
                Err(outcome) => outcome,
            };
            let _ = tx.send(outcome);
        });
    if spawned.is_err() {
        return SendOutcome::Failed;
    }
    rx.recv_timeout(timeout).unwrap_or(SendOutcome::Failed)
}

/// Sends an integration API JSON request (`arke --api <json>`) to the resident Arke.
pub(crate) fn ask(json: &str, timeout: Duration) -> Asked {
    let (sock_path, _) = socket_paths();
    ask_at(sock_path, json, timeout)
}

fn ask_at(sock_path: PathBuf, json: &str, timeout: Duration) -> Asked {
    let payload = encode(&Request::Api(json.to_owned()));
    let (tx, rx) = flume::bounded(1);
    let spawned = std::thread::Builder::new()
        .name("arke-instance-api".into())
        .spawn(move || {
            let asked = match connect_to(&sock_path) {
                Ok(mut stream) => {
                    let _ = stream.set_read_timeout(Some(timeout));
                    let _ = stream.set_write_timeout(Some(timeout));
                    if write_framed(&mut stream, &payload).is_err() {
                        Asked::Failed
                    } else {
                        let mut reply = Vec::new();
                        match stream.read_to_end(&mut reply) {
                            Ok(_) if reply.len() > 1 => Asked::Replied(reply),
                            _ => Asked::Failed,
                        }
                    }
                }
                Err(SendOutcome::NoServer) => Asked::NoServer,
                Err(_) => Asked::Failed,
            };
            let _ = tx.send(asked);
        });
    if spawned.is_err() {
        return Asked::Failed;
    }
    rx.recv_timeout(timeout).unwrap_or(Asked::Failed)
}

fn peer_pid(stream: &UnixStream) -> Option<u32> {
    let mut cred = std::mem::MaybeUninit::<libc::ucred>::uninit();
    let mut len = libc::socklen_t::try_from(std::mem::size_of::<libc::ucred>()).ok()?;
    // SAFETY: `stream.as_raw_fd()` is a valid socket fd and `cred`/`len` match `libc::ucred`.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            cred.as_mut_ptr().cast(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: `getsockopt` returned 0, initializing `cred`.
    let pid = unsafe { cred.assume_init() }.pid;
    u32::try_from(pid).ok()
}

/// Asks the resident Arke running `exe` to quit (`arke --quit`), waiting while file ops finish.
pub(crate) fn quit_resident_of(exe: &Path, timeout: Duration) -> Quit {
    let (sock_path, lock_path) = socket_paths();
    if !resident_exists_at(&sock_path, &lock_path) {
        return Quit::Gone;
    }
    let Ok(mut stream) = connect_to(&sock_path) else {
        return Quit::Gone;
    };
    let server_pid = peer_pid(&stream);
    if let Some(pid) = server_pid
        && let Some(running_exe) = super::process_exe(pid)
        && !same_file(&running_exe, exe)
    {
        return Quit::OtherCopy(running_exe);
    }
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let payload = encode(&Request::Quit);
    if write_framed(&mut stream, &payload).is_err() {
        return Quit::StillRunning;
    }
    let mut status = [0u8; 1];
    let waits_for_ops = stream.read_exact(&mut status).is_ok() && status[0] == QUITS_LATER;
    if waits_for_ops && let Some(pid) = server_pid {
        while super::process_running(pid) {
            std::thread::sleep(Duration::from_millis(50));
        }
        return Quit::Gone;
    }
    let deadline = Instant::now() + timeout;
    while resident_exists_at(&sock_path, &lock_path) {
        if Instant::now() >= deadline {
            return Quit::StillRunning;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Quit::Gone
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_socket_ipc_round_trips_requests_and_recovers_stale_socket() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("test.sock");
        let lock = dir.path().join("test.lock");
        std::fs::write(&sock, "stale").unwrap();
        assert!(!resident_exists_at(&sock, &lock));

        let listener = listen_at(sock.clone(), &lock).expect("acquires lock over stale file");
        assert!(resident_exists_at(&sock, &lock));
        assert!(
            listen_at(sock.clone(), &lock).is_none(),
            "second listener refused"
        );

        serve(listener, |req| match req {
            Request::Api(json) => Reply::Data(format!("ok:{json}").into_bytes()),
            Request::Quit => Reply::Status(true),
            _ => Reply::Status(true),
        });

        assert_eq!(
            send_to(sock.clone(), &Request::Quit, Duration::from_secs(2)),
            SendOutcome::Delivered
        );
        assert_eq!(
            ask_at(sock, r#"{"cmd":"ping"}"#, Duration::from_secs(2)),
            Asked::Replied(br#"ok:{"cmd":"ping"}"#.to_vec())
        );
    }
}
