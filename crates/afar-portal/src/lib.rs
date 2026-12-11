mod capture;
mod picker;
mod screenshot;
mod selector;
mod service;
mod stream;
mod video;

pub use capture::{Source, SourceTarget};
pub use picker::pick_color;
pub use screenshot::{encode_argb8888_png, path_to_file_uri, sample_argb8888_pixel};
pub use service::serve;
pub use stream::wayland_socket;
pub use stream::{PendingStream, RunningStream, discover};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
