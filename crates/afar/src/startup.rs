use std::path::PathBuf;

pub(crate) struct SessionOptions {
    pub socket: PathBuf,
    pub xwayland: bool,
    pub configuration: crate::config::Startup,
    pub control: crate::control::Startup,
}
