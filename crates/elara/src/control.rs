use std::{
    io,
    path::{Path, PathBuf},
};

use calloop::{LoopHandle, RegistrationToken};
use elara_control::{Backend, Endpoint, Failure, Hello, Source};

pub(crate) struct Startup {
    endpoint: Endpoint,
}

impl Startup {
    pub fn bind(explicit: Option<PathBuf>) -> io::Result<Self> {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        Ok(Self {
            endpoint: Endpoint::bind(runtime.as_deref(), explicit.as_deref())?,
        })
    }

    pub fn path(&self) -> &Path {
        self.endpoint.path()
    }

    pub fn register<S: 'static>(
        self,
        handle: &LoopHandle<'static, S>,
        backend: Backend,
    ) -> io::Result<RegistrationToken> {
        let session = self.endpoint.session().to_owned();
        let source = Source::new(self.endpoint)?;
        handle
            .insert_source(source, move |request, _, _| {
                if request.method != "hello" {
                    return Err(Failure::new("unknown_method", "Unknown control method"));
                }
                if !request.params.is_empty() {
                    return Err(Failure::new("invalid_params", "hello takes empty params"));
                }
                Ok(elara_control::json!(Hello {
                    protocol: 1,
                    session: session.clone(),
                    backend,
                    actions: Vec::new()
                }))
            })
            .map_err(|error| error.error.into())
    }
}
