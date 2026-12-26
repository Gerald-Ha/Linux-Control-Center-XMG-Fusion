// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (c) 2026 Gerald Hasani

//! Process lifecycle helpers: single-instance guard and graceful shutdown
//! signal handling for package upgrades. No background threads or polling.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

static SHUTDOWN_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_shutdown_signal(_: libc::c_int) {
    SHUTDOWN_REQUESTED.store(true, Ordering::SeqCst);
}

/// Install async-signal-safe SIGTERM/SIGINT handlers. The existing 1-second
/// application tick observes the flag, unregisters the tray and quits via the
/// normal GPUI quit path.
pub fn install_signal_handlers() {
    unsafe {
        libc::signal(
            libc::SIGTERM,
            handle_shutdown_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGINT,
            handle_shutdown_signal as *const () as libc::sighandler_t,
        );
    }
}

pub fn shutdown_requested() -> bool {
    SHUTDOWN_REQUESTED.load(Ordering::SeqCst)
}

#[cfg(test)]
fn reset_shutdown_flag_for_test() {
    SHUTDOWN_REQUESTED.store(false, Ordering::SeqCst);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceError {
    AlreadyRunning,
    Io(String),
}

/// Holds an exclusive advisory flock for the lifetime of the GUI process.
/// The lock is released automatically when the process exits.
pub struct SingleInstanceGuard {
    _file: File,
}

impl SingleInstanceGuard {
    pub fn acquire(path: &Path) -> Result<Self, InstanceError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| InstanceError::Io(e.to_string()))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path)
            .map_err(|e| InstanceError::Io(e.to_string()))?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock {
                return Err(InstanceError::AlreadyRunning);
            }
            return Err(InstanceError::Io(err.to_string()));
        }
        Ok(Self { _file: file })
    }
}

pub fn default_instance_lock_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("linux-control-center-xmg.instance.lock");
    }
    let uid = unsafe { libc::geteuid() };
    std::env::temp_dir().join(format!("linux-control-center-xmg-{uid}.instance.lock"))
}

pub fn acquire_single_instance() -> Result<SingleInstanceGuard, InstanceError> {
    SingleInstanceGuard::acquire(&default_instance_lock_path())
}

/// Per-user Unix socket used by a manual second launch to activate the
/// already-running (possibly tray-hidden/headless) instance instead of
/// spawning a duplicate or silently failing.
pub fn default_activation_socket_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return PathBuf::from(dir).join("linux-control-center-xmg.activate.sock");
    }
    let uid = unsafe { libc::geteuid() };
    std::env::temp_dir().join(format!("linux-control-center-xmg-{uid}.activate.sock"))
}

pub struct ActivationServer {
    path: PathBuf,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for ActivationServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wake the blocking accept() so the listener thread can exit cleanly.
        if let Ok(mut stream) = UnixStream::connect(&self.path) {
            let _ = stream.write_all(b"stop\n");
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn start_activation_listener() -> io::Result<(ActivationServer, async_channel::Receiver<()>)> {
    let path = default_activation_socket_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let (tx, rx) = async_channel::unbounded();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let handle = std::thread::Builder::new()
        .name("lcc-activation-listener".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if stop_thread.load(Ordering::SeqCst) {
                    break;
                }
                match stream {
                    Ok(_conn) => {
                        let _ = tx.send_blocking(());
                    }
                    Err(_) => {
                        if stop_thread.load(Ordering::SeqCst) {
                            break;
                        }
                    }
                }
            }
        })?;
    Ok((
        ActivationServer {
            path,
            stop,
            handle: Some(handle),
        },
        rx,
    ))
}

pub fn request_activation() -> io::Result<()> {
    let path = default_activation_socket_path();
    let mut last_err = None;
    for _ in 0..20 {
        match UnixStream::connect(&path) {
            Ok(mut stream) => {
                stream.set_write_timeout(Some(Duration::from_millis(500)))?;
                stream.write_all(b"open\n")?;
                stream.flush()?;
                return Ok(());
            }
            Err(e) => {
                last_err = Some(e);
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("activation socket unavailable")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_instance_lock_rejects_second_and_releases_on_drop() {
        let dir =
            std::env::temp_dir().join(format!("lcc-single-instance-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("instance.lock");
        let first = SingleInstanceGuard::acquire(&path).expect("first lock");
        assert_eq!(
            SingleInstanceGuard::acquire(&path).err(),
            Some(InstanceError::AlreadyRunning)
        );
        drop(first);
        let second = SingleInstanceGuard::acquire(&path).expect("lock after release");
        drop(second);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn activation_socket_roundtrip_and_cleanup() {
        let dir = std::env::temp_dir().join(format!("lcc-activation-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        unsafe {
            std::env::set_var("XDG_RUNTIME_DIR", &dir);
        }
        let (server, rx) = start_activation_listener().expect("listener binds");
        request_activation().expect("activation request connects");
        assert!(rx.recv_blocking().is_ok(), "activation event delivered");
        // A second request is not silently lost either.
        request_activation().expect("second activation connects");
        assert!(rx.recv_blocking().is_ok());
        let sock = default_activation_socket_path();
        assert!(sock.exists());
        drop(server);
        assert!(!sock.exists(), "socket removed on shutdown");
        unsafe {
            std::env::remove_var("XDG_RUNTIME_DIR");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signal_handler_sets_shutdown_flag() {
        reset_shutdown_flag_for_test();
        assert!(!shutdown_requested());
        handle_shutdown_signal(libc::SIGTERM);
        assert!(shutdown_requested());
        reset_shutdown_flag_for_test();
        assert!(!shutdown_requested());
    }
}
