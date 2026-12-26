//! Cross-platform interactive pseudo-terminal pool for CLI-driven coding agents (such as `claude`).
//!
//! On macOS, Linux, and Android hosts, each session runs on an owned POSIX PTY whose output is drained in the
//! background so terminal buffers never stall, while prompts and control keys (`Esc`) are written through a duplicated
//! descriptor. Non-Unix or client-only targets compile to a lightweight no-op stub.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::agents::AgentError;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
use std::{
    ffi::CStr,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::Stdio,
    sync::Arc,
};

struct SessionPty {
    pid: u32,
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
    writer: File,
    folder: String,
    mode: Option<String>,
}

#[derive(Default)]
struct PoolState {
    sessions: HashMap<String, SessionPty>,
    watched: HashMap<String, bool>,
}

#[derive(Default)]
pub struct PtyPool {
    state: Mutex<PoolState>,
}

impl PtyPool {
    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn pids(&self) -> HashMap<String, u32> {
        self.lock().sessions.iter().map(|(id, s)| (id.clone(), s.pid)).collect()
    }

    pub fn pid_of(&self, id: &str) -> Option<u32> {
        self.lock().sessions.get(id).map(|s| s.pid)
    }

    pub fn contains(&self, id: &str) -> bool {
        self.lock().sessions.contains_key(id)
    }

    pub fn launch_info(&self, id: &str) -> Option<(String, Option<String>)> {
        self.lock().sessions.get(id).map(|s| (s.folder.clone(), s.mode.clone()))
    }

    pub fn set_watched(&self, id: &str, watched: bool) {
        self.lock().watched.insert(id.to_owned(), watched);
    }

    /// Newly spawned sessions count as watched until a client opens and leaves them.
    pub fn is_watched(&self, id: &str) -> bool {
        self.lock().watched.get(id).copied().unwrap_or(true)
    }

