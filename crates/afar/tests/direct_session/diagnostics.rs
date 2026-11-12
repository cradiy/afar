use std::{
    fs, io,
    os::fd::{AsFd, OwnedFd},
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, PidfdFlags, PidfdGetfdFlags, pidfd_getfd, pidfd_open},
};

pub(super) fn pending_frame_fence(pid: u32) -> io::Result<Option<(i32, OwnedFd)>> {
    let process = pidfd_open(Pid::from_raw(pid as i32).unwrap(), PidfdFlags::empty())?;
    for entry in fs::read_dir(format!("/proc/{pid}/fdinfo"))? {
        let entry = entry?;
        let info = match fs::read_to_string(entry.path()) {
            Ok(info) => info,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for line in info.lines().filter_map(|line| line.strip_prefix("tfd:")) {
            let descriptor: i32 = line.split_whitespace().next().unwrap().parse().unwrap();
            let target = match fs::read_link(format!("/proc/{pid}/fd/{descriptor}")) {
                Ok(target) => target,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if target.as_os_str() != "anon_inode:sync_file" {
                continue;
            }
            let fence = match pidfd_getfd(&process, descriptor, PidfdGetfdFlags::empty()) {
                Ok(fence) => fence,
                Err(rustix::io::Errno::BADF) => continue,
                Err(error) => return Err(error.into()),
            };
            let mut ready = [PollFd::new(&fence, PollFlags::IN)];
            if poll(&mut ready, Some(&Timespec::default()))? == 0
                && smithay::backend::renderer::sync::sync_file_result(fence.as_fd())
                    .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
            {
                return Ok(Some((descriptor, fence)));
            }
        }
    }
    Ok(None)
}

pub(super) fn process(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    let process = pidfd_open(Pid::from_raw(pid as i32).unwrap(), PidfdFlags::empty());
    if let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) {
        for task in tasks {
            let path = task.unwrap().path();
            eprintln!(
                "owned compositor thread {}: comm={:?}, wait={:?}, stack={:?}",
                path.display(),
                fs::read_to_string(path.join("comm")),
                fs::read_to_string(path.join("wchan")),
                fs::read_to_string(path.join("stack"))
            );
        }
    }
    if let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) {
        for fd in fds {
            let fd = fd.unwrap();
            if let Ok(target) = fs::read_link(fd.path()) {
                let label = target.to_string_lossy();
                if label.contains("sync_file")
                    && let Ok(process) = &process
                {
                    let descriptor = fd.file_name().to_string_lossy().parse().unwrap();
                    let status =
                        pidfd_getfd(process, descriptor, PidfdGetfdFlags::empty()).map(|fence| {
                            let mut ready = [PollFd::new(&fence, PollFlags::IN)];
                            let readiness = poll(&mut ready, Some(&Timespec::default()))
                                .map(|_| ready[0].revents());
                            let result =
                                smithay::backend::renderer::sync::sync_file_result(fence.as_fd());
                            (readiness, result)
                        });
                    eprintln!("owned compositor fence {descriptor}: {status:?}");
                }
                if label.contains("sync_file")
                    || label.contains("eventfd")
                    || label.contains("eventpoll")
                    || label.starts_with("/dev/dri/")
                {
                    eprintln!(
                        "owned compositor fd {} -> {}:\n{:?}",
                        fd.file_name().to_string_lossy(),
                        label,
                        fs::read_to_string(format!(
                            "/proc/{pid}/fdinfo/{}",
                            fd.file_name().to_string_lossy()
                        ))
                    );
                }
            }
        }
    }
}
