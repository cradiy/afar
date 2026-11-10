use std::{
    io,
    os::{
        fd::OwnedFd,
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
};

use elara_core::wayland::WaylandServer;
use rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};

#[derive(Clone, Copy)]
pub(super) enum ServiceKind {
    InputMethod,
    Shell,
}

impl ServiceKind {
    fn name(self) -> &'static str {
        match self {
            Self::InputMethod => "input method",
            Self::Shell => "shell",
        }
    }
}

pub(super) struct DesktopService {
    kind: ServiceKind,
    child: Option<Child>,
}

impl DesktopService {
    /// Spawn before the session masks termination signals or creates workers.
    pub(super) fn spawn(
        server: &mut WaylandServer,
        executable: &Path,
        kind: ServiceKind,
        control_socket: &Path,
    ) -> io::Result<(Self, OwnedFd)> {
        let (server_socket, socket) = UnixStream::pair()?;
        match kind {
            ServiceKind::InputMethod => server.insert_input_method_client(server_socket),
            ServiceKind::Shell => server.insert_shell_client(server_socket),
        }?;
        let child = Command::new(executable)
            // Command installs stdin without a process-wide CLOEXEC exception.
            .stdin(Stdio::from(OwnedFd::from(socket)))
            .stdout(Stdio::from(io::stderr()))
            .env("WAYLAND_SOCKET", "0")
            .env("ELARA_CONTROL_SOCKET", control_socket)
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .process_group(0)
            .spawn()
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("start {} {}: {error}", kind.name(), executable.display()),
                )
            })?;
        let process = Self {
            kind,
            child: Some(child),
        };
        let pid = Pid::from_raw(process.child.as_ref().unwrap().id() as i32).unwrap();
        let fd = pidfd_open(pid, PidfdFlags::empty())?;
        Ok((process, fd))
    }

    pub(super) fn stop(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        // Keep the leader unreaped until its engine processes have been stopped.
        let group = Pid::from_raw(child.id() as i32).unwrap();
        match kill_process_group(group, Signal::KILL) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => (),
            Err(error) => return Err(error.into()),
        }
        let status = child.wait()?;
        self.child = None;
        Ok(Some(status))
    }
}

impl Drop for DesktopService {
    fn drop(&mut self) {
        if let Err(error) = self.stop() {
            log::error!("stop {}: {error}", self.kind.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

    use calloop::{EventLoop, Interest, Mode, PostAction, generic::Generic};
    use rustix::event::{PollFd, PollFlags, Timespec, poll};

    use super::*;

    #[test]
    fn service_exit_reaps_the_leader_and_stops_its_engine() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("input-method");
        fs::write(
            &executable,
            "#!/bin/sh\n\
             test \"$WAYLAND_SOCKET\" = 0 || exit 1\n\
             test -S /proc/$$/fd/0 || exit 2\n\
             test -z \"${DISPLAY+x}${WAYLAND_DISPLAY+x}\" || exit 3\n\
             printf '%s' \"$ELARA_CONTROL_SOCKET\" > \"$0.control\"\n\
             sleep 60 &\n\
             echo $! > \"$0.engine\"\n\
             exit 23\n",
        )
        .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut server = WaylandServer::new().unwrap();
        let (mut process, fd) = DesktopService::spawn(
            &mut server,
            &executable,
            ServiceKind::InputMethod,
            &directory.path().join("control.sock"),
        )
        .unwrap();
        let mut event_loop = EventLoop::<DesktopService>::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(
                Generic::new(fd, Interest::READ, Mode::Level),
                |_, _, process| {
                    assert_eq!(process.stop()?.unwrap().code(), Some(23));
                    Ok(PostAction::Remove)
                },
            )
            .unwrap();
        event_loop
            .dispatch(Duration::from_secs(2), &mut process)
            .unwrap();
        assert_eq!(
            fs::read_to_string(executable.with_extension("control")).unwrap(),
            directory.path().join("control.sock").to_str().unwrap()
        );
        assert!(
            process.child.is_none(),
            "pidfd must report the service exit"
        );
        let engine: i32 = fs::read_to_string(directory.path().join("input-method.engine"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        match pidfd_open(Pid::from_raw(engine).unwrap(), PidfdFlags::empty()) {
            Ok(fd) => {
                let mut descriptors = [PollFd::new(&fd, PollFlags::IN)];
                let timeout = Timespec {
                    tv_sec: 2,
                    tv_nsec: 0,
                };
                assert_eq!(
                    poll(&mut descriptors, Some(&timeout)).unwrap(),
                    1,
                    "an engine must not outlive its owned service"
                );
            }
            Err(rustix::io::Errno::SRCH) => (),
            Err(error) => panic!("engine pidfd: {error}"),
        }
    }

    #[test]
    fn startup_teardown_kills_and_reaps_an_unfinished_service() {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("input-method");
        fs::write(&executable, "#!/bin/sh\nexec sleep 60\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let mut server = WaylandServer::new().unwrap();
        let (process, fd) = DesktopService::spawn(
            &mut server,
            &executable,
            ServiceKind::InputMethod,
            &directory.path().join("control.sock"),
        )
        .unwrap();
        let pid = Pid::from_raw(process.child.as_ref().unwrap().id() as i32).unwrap();
        drop(process);
        let mut descriptors = [PollFd::new(&fd, PollFlags::IN)];
        assert_eq!(
            poll(&mut descriptors, Some(&Timespec::default())).unwrap(),
            1
        );
        assert!(
            matches!(
                rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
                Err(rustix::io::Errno::CHILD)
            ),
            "teardown must reap the owned child, not leave a zombie"
        );
    }
}