    /// Spawns `program` inside an interactive login shell PTY in `folder`.
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
    pub fn spawn(
        self: &Arc<Self>,
        id: &str,
        folder: &str,
        mode: Option<String>,
        program: &str,
        args: &[String],
    ) -> Result<u32, AgentError> {
        if self.contains(id) {
            return Err(AgentError::ActionFailed(format!("{program} is already running this session")));
        }
        let (master, slave) = open_pty_pair()?;
        let writer_fd = dup_cloexec(&master)?;
        let slave_out = dup_cloexec(&slave)?;
        let slave_err = dup_cloexec(&slave)?;

        let shell = login_shell();
        let script = format!("exec {program} \"$@\"");
        let mut std_cmd = std::process::Command::new(&shell);
        std_cmd
            .args(["-l", "-c", &script, program])
            .args(args)
            .current_dir(folder)
            .env("TERM", "xterm-256color")
            .env("SHELL", &shell)
            .stdin(Stdio::from(slave))
            .stdout(Stdio::from(slave_out))
            .stderr(Stdio::from(slave_err));
        if std::env::var_os("PATH").is_none() {
            std_cmd.env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin");
        }

        // SAFETY: Runs in the forked child before exec, calling only async-signal-safe POSIX functions to restore
        // default signal dispositions (hosts such as PinnaceHost ignore SIGTERM), clear the signal mask, start a new
        // session, and attach stdin's slave PTY as the controlling terminal.
        unsafe {
            std_cmd.pre_exec(|| {
                for sig in [
                    libc::SIGINT,
                    libc::SIGTERM,
                    libc::SIGHUP,
                    libc::SIGQUIT,
                    libc::SIGPIPE,
                    libc::SIGALRM,
                    libc::SIGCHLD,
                ] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                let mut empty: libc::sigset_t = std::mem::zeroed();
                libc::sigemptyset(&mut empty);
                libc::pthread_sigmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                let _ = libc::ioctl(0, libc::TIOCSCTTY as _, 0);
                Ok(())
            });
        }

        let mut child = tokio::process::Command::from(std_cmd)
            .spawn()
            .map_err(|err| AgentError::ActionFailed(format!("Couldn't start {program}: {err}")))?;
        let pid = child
            .id()
            .ok_or_else(|| AgentError::ActionFailed(format!("{program} exited immediately")))?;

        self.lock().sessions.insert(
            id.to_owned(),
            SessionPty {
                pid,
                writer: File::from(writer_fd),
                folder: folder.to_owned(),
                mode,
            },
        );

        let _ = std::thread::Builder::new().name("pinnace-pty-drain".into()).spawn(move || {
            let mut reader = File::from(master);
            let mut buf = [0u8; 4096];
            while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
        });

        let pool = Arc::clone(self);
        let session_id = id.to_owned();
        tokio::spawn(async move {
            let _ = child.wait().await;
            let mut state = pool.lock();
            if state.sessions.get(&session_id).is_some_and(|s| s.pid == pid) {
                state.sessions.remove(&session_id);
            }
        });

        Ok(pid)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    pub fn spawn(
        self: &std::sync::Arc<Self>,
        _id: &str,
        _folder: &str,
        _mode: Option<String>,
        _program: &str,
        _args: &[String],
    ) -> Result<u32, AgentError> {
        Err(AgentError::ReadOnly)
    }

    pub fn write(&self, id: &str, text: &str) -> Result<(), AgentError> {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
        {
            let mut writer = {
                let state = self.lock();
                let session = state.sessions.get(id).ok_or(AgentError::ReadOnly)?;
                session
                    .writer
                    .try_clone()
                    .map_err(|_| AgentError::ActionFailed("Terminal has closed".into()))?
            };
            writer
                .write_all(text.as_bytes())
                .map_err(|_| AgentError::ActionFailed("Terminal has closed".into()))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
        {
            let _ = (id, text);
            Err(AgentError::ReadOnly)
        }
    }

    pub fn stop(&self, id: &str) {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
        if let Some(pid) = self.pid_of(id) {
            let _ = crate::agents::signal_process(pid, false);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
        let _ = id;
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
static PTS_LOCK: Mutex<()> = Mutex::new(());

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn open_pty_pair() -> Result<(OwnedFd, OwnedFd), AgentError> {
    let fail = || AgentError::ActionFailed("Couldn't open a pseudo-terminal".into());
    // SAFETY: Standard POSIX PTY allocation; descriptors are immediately wrapped in `OwnedFd` so error paths close them.
    unsafe {
        let raw_master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
        if raw_master < 0 {
            return Err(fail());
        }
        let master = OwnedFd::from_raw_fd(raw_master);
        let _ = libc::fcntl(raw_master, libc::F_SETFD, libc::FD_CLOEXEC);
        if libc::grantpt(raw_master) != 0 || libc::unlockpt(raw_master) != 0 {
            return Err(fail());
        }
        let raw_slave = {
            let _guard = PTS_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
            let name = libc::ptsname(raw_master);
            if name.is_null() {
                return Err(fail());
            }
            let cstr = CStr::from_ptr(name);
            libc::open(cstr.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC)
        };
        if raw_slave < 0 {
            return Err(fail());
        }
        let slave = OwnedFd::from_raw_fd(raw_slave);
        let _ = libc::fcntl(raw_slave, libc::F_SETFD, libc::FD_CLOEXEC);
        let size = libc::winsize { ws_row: 40, ws_col: 120, ws_xpixel: 0, ws_ypixel: 0 };
        let _ = libc::ioctl(raw_master, libc::TIOCSWINSZ as _, &size);
        Ok((master, slave))
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn dup_cloexec(fd: &OwnedFd) -> Result<OwnedFd, AgentError> {
    use std::os::fd::AsRawFd;
    // SAFETY: `F_DUPFD_CLOEXEC` duplicates a valid open descriptor and sets `FD_CLOEXEC` atomically.
    unsafe {
        let duped = libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0);
        if duped < 0 {
            return Err(AgentError::ActionFailed("Couldn't duplicate PTY descriptor".into()));
        }
        Ok(OwnedFd::from_raw_fd(duped))
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
fn login_shell() -> String {
    if let Ok(shell) = std::env::var("SHELL")
        && Path::new(&shell).is_file()
    {
        return shell;
    }
    if Path::new("/bin/zsh").is_file() {
        "/bin/zsh".into()
    } else {
        "/bin/sh".into()
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test]
    async fn pty_pool_spawns_writes_and_reaps_process() {
        let pool = Arc::new(PtyPool::default());
        let pid = pool
            .spawn("s1", "/tmp", Some("plan".into()), "cat", &[])
            .expect("spawns cat on a PTY");
        assert_eq!(pool.pid_of("s1"), Some(pid));
        assert_eq!(pool.launch_info("s1"), Some(("/tmp".into(), Some("plan".into()))));
        pool.write("s1", "hello\n").expect("writes into PTY");
        pool.stop("s1");
        for _ in 0..50 {
            if !pool.contains("s1") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("PTY session was not reaped after stop");
    }
}
