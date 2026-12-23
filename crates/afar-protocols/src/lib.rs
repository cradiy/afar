//! Wayland protocol bindings for Afar.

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

#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports,
    clippy::all
)]
pub mod afar_appmenu {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_protocols::xdg::shell::server::*;
        use wayland_server;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::server::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/afar-appmenu-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/afar-appmenu-v1.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;
        use wayland_protocols::xdg::shell::client::*;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::client::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/afar-appmenu-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/afar-appmenu-v1.xml");
    }
}

#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports,
    clippy::all
)]
pub mod afar_always_on_top {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_protocols::xdg::shell::server::*;
        use wayland_server;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::server::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/afar-always-on-top-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/afar-always-on-top-v1.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;
        use wayland_protocols::xdg::shell::client::*;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::client::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/afar-always-on-top-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/afar-always-on-top-v1.xml");
    }
}

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    unused_imports,
    clippy::all
)]
pub mod afar_backdrop {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/afar-backdrop-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/afar-backdrop-v1.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/afar-backdrop-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/afar-backdrop-v1.xml");
    }
}

#[allow(
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports,
    clippy::all
)]
pub mod xdg_session_management {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_protocols::xdg::shell::server::*;
        use wayland_server;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::server::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/xdg-session-management-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/xdg-session-management-v1.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;
        use wayland_protocols::xdg::shell::client::*;

        pub mod __interfaces {
            use wayland_protocols::xdg::shell::client::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/xdg-session-management-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/xdg-session-management-v1.xml");
    }
}

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    unused_imports,
    clippy::all
)]
pub mod hyprland_focus_grab {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_server;
        use wayland_server::protocol::*;

        pub mod __interfaces {
            use wayland_server::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/hyprland-focus-grab-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/hyprland-focus-grab-v1.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;
        use wayland_client::protocol::*;

        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/hyprland-focus-grab-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/hyprland-focus-grab-v1.xml");
    }
}

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    non_snake_case,
    unused_imports,
    clippy::all
)]
pub mod hyprland_global_shortcuts {
    #[cfg(feature = "server")]
    pub mod server {
        use wayland_server;

        pub mod __interfaces {
            wayland_scanner::generate_interfaces!("protocols/hyprland-global-shortcuts-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_server_code!("protocols/hyprland-global-shortcuts-v1.xml");
    }

    #[cfg(feature = "client")]
    pub mod client {
        use wayland_client;

        pub mod __interfaces {
            wayland_scanner::generate_interfaces!("protocols/hyprland-global-shortcuts-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/hyprland-global-shortcuts-v1.xml");
    }
}
