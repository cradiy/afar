use std::{
    fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
};

use rustix::{net::sockopt::socket_peercred, process::geteuid};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity(u64, u64);

impl Identity {
    fn at(path: &Path) -> io::Result<Self> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(Self(metadata.dev(), metadata.ino()))
    }
}

struct Directory {
    path: PathBuf,
    identity: Identity,
}

impl Drop for Directory {
    fn drop(&mut self) {
        if Identity::at(&self.path).ok() == Some(self.identity)
            && let Err(error) = fs::remove_dir(&self.path)
        {
            log::warn!("Remove control directory {}: {error}", self.path.display());
        }
    }
}

/// Owns one listener and the filesystem entries created for it.
pub struct Endpoint {
    pub(crate) listener: UnixListener,
    path: PathBuf,
    session: String,
    identity: Identity,
    _directory: Option<Directory>,
}

impl Endpoint {
    pub fn bind(runtime: Option<&Path>, explicit: Option<&Path>) -> io::Result<Self> {
        if explicit.is_some_and(|path| !path.is_absolute())
            || (explicit.is_none() && runtime.is_some_and(|path| !path.is_absolute()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "control socket paths must be absolute",
            ));
        }
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let session: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let directory = if explicit.is_none() {
            let runtime = runtime.ok_or_else(|| {
                io::Error::other("XDG_RUNTIME_DIR is required for the control endpoint")
            })?;
            let path = runtime.join(format!("elara-{session}"));
            fs::DirBuilder::new().mode(0o700).create(&path)?;
            Some(Directory {
                identity: Identity::at(&path)?,
                path,
            })
        } else {
            None
        };
        let path = explicit
            .map(Path::to_path_buf)
            .unwrap_or_else(|| directory.as_ref().unwrap().path.join("control.sock"));
        let listener = UnixListener::bind(&path)?;
        let endpoint = Self {
            listener,
            session,
            identity: Identity::at(&path)?,
            path,
            _directory: directory,
        };
        fs::set_permissions(&endpoint.path, fs::Permissions::from_mode(0o600))?;
        endpoint.listener.set_nonblocking(true)?;
        // The listener is not dispatched until permissions and admission are ready.
        Ok(endpoint)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn session(&self) -> &str {
        &self.session
    }

    pub(crate) fn accept(&self) -> io::Result<Option<UnixStream>> {
        let stream = match self.listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error),
        };
        if socket_peercred(&stream)?.uid != geteuid() {
            return Ok(None);
        }
        stream.set_nonblocking(true)?;
        Ok(Some(stream))
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if Identity::at(&self.path).ok() == Some(self.identity)
            && let Err(error) = fs::remove_file(&self.path)
        {
            log::warn!("Remove control socket {}: {error}", self.path.display());
        }
    }
}
