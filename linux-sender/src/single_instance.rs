use crate::protocol::read_bounded_line;
use std::fs;
use std::io::{BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstanceCommand {
    ShowWindow,
    CastTo(String),
    StopCast,
    Quit,
}

static SIGNAL_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_termination_signal(_sig: libc::c_int) {
    SIGNAL_STOP_REQUESTED.store(true, Ordering::SeqCst);
}

/// Installs lightweight SIGINT/SIGTERM handlers so the GUI loop can cleanly stop
/// active streams and restore PipeWire virtual audio sinks before exiting.
pub fn install_signal_handlers() {
    #[cfg(unix)]
    unsafe {
        libc::signal(
            libc::SIGINT,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
        libc::signal(
            libc::SIGTERM,
            handle_termination_signal as *const () as libc::sighandler_t,
        );
    }
}

pub fn termination_requested() -> bool {
    SIGNAL_STOP_REQUESTED.load(Ordering::SeqCst)
}

pub fn socket_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_dir() {
                return p.join("localcast.sock");
            }
        }
    }
    let uid = unsafe { libc::geteuid() };
    let fallback_dir = std::env::temp_dir().join(format!("localcast-run-{}", uid));
    let _ = fs::create_dir_all(&fallback_dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&fallback_dir, fs::Permissions::from_mode(0o700));
    }
    fallback_dir.join("localcast.sock")
}

#[cfg(target_os = "linux")]
fn peer_matches_euid(stream: &UnixStream) -> bool {
    let mut cred = libc::ucred {
        pid: 0,
        uid: u32::MAX,
        gid: u32::MAX,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    rc == 0 && cred.uid == unsafe { libc::geteuid() }
}

/// Attempts to send a command to an already-running LocalCast instance.
/// Returns `true` if a live instance accepted the command.
pub fn try_send_to_running(cmd: &InstanceCommand) -> bool {
    let path = socket_path();
    try_send_to_path(&path, cmd)
}

fn try_send_to_path(path: &Path, cmd: &InstanceCommand) -> bool {
    let Ok(mut stream) = UnixStream::connect(path) else {
        return false;
    };
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let line = encode_command(cmd);
    stream.write_all(line.as_bytes()).is_ok() && stream.flush().is_ok()
}

pub struct SingleInstanceGuard {
    path: PathBuf,
    pub rx: mpsc::Receiver<InstanceCommand>,
}

impl SingleInstanceGuard {
    /// Binds the single-instance Unix socket and starts a background command listener.
    pub fn bind() -> Option<Self> {
        let path = socket_path();
        Self::bind_at(path)
    }

    fn bind_at(path: PathBuf) -> Option<Self> {
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            use std::os::unix::fs::MetadataExt;
            let euid = unsafe { libc::geteuid() };
            if let Ok(meta) = fs::metadata(parent) {
                let is_temp_root = parent == std::env::temp_dir();
                if !is_temp_root && meta.uid() != euid {
                    log::warn!(
                        "Refusing to bind single-instance socket in directory not owned by current user: {}",
                        parent.display()
                    );
                    return None;
                }
            }
        }

        if path.exists() {
            match UnixStream::connect(&path) {
                Ok(_) => {
                    // Another live instance owns this socket.
                    return None;
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::ConnectionRefused
                        || e.kind() == std::io::ErrorKind::NotFound =>
                {
                    let _ = fs::remove_file(&path);
                }
                Err(e) => {
                    log::warn!(
                        "Existing single-instance socket {} could not be probed ({}); refusing to overwrite",
                        path.display(),
                        e
                    );
                    return None;
                }
            }
        }
        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => {
                log::warn!(
                    "Single-instance socket unavailable ({}): {}",
                    path.display(),
                    e
                );
                return None;
            }
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for conn in listener.incoming() {
                let stream = match conn {
                    Ok(s) => s,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::Interrupted
                                | std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::ConnectionAborted
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                };
                #[cfg(target_os = "linux")]
                if !peer_matches_euid(&stream) {
                    log::warn!("Rejected single-instance IPC connection from different UID");
                    continue;
                }
                let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                let mut reader = BufReader::new(stream);
                if let Ok(line) = read_bounded_line(&mut reader, 1024) {
                    if let Some(cmd) = decode_command(&line) {
                        if tx.send(cmd).is_err() {
                            break;
                        }
                    }
                }
            }
        });

        Some(Self { path, rx })
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn encode_command(cmd: &InstanceCommand) -> String {
    match cmd {
        InstanceCommand::ShowWindow => "SHOW\n".to_string(),
        InstanceCommand::CastTo(target) => format!("CAST:{}\n", target.replace(['\r', '\n'], "")),
        InstanceCommand::StopCast => "STOP\n".to_string(),
        InstanceCommand::Quit => "QUIT\n".to_string(),
    }
}

fn decode_command(line: &str) -> Option<InstanceCommand> {
    let trimmed = line.trim();
    if trimmed == "SHOW" {
        Some(InstanceCommand::ShowWindow)
    } else if trimmed == "STOP" {
        Some(InstanceCommand::StopCast)
    } else if trimmed == "QUIT" {
        Some(InstanceCommand::Quit)
    } else if let Some(rest) = trimmed.strip_prefix("CAST:") {
        let target = rest.trim();
        if !target.is_empty() {
            Some(InstanceCommand::CastTo(target.to_string()))
        } else {
            None
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn single_instance_ipc_delivers_commands() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sock =
            std::env::temp_dir().join(format!("lc-ipc-{}-{}.sock", std::process::id(), nanos));
        let guard = SingleInstanceGuard::bind_at(sock.clone()).expect("bind ipc socket");

        assert!(try_send_to_path(&sock, &InstanceCommand::ShowWindow));
        assert!(try_send_to_path(
            &sock,
            &InstanceCommand::CastTo("192.168.1.50".into())
        ));
        assert!(try_send_to_path(&sock, &InstanceCommand::StopCast));

        assert_eq!(
            guard.rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            InstanceCommand::ShowWindow
        );
        assert_eq!(
            guard.rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            InstanceCommand::CastTo("192.168.1.50".into())
        );
        assert_eq!(
            guard.rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            InstanceCommand::StopCast
        );
    }
}
