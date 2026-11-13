mod capture;
mod selector;
mod service;
mod stream;
mod video;

pub use capture::{Source, SourceTarget};
pub use service::serve;
pub use stream::wayland_socket;
pub use stream::{PendingStream, RunningStream, discover};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
