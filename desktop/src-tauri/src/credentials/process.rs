//! Darwin's suspended spawn is atomic with image loading. No guest instructions
//! (including a fork inheriting stdin) run before the host authorizes the image.
//! Stable std::process has neither this spawn flag nor a Child adoption API.
use std::ffi::{CString, OsStr};
use std::io::{self, PipeReader, PipeWriter};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, Command, ExitStatus};
use std::ptr;

/// Keep the existing monitor and tunnel lifecycle while owning precisely one
/// waitpid handle for the separately spawned helper.
pub(crate) enum ManagedChild {
    Tunnel(Child),
    Helper(Helper),
}

impl ManagedChild {
    pub(crate) fn id(&self) -> u32 {
        match self {
            Self::Tunnel(child) => child.id(),
            Self::Helper(helper) => helper.pid.unsigned_abs(),
        }
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Self::Tunnel(child) => child.try_wait(),
            Self::Helper(helper) => helper.wait(libc::WNOHANG),
        }
    }

    pub(crate) fn kill(&mut self) -> io::Result<()> {
        match self {
            Self::Tunnel(child) => child.kill(),
            Self::Helper(helper) => helper.signal(libc::SIGKILL),
        }
    }
}

pub(crate) struct Helper {
    pid: libc::pid_t,
    reaped: bool,
}

impl Helper {
    fn signal(&self, signal: libc::c_int) -> io::Result<()> {
        if self.reaped {
            return Err(io::ErrorKind::NotFound.into());
        }
        // SAFETY: only a positive PID returned by spawn, never a process group.
        // The unique owner cannot race another wait on the same child.
        if unsafe { libc::kill(self.pid, signal) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn wait(&mut self, flags: libc::c_int) -> io::Result<Option<ExitStatus>> {
        if self.reaped {
            return Err(io::ErrorKind::NotFound.into());
        }
        loop {
            let mut status = 0;
            // SAFETY: positive owned PID and a live, writable status slot.
            let result = unsafe { libc::waitpid(self.pid, &mut status, flags) };
            if result > 0 {
                self.reaped = true;
                return Ok(Some(ExitStatus::from_raw(status)));
            }
            if result == 0 {
                return Ok(None);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ECHILD) {
                self.reaped = true;
            }
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Also runs on failed validation, failed handoff and failed SIGCONT.
        if !self.reaped {
            let _ = self.signal(libc::SIGKILL);
            let _ = self.wait(0);
        }
    }
}

pub(super) struct Suspended {
    helper: Helper,
    stdin: PipeWriter,
    stdout: PipeReader,
    stderr: PipeReader,
}

impl Suspended {
    pub(super) fn pid(&self) -> libc::pid_t {
        self.helper.pid
    }

    pub(super) fn resume(self) -> io::Result<(ManagedChild, PipeWriter, PipeReader, PipeReader)> {
        self.helper.signal(libc::SIGCONT)?;
        Ok((
            ManagedChild::Helper(self.helper),
            self.stdin,
            self.stdout,
            self.stderr,
        ))
    }
}

fn checked(code: libc::c_int) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

struct SpawnHandles {
    attrs: libc::posix_spawnattr_t,
    actions: libc::posix_spawn_file_actions_t,
}

impl SpawnHandles {
    fn new() -> io::Result<Self> {
        let mut attrs = ptr::null_mut();
        let mut actions = ptr::null_mut();
        // SAFETY: Darwin initializes two independent, writable opaque handles.
        // A successful init is paired with exactly one destroy, including the
        // case in which initialization of the second handle fails.
        unsafe {
            checked(libc::posix_spawnattr_init(&mut attrs))?;
            if let Err(err) = checked(libc::posix_spawn_file_actions_init(&mut actions)) {
                libc::posix_spawnattr_destroy(&mut attrs);
                return Err(err);
            }
        }
        Ok(Self { attrs, actions })
    }
}

impl Drop for SpawnHandles {
    fn drop(&mut self) {
        // SAFETY: only fully initialized, uniquely owned native handles reach Drop.
        unsafe {
            libc::posix_spawn_file_actions_destroy(&mut self.actions);
            libc::posix_spawnattr_destroy(&mut self.attrs);
        }
    }
}

fn c_string(value: &OsStr) -> io::Result<CString> {
    CString::new(value.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

fn pointers(values: &[CString]) -> Vec<*mut libc::c_char> {
    values
        .iter()
        .map(|value| value.as_ptr().cast_mut())
        .chain([ptr::null_mut()])
        .collect()
}

pub(super) fn spawn(command: &Command) -> io::Result<Suspended> {
    let args = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(c_string)
        .collect::<io::Result<Vec<_>>>()?;
    // Use only the explicitly selected environment, never the caller's environ.
    let env = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                let mut entry = key.to_owned();
                entry.push("=");
                entry.push(value);
                c_string(&entry)
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    let argv = pointers(&args);
    let envp = pointers(&env);
    let (input, stdin) = io::pipe()?;
    let (stdout, output) = io::pipe()?;
    let (stderr, error) = io::pipe()?;
    let mut handles = SpawnHandles::new()?;
    let flags = libc::c_short::try_from(
        libc::POSIX_SPAWN_START_SUSPENDED
            | libc::POSIX_SPAWN_CLOEXEC_DEFAULT
            | libc::POSIX_SPAWN_SETSIGMASK,
    )
    .map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut pid = 0;
    let mut mask = 0;
    // SAFETY: initialized handles and an empty Darwin signal mask. Pipe ends
    // remain owned and open for the whole call. No dup2 destination overwrites
    // another source. CLOEXEC_DEFAULT permits only the three explicit mappings.
    // argv/envp are null-terminated vectors of live, NUL-terminated CStrings.
    // POSIX specifies the pointed-to strings are not modified by posix_spawn.
    unsafe {
        checked(libc::posix_spawnattr_setflags(&mut handles.attrs, flags))?;
        if libc::sigemptyset(&mut mask) != 0 {
            return Err(io::Error::last_os_error());
        }
        checked(libc::posix_spawnattr_setsigmask(&mut handles.attrs, &mask))?;
        for (source, target) in [
            (input.as_raw_fd(), libc::STDIN_FILENO),
            (output.as_raw_fd(), libc::STDOUT_FILENO),
            (error.as_raw_fd(), libc::STDERR_FILENO),
        ] {
            if source <= libc::STDERR_FILENO {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            checked(libc::posix_spawn_file_actions_adddup2(
                &mut handles.actions,
                source,
                target,
            ))?;
        }
        checked(libc::posix_spawn(
            &mut pid,
            args[0].as_ptr(),
            &handles.actions,
            &handles.attrs,
            argv.as_ptr(),
            envp.as_ptr(),
        ))?;
    }
    if pid <= 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Suspended {
        helper: Helper { pid, reaped: false },
        stdin,
        stdout,
        stderr,
    })
}
