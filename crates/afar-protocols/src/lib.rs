//! Bindings for the MIT-licensed KDE AppMenu protocol.
//! Source: <https://github.com/KDE/plasma-wayland-protocols/blob/master/src/protocols/appmenu.xml>.

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case
)]
#[allow(unused_imports, clippy::all)]
pub mod appmenu {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/appmenu.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/appmenu.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/appmenu.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/appmenu.xml");
    }
}
