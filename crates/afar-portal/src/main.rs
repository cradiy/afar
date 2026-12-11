use clap::Parser;

#[derive(Parser)]
#[command(about = "ScreenCast and Screenshot portal backend using standard Wayland protocols")]
struct Options {
    /// Override the session's WAYLAND_DISPLAY socket.
    #[arg(long)]
    wayland_socket: Option<std::path::PathBuf>,
    /// Use this Access portal D-Bus service, for example a Shell-provided selector.
    /// Otherwise use the Access provider selected by portals.conf.
    #[arg(long)]
    access_backend: Option<String>,
}
fn main() -> afar_portal::Result<()> {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,afar_portal=info"),
    )
    .init();
    let options = Options::parse();
    let path = options
        .wayland_socket
        .map(Ok)
        .unwrap_or_else(afar_portal::wayland_socket)?;
    futures_lite::future::block_on(afar_portal::serve(path, options.access_backend))
}
