use std::fs;

pub(super) fn process(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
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
