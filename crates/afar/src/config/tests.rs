use super::*;

#[test]
fn dock_animation_styles_default_and_parse_all_variants() {
    use afar_core::wayland::DockAnimation;

    let defaults = Settings::parse(Path::new("defaults.kdl"), "").unwrap();
    assert_eq!(defaults.animations.dock(), DockAnimation::Genie);

    for (name, expected) in [
        ("genie", DockAnimation::Genie),
        ("scale", DockAnimation::Scale),
        ("card", DockAnimation::Card),
        ("suck", DockAnimation::Suck),
        ("fold", DockAnimation::Fold),
        ("vortex", DockAnimation::Vortex),
    ] {
        let source = format!("animations {{ dock \"{name}\"; }}");
        let parsed = Settings::parse(Path::new("dock.kdl"), &source).unwrap();
        assert_eq!(parsed.animations.dock(), expected);
    }
}

#[test]
fn a_named_pipe_is_rejected_without_waiting_for_a_writer() {
    use rustix::fs::{CWD, Mode, OFlags, mkfifoat, open};
    use std::{sync::mpsc, thread, time::Duration};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.kdl");
    mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
    let selection = FileSelection::resolve(Some(path.clone())).unwrap();
    let (sender, receiver) = mpsc::channel();
    let worker = thread::spawn(move || sender.send(selection.load()).unwrap());
    let result = receiver.recv_timeout(Duration::from_secs(1));
    if result.is_err() {
        // Release a regressed blocking open before joining the owned worker.
        drop(open(&path, OFlags::WRONLY | OFlags::NONBLOCK, Mode::empty()).unwrap());
    }
    worker.join().unwrap();
    let error = result
        .expect("configuration loading waited for a FIFO writer")
        .unwrap_err();
    assert!(error.message.contains("regular file"), "{error}");

    std::fs::remove_file(&path).unwrap();
    let target = directory.path().join("settings.kdl");
    std::fs::write(&target, "keyboard { operation { fine-step 3; } }").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    let settings = FileSelection::resolve(Some(path))
        .unwrap()
        .load()
        .unwrap()
        .unwrap();
    assert_eq!(settings.steps.fine, 3);
}

#[test]
fn invalid_kdl_and_semantic_errors_reject_the_complete_candidate_with_locations() {
    for source in [
        "bindings { bind \"Super+Q\" { window.close; }",
        "pointer { edge-threshold 0; }",
        "animations { speed 0.0; }",
        "animations { speed 0.09; }",
        "animations { speed 10.1; }",
        "animations { speed #inf; }",
        "animations { speed #nan; }",
        "animations { speed \"slow\"; }",
        "animations { enabled true; }",
        "animations { speed 1.0; speed 2.0; }",
        "animations { dock \"bounce\"; }",
        "animations { dock 1; }",
        "animations { unknown 1; }",
        "keyboard { operation { fine-step -1; } }",
        "pointer { move-modifier \"Windows\"; }",
        "layout { default \"spiral\"; }",
        "layout { scrolling { width-presets; } }",
        "layout { scrolling { width-presets 0.0 0.5; } }",
        "layout { scrolling { width-presets 0.5 1.1; } }",
        "layout { scrolling { width-presets #inf; } }",
        "layout { scrolling { width-presets 0.5 0.5; } }",
        "layout { scrolling { width-presets 0.7 0.3; } }",
        "layout { scrolling { width-presets 0.5 extra=0.7; } }",
        "bindings { bind \"Super+R\" { layout.cycle_width step=1; } }",
        "bindings { bind \"Super+C\" { layout.center_column target=1; } }",
        "layout { scrolling { column-width 0.0; } }",
        "layout { scrolling { column-width 1.1; } }",
        "layout { scrolling { column-width #inf; } }",
        "layout { master-stack { master-ratio 0.09; } }",
        "layout { master-stack { master-ratio 0.91; } }",
        "layout { master-stack { master-ratio #inf; } }",
        "layout { master-stack { gap -1; } }",
        "layout { master-stack { gap 2147483648; } }",
        "layout { master-stack { gap 1; gap 2; } }",
        "bindings { bind \"Super+Q\" { window.close wrong=#true; } }",
        "bindings { bind \"Super+Q\" { window.close; window.minimize; } }",
        "bindings { bind \"Super+Q\" { app.launch; } }",
        "bindings { bind \"Super+NotAKeysym\" { window.close; } }",
        "bindings { bind \"Super+Q\" { window.close; }; unbind \"Super+q\"; }",
        "pointer { move-modifier \"Super\"; }; pointer {}",
        "keyboard { operation { step 3; step 7; } }",
        "pointer { top-edge-maximize true; }",
        "bindings { bind \"Tab\" { focus.switch; } }",
        "bindings { bind \"Super+bracketleft\" { layout.join direction=\"up\"; } }",
        "bindings { bind \"Super+bracketright\" { layout.split direction=\"down\"; } }",
        "bindings { bind \"Super+F\" { layout.toggle_full_width extra=#true; } }",
        "layout { padding { top -1; } }",
        "layout { padding { left 2147483648; } }",
        "layout { padding { right 4; right 8; } }",
        "layout { padding { horizontal 8; } }",
        "appearance { corner-radius -1; }",
        "bindings { bind \"Super+Return\" { app.spawn; } }",
        "bindings { bind \"Super+Return\" { app.spawn \"\"; } }",
        "bindings { bind \"Super+Return\" { app.spawn 1; } }",
        "bindings { bind \"Super+Return\" { app.spawn \"test-app\" target=\"w1\"; } }",
        "appearance { focus-ring { width 1.5; } }",
        "appearance { focus-ring { color \"#12345\"; } }",
        "appearance { focus-ring { color \"#123456gg\"; } }",
        "window-rules { rule { floating-size width=800 height=600; } }",
        "window-rules { rule app-id=\"\" { floating-size width=800 height=600; } }",
        "window-rules { rule title=\"\" { floating-size width=800 height=600; } }",
        "window-rules { rule app-id=\"app\" {} }",
        "window-rules { rule app-id=\"app\" { open-floating \"true\"; } }",
        "window-rules { rule app-id=\"app\" { focus-on-open 1; } }",
        "window-rules { rule app-id=\"app\" { column-width 0.0; } }",
        "window-rules { rule app-id=\"app\" { column-width 1.1; } }",
        "window-rules { rule app-id=\"app\" { column-width #nan; } }",
        "window-rules { rule app-id=\"app\" { open-floating #true; column-width 0.5; } }",
        "window-rules { rule app-id=\"app\" { open-maximized #true; open-fullscreen #true; } }",
        "window-rules { rule app-id=\"app\" { open-on-space 0; } }",
        "window-rules { rule app-id=\"app\" { open-on-space 10; } }",
        "window-rules { rule app-id=\"app\" { focus-on-open #true; focus-on-open #false; } }",
        "window-rules { rule app-id=\"app\" { floating-size width=0 height=600; } }",
        "window-rules { rule app-id=\"app\" { floating-size width=800 height=-1; } }",
        "window-rules { rule app-id=\"app\" { floating-size width=2147483648 height=600; } }",
        "window-rules { rule app-id=\"app\" { floating-size width=800.5 height=600; } }",
        "window-rules { rule app-id=\"app\" { floating-size width=800; } }",
        "window-rules { rule app-id=\"app\" { floating-size width=800 height=600; unknown 1; } }",
    ] {
        let source = format!("// Configuration with a deliberate error\n{source}");
        let error = Settings::parse(Path::new("review.kdl"), &source).unwrap_err();
        assert_eq!(error.path, Path::new("review.kdl"));
        assert!(error.line >= 2 && error.column > 0, "{error}");
    }
}

#[test]
fn overrides_unbind_and_kdl_property_precedence_compile_into_one_binding_map() {
    let settings = Settings::parse(
        Path::new("review.kdl"),
        r#"
        bindings {
            unbind "Super+Q"
            bind "Ctrl+Q" { window.close; }
            bind "Super+H" { focus.direction direction="left" direction="right"; }
        }
        keyboard { operation { fine-step 3; } }
        pointer { top-edge-maximize #false; }
    "#,
    )
    .unwrap();
    assert!(
        !settings
            .bindings
            .contains_key(&Chord::parse("Super+Q").unwrap())
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Ctrl+q").unwrap()],
        Binding {
            action: Action::Window(Shortcut::Close),
            allow_when_locked: false,
        }
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+h").unwrap()],
        Binding {
            action: Action::Window(Shortcut::Focus(Direction::Right)),
            allow_when_locked: false,
        }
    );
    assert_eq!(settings.steps.fine, 3);
    assert!(!settings.pointer.top_edge_maximize);
    // The published file and the startup defaults must describe the same profile.
    assert_eq!(
        Settings::parse(Path::new("defaults.kdl"), DEFAULT).unwrap(),
        Settings::defaults()
    );
}

#[test]
fn startup_accepts_repeated_literal_argument_vectors_and_rejects_invalid_commands() {
    let settings = Settings::parse(
        Path::new("startup.kdl"),
        r#"
spawn-at-startup "panel" "argument with spaces" "$HOME"
spawn-at-startup "input-method" ""
"#,
    )
    .unwrap();
    assert_eq!(
        &*settings.startup[0],
        ["panel", "argument with spaces", "$HOME"]
    );
    assert_eq!(&*settings.startup[1], ["input-method", ""]);
    assert!(Settings::defaults().autostart);
    let disabled = Settings::parse(Path::new("autostart.kdl"), "autostart #false").unwrap();
    assert!(!disabled.autostart);
    let enabled = Settings::parse(Path::new("autostart.kdl"), "autostart #true").unwrap();
    assert!(enabled.autostart);
    for source in [
        "autostart",
        "autostart 1",
        "autostart #true extra=#false",
        "autostart #true {}",
        "autostart #true\nautostart #false",
        "spawn-at-startup",
        "spawn-at-startup \"\"",
        "spawn-at-startup 123",
        "spawn-at-startup \"panel\" arg=\"value\"",
        "spawn-at-startup \"panel\" {}",
        "keyboard {}\nkeyboard {}",
    ] {
        assert!(
            Settings::parse(Path::new("startup.kdl"), source).is_err(),
            "{source}"
        );
    }
}

#[test]
fn output_rules_are_exact_repeated_and_reject_ambiguous_or_unrepresentable_scales() {
    let settings = Settings::parse(
        Path::new("outputs.kdl"),
        r#"
output "drm-226-0-eDP-1" { scale 1.499; }
output "afar-nested-0" { scale 2; }
output "DP-1" {
    mode "2560x1440@144"
    position x=1920 y=0
    transform "90"
    scale 1.25
}
output "HDMI-A-1" {
    mode "1920x1080@59.951"
    position x=-1920 y=-120
    transform "flipped-270"
}
output "DP-2" {
    mode "3840x2160"
    transform "normal"
}
"#,
    )
    .unwrap();
    assert_eq!(
        settings.outputs["drm-226-0-eDP-1"].scale.unwrap().value(),
        1.5
    );
    assert_eq!(settings.outputs["afar-nested-0"].scale.unwrap().value(), 2.);
    assert_eq!(
        settings.outputs["DP-1"],
        afar_core::wayland::ConfiguredOutput {
            enabled: None,
            scale: Some(afar_core::wayland::OutputScale::new(1.25).unwrap()),
            mode: Some(afar_core::wayland::OutputModePreference {
                width: 2560,
                height: 1440,
                refresh_millihertz: Some(144_000),
            }),
            position: Some((1920, 0).into()),
            transform: Some(smithay::utils::Transform::_90),
            vrr: None,
            allow_tearing: None,
        }
    );
    assert_eq!(
        settings.outputs["HDMI-A-1"],
        afar_core::wayland::ConfiguredOutput {
            enabled: None,
            scale: None,
            mode: Some(afar_core::wayland::OutputModePreference {
                width: 1920,
                height: 1080,
                refresh_millihertz: Some(59_951),
            }),
            position: Some((-1920, -120).into()),
            transform: Some(smithay::utils::Transform::Flipped270),
            vrr: None,
            allow_tearing: None,
        }
    );
    assert_eq!(
        settings.outputs["DP-2"],
        afar_core::wayland::ConfiguredOutput {
            enabled: None,
            scale: None,
            mode: Some(afar_core::wayland::OutputModePreference {
                width: 3840,
                height: 2160,
                refresh_millihertz: None,
            }),
            position: None,
            transform: Some(smithay::utils::Transform::Normal),
            vrr: None,
            allow_tearing: None,
        }
    );
    for (name, expected) in [
        ("180", smithay::utils::Transform::_180),
        ("270", smithay::utils::Transform::_270),
        ("flipped", smithay::utils::Transform::Flipped),
        ("flipped-90", smithay::utils::Transform::Flipped90),
        ("flipped-180", smithay::utils::Transform::Flipped180),
    ] {
        let parsed = Settings::parse(
            Path::new("transform.kdl"),
            &format!("output \"DP-1\" {{ transform {name:?}; }}"),
        )
        .unwrap();
        assert_eq!(parsed.outputs["DP-1"].transform, Some(expected));
    }

    let doc = settings.document(vec![
        ("DP-1".into(), 1.5),
        ("HDMI-A-1".into(), 2.0),
        ("eDP-2".into(), 1.25),
    ]);
    let exported = Settings::parse(Path::new("exported.kdl"), &doc).unwrap();
    assert_eq!(exported.outputs["DP-1"].mode, settings.outputs["DP-1"].mode);
    assert_eq!(
        exported.outputs["DP-1"].position,
        settings.outputs["DP-1"].position
    );
    assert_eq!(
        exported.outputs["DP-1"].transform,
        settings.outputs["DP-1"].transform
    );
    assert_eq!(exported.outputs["DP-1"].scale.unwrap().value(), 1.5);
    assert_eq!(
        exported.outputs["HDMI-A-1"].mode,
        settings.outputs["HDMI-A-1"].mode
    );
    assert_eq!(
        exported.outputs["HDMI-A-1"].position,
        settings.outputs["HDMI-A-1"].position
    );
    assert_eq!(
        exported.outputs["HDMI-A-1"].transform,
        settings.outputs["HDMI-A-1"].transform
    );
    assert_eq!(exported.outputs["HDMI-A-1"].scale.unwrap().value(), 2.0);
    assert_eq!(exported.outputs["eDP-2"].scale.unwrap().value(), 1.25);

    for source in [
        "output \"a\" { scale 1; }\noutput \"a\" { scale 2; }",
        "output \"\" { scale 1; }",
        "output 1 { scale 1; }",
        "output \"a\" {}",
        "output \"a\" { scale 1; scale 2; }",
        "output \"a\" { scale 1; position 0 0; }",
        "output \"a\" { position x=0; }",
        "output \"a\" { position y=0; }",
        "output \"a\" { position x=\"0\" y=0; }",
        "output \"a\" { mode \"1920\"; }",
        "output \"a\" { mode \"1920x1080@0\"; }",
        "output \"a\" { mode \"1920x1080@60@120\"; }",
        "output \"a\" { mode \"0x1080\"; }",
        "output \"a\" { mode \"1920x1080x2\"; }",
        "output \"a\" { transform \"45\"; }",
        "output \"a\" { scale #nan; }",
        "output \"a\" { scale #inf; }",
        "output \"a\" { scale 0; }",
        "output \"a\" { scale -1; }",
        "output \"a\" { scale 0.001; }",
        "output \"a\" { scale 1e20; }",
        "output \"a\" { scale \"1.5\"; }",
        "output \"a\" { scale 1 extra=2; }",
        "output-defaults {}",
        "output-defaults \"a\" { scale 1.5; }",
        "output-defaults { scale 1; }\noutput-defaults { transform \"90\"; }",
        "output-defaults { scale 1; scale 2; }",
        "output-defaults { mode \"1920x1080@60\"; }",
        "output-defaults { position x=0 y=0; }",
        "output-defaults { scale 0; }",
        "output-defaults { transform \"45\"; }",
        "output-defaults { vrr \"always\"; }",
        "output-defaults { allow-tearing \"yes\"; }",
        "output \"a\" { vrr 1; }",
        "output \"a\" { vrr \"auto\"; }",
        "output \"a\" { allow-tearing 1; }",
    ] {
        assert!(
            Settings::parse(Path::new("outputs.kdl"), source).is_err(),
            "{source}"
        );
    }

    let vrr_settings = Settings::parse(
        Path::new("vrr.kdl"),
        r#"
output-defaults {
    vrr "on-demand"
    allow-tearing #false
}
output "DP-1" {
    vrr #true
    allow-tearing #true
}
output "HDMI-A-1" {
    vrr #false
}
output "DP-2" {
    vrr "off"
}
"#,
    )
    .unwrap();
    assert_eq!(
        vrr_settings.configured_output("eDP-1").vrr,
        Some(afar_core::wayland::OutputVrr::OnDemand)
    );
    assert_eq!(
        vrr_settings.configured_output("eDP-1").allow_tearing,
        Some(false)
    );
    assert_eq!(
        vrr_settings.configured_output("DP-1").vrr,
        Some(afar_core::wayland::OutputVrr::On)
    );
    assert_eq!(
        vrr_settings.configured_output("DP-1").allow_tearing,
        Some(true)
    );
    assert_eq!(
        vrr_settings.configured_output("HDMI-A-1").vrr,
        Some(afar_core::wayland::OutputVrr::Off)
    );
    assert_eq!(
        vrr_settings.configured_output("HDMI-A-1").allow_tearing,
        Some(false)
    );
    assert_eq!(
        vrr_settings.configured_output("DP-2").vrr,
        Some(afar_core::wayland::OutputVrr::Off)
    );
}

#[test]
fn keyboard_configuration_rejects_invalid_mappings_and_ambiguous_fields_with_locations() {
    for source in [
        "keyboard { repeat-rate -1; }",
        "keyboard { repeat-delay 2147483648; }",
        "keyboard { repeat-rate 1.5; }",
        "keyboard { repeat-delay \"250\"; }",
        "keyboard { repeat-rate 25; repeat-rate 35; }",
        "keyboard { xkb {}; xkb {}; }",
        "keyboard { xkb { layout \"afar-layout-does-not-exist\"; } }",
        "keyboard { xkb { layout \"us\"; layout \"ru\"; } }",
        "keyboard { xkb { layout #true; } }",
        "keyboard { xkb { unknown \"us\"; } }",
        r#"keyboard { xkb { layout "us\u{0}"; } }"#,
    ] {
        let error = Settings::parse(Path::new("keyboard.kdl"), &format!("\n{source}")).unwrap_err();
        assert_eq!(error.path, Path::new("keyboard.kdl"));
        assert!(error.line >= 2 && error.column > 0, "{error}");
    }
    let settings = Settings::parse(
        Path::new("keyboard.kdl"),
        "keyboard { repeat-rate 0; repeat-delay 0; operation { step 8; } }",
    )
    .unwrap();
    assert_eq!(settings.keyboard.repeat_rate, 0);
    assert_eq!(settings.keyboard.repeat_delay, 0);
    assert_eq!(settings.steps.normal, 8);

    assert!(Settings::defaults().switcher.wrap);
    let no_wrap = Settings::parse(Path::new("switcher.kdl"), "switcher { wrap #false; }").unwrap();
    assert!(!no_wrap.switcher.wrap);
    for invalid in [
        "switcher { wrap \"false\"; }",
        "switcher { wrap #true; wrap #false; }",
        "switcher { unknown #true; }",
    ] {
        assert!(Settings::parse(Path::new("switcher.kdl"), invalid).is_err());
    }
}

#[test]
fn input_configuration_accepts_device_classes_and_rejects_ambiguous_or_invalid_settings() {
    let source = r#"input {
        mouse { accel-speed -0.5; accel-profile "flat"; left-handed #true; middle-emulation #false; scroll-factor 1.5; }
        touchpad { natural-scroll #true; tap #false; tap-drag #false; disable-while-typing #true; click-method "clickfinger"; middle-emulation #true; scroll-factor 0.6; }
        device "Afar isolated touchpad" { natural-scroll #false; click-method "button-areas"; }
        device "Other mouse" { accel-speed 1; scroll-factor 2; }
    }
    pointer { focus-follows-mouse #true; }"#;
    let settings = Settings::parse(Path::new("input.kdl"), source).unwrap();
    assert!(settings.pointer.focus_follows_mouse);
    assert_eq!(settings.input.devices.len(), 2);
    assert_eq!(
        settings.input.mouse.accel_profile,
        Some(afar_core::backend::AccelerationProfile::Flat)
    );
    assert_eq!(settings.input.mouse.middle_emulation, Some(false));
    assert_eq!(
        settings.input.mouse.scroll_factor.map(|f| f.get()),
        Some(1.5)
    );
    assert_eq!(settings.input.touchpad.tap, Some(false));
    assert_eq!(
        settings.input.touchpad.click_method,
        Some(afar_core::backend::ClickMethod::Clickfinger)
    );
    assert_eq!(settings.input.touchpad.middle_emulation, Some(true));
    assert_eq!(
        settings.input.touchpad.scroll_factor.map(|f| f.get()),
        Some(0.6)
    );
    assert_eq!(
        settings.input.devices["Afar isolated touchpad"].natural_scroll,
        Some(false)
    );
    assert_eq!(
        settings.input.devices["Afar isolated touchpad"].click_method,
        Some(afar_core::backend::ClickMethod::ButtonAreas)
    );
    for source in [
        "input { mouse { accel-speed #nan; } }",
        "input { mouse { accel-speed #inf; } }",
        "input { mouse { accel-speed 1.01; } }",
        "input { mouse { accel-speed -1.01; } }",
        "input { mouse { accel-speed \"fast\"; } }",
        "input { mouse { accel-profile \"custom\"; } }",
        "input { mouse { click-method \"clickfinger\"; } }",
        "input { touchpad { click-method \"zones\"; } }",
        "input { mouse { middle-emulation \"yes\"; } }",
        "input { mouse { scroll-factor 0.04; } }",
        "input { mouse { scroll-factor 20.1; } }",
        "input { mouse { scroll-factor #nan; } }",
        "input { touchpad { scroll-factor \"fast\"; } }",
        "pointer { focus-follows-mouse 1; }",
        "input { mouse { natural-scroll true; } }",
        "input { touchpad { tap 1; } }",
        "input { mouse { tap #true; } }",
        "input { touchpad { unknown #true; } }",
        "input { mouse {}; mouse {}; }",
        "input { touchpad {}; touchpad {}; }",
        "input { device \"x\" {}; device \"x\" {}; }",
        "input { device \"\" {}; }",
        "input { device 1 {}; }",
        "input { unknown {}; }",
        "input {}\ninput {}",
        "input { mouse { left-handed #true; left-handed #false; } }",
        r#"input { device "bad\u{0}name" {}; }"#,
    ] {
        let error = Settings::parse(Path::new("input.kdl"), &format!("\n{source}")).unwrap_err();
        assert_eq!(error.path, Path::new("input.kdl"));
        assert!(error.line >= 2 && error.column > 0, "{error}");
    }
}

#[test]
fn titlebar_configuration_and_window_rules_parse_and_validate() {
    use afar_core::wayland::{
        TitlebarAlign, TitlebarButtonKind, TitlebarButtonSide, TitlebarButtonStyle, TitlebarColors,
        TitlebarIconSource, TitlebarTheme,
    };

    let defaults = Settings::defaults();
    assert!(defaults.titlebar.enabled);
    assert_eq!(defaults.titlebar.height, 34);
    assert_eq!(defaults.titlebar.theme, TitlebarTheme::Dark);
    assert_eq!(defaults.titlebar.buttons_side, TitlebarButtonSide::Right);
    assert_eq!(
        defaults.titlebar.buttons,
        vec![
            TitlebarButtonKind::Minimize,
            TitlebarButtonKind::Maximize,
            TitlebarButtonKind::Close,
        ]
    );
    assert_eq!(defaults.titlebar.button_style, TitlebarButtonStyle::Symbols);
    assert_eq!(defaults.titlebar.title_align, TitlebarAlign::Center);
    assert!(defaults.titlebar.show_icon);
    assert_eq!(defaults.titlebar.colors, TitlebarColors::dark());

    // Color overrides must apply on top of the selected theme regardless of node order and remain
    // straight (non-premultiplied) RGBA.
    let source = r##"
appearance {
    titlebar {
        enabled #true
        height 28
        background "#10203080"
        theme "light"
        buttons-side "left"
        buttons "close" "minimize"
        button-style "traffic-lights"
        title-align "left"
        show-icon #false
        icons {
            minimize "window-minimize-symbolic"
            maximize "/tmp/max.png"
            restore "default"
            close glyph="×"
        }
    }
}
window-rules {
    rule app-id="org.example.Csd" { titlebar #false; }
    rule app-id="org.example.Bare" { titlebar #true; }
}
"##;
    let custom = Settings::parse(Path::new("titlebar.kdl"), source).unwrap();
    assert!(custom.titlebar.enabled);
    assert_eq!(custom.titlebar.height, 28);
    assert_eq!(custom.titlebar.theme, TitlebarTheme::Light);
    assert_eq!(custom.titlebar.buttons_side, TitlebarButtonSide::Left);
    assert_eq!(
        custom.titlebar.buttons,
        vec![TitlebarButtonKind::Close, TitlebarButtonKind::Minimize]
    );
    assert_eq!(
        custom.titlebar.button_style,
        TitlebarButtonStyle::TrafficLights
    );
    assert_eq!(custom.titlebar.title_align, TitlebarAlign::Left);
    assert!(!custom.titlebar.show_icon);
    assert_eq!(
        custom.titlebar.colors.background,
        [16. / 255., 32. / 255., 48. / 255., 128. / 255.]
    );
    assert_eq!(
        custom.titlebar.colors.title,
        TitlebarColors::light().title
    );
    assert_eq!(
        custom.titlebar.icons.minimize,
        TitlebarIconSource::IconNameOrPath("window-minimize-symbolic".into())
    );
    assert_eq!(
        custom.titlebar.icons.maximize,
        TitlebarIconSource::IconNameOrPath("/tmp/max.png".into())
    );
    assert_eq!(custom.titlebar.icons.restore, TitlebarIconSource::Default);
    assert_eq!(
        custom.titlebar.icons.close,
        TitlebarIconSource::Glyph("×".into())
    );
    assert_eq!(
        custom
            .matching_window_rule(Some("org.example.Csd"), None)
            .unwrap()
            .titlebar,
        Some(false)
    );
    assert_eq!(
        custom
            .matching_window_rule(Some("org.example.Bare"), None)
            .unwrap()
            .titlebar,
        Some(true)
    );

    let merged = Settings::parse(
        Path::new("merged-rules.kdl"),
        r#"
window-rules {
    rule app-id="org.example.*" {
        column-width 0.5
        open-on-space 2
        focus-on-open #false
    }
    rule app-id="org.example.Player" title="*Picture-in-Picture*" {
        open-floating #true
        always-on-top #true
        floating-size width=480 height=270
    }
    rule title="*Fullscreen*" {
        open-fullscreen #true
    }
    rule app-id="org.example.Max" {
        open-maximized #true
    }
}
"#,
    )
    .unwrap();
    let pip = merged
        .matching_window_rule(
            Some("org.example.Player"),
            Some("Video — Picture-in-Picture"),
        )
        .unwrap();
    assert_eq!(pip.column_width, Some(0.5));
    assert_eq!(pip.open_on_space, Some(2));
    assert_eq!(pip.focus_on_open, Some(false));
    assert_eq!(pip.open_floating, Some(true));
    assert_eq!(pip.always_on_top, Some(true));
    assert_eq!(pip.floating_size, Some((480, 270).into()));
    let max_rule = merged
        .matching_window_rule(Some("org.example.Max"), Some("Document"))
        .unwrap();
    assert_eq!(max_rule.open_maximized, Some(true));
    assert_eq!(
        merged
            .matching_window_rule(Some("org.other.App"), Some("Preview — Fullscreen"))
            .unwrap()
            .open_fullscreen,
        Some(true)
    );

    let pattern_rules = Settings::parse(
        Path::new("pattern-tabbed-titlebar.kdl"),
        r#"
window-rules {
    rule app-id="org.example.*" {
        titlebar #true
        tabbed #true
        block-out-from "screencast"
    }
    rule app-id="org.example.*" title="*Preferences*" {
        titlebar #false
        tabbed #false
        block-out-from "none"
    }
    rule app-id="org.keepassxc.KeePassXC" {
        block-out-from "screen-capture"
    }
}
"#,
    )
    .unwrap();
    let editor = pattern_rules
        .matching_window_rule(Some("org.example.Editor"), Some("main.rs"))
        .unwrap();
    assert_eq!(editor.titlebar, Some(true));
    assert_eq!(editor.tabbed, Some(true));
    assert_eq!(
        editor.block_out_from,
        Some(afar_core::wayland::BlockOutFrom::Screencast)
    );
    let prefs = pattern_rules
        .matching_window_rule(Some("org.example.Editor"), Some("App Preferences"))
        .unwrap();
    assert_eq!(prefs.titlebar, Some(false));
    assert_eq!(prefs.tabbed, Some(false));
    assert_eq!(
        prefs.block_out_from,
        Some(afar_core::wayland::BlockOutFrom::None)
    );
    let vault = pattern_rules
        .matching_window_rule(Some("org.keepassxc.KeePassXC"), Some("db.kdbx"))
        .unwrap();
    assert_eq!(
        vault.block_out_from,
        Some(afar_core::wayland::BlockOutFrom::ScreenCapture)
    );

    for invalid in [
        "appearance { titlebar { height 19; } }",
        "appearance { titlebar { height 65; } }",
        "appearance { titlebar { theme \"sepia\"; } }",
        "appearance { titlebar { buttons-side \"top\"; } }",
        "appearance { titlebar { buttons \"minimize\" \"minimize\"; } }",
        "appearance { titlebar { buttons \"minimize\" \"maximize\" \"close\" \"close\"; } }",
        "appearance { titlebar { button-style \"glass\"; } }",
        "appearance { titlebar { title-align \"justify\"; } }",
        "appearance { titlebar { background \"#12345\"; } }",
        "appearance { titlebar { icons { close glyph=\"\"; } } }",
        "appearance { titlebar { icons { close \"a\" glyph=\"b\"; } } }",
        "appearance { titlebar { icons { close \"\"; } } }",
        "appearance { titlebar { icons { unknown \"default\"; } } }",
        "appearance { titlebar { enabled #true; enabled #false; } }",
        "window-rules { rule app-id=\"a\" { titlebar \"yes\"; } }",
        "window-rules { rule app-id=\"a\" { block-out-from \"everything\"; } }",
        "window-rules { rule app-id=\"a\" { block-out-from #true; } }",
        "window-rules { rule app-id=\"a\" { sticky #true; open-floating #false; } }",
        "window-rules { rule app-id=\"a\" { sticky #true; column-width 0.5; } }",
        "window-rules { rule app-id=\"a\" { open-at-cursor #true; open-floating #false; } }",
        "window-rules { rule app-id=\"a\" { open-at-cursor #true; column-width 0.5; } }",
        "window-rules { rule app-id=\"a\" { open-at-cursor \"yes\"; } }",
        "window-rules { rule app-id=\"a\" { scratchpad \"\"; } }",
        "window-rules { rule app-id=\"a\" { scratchpad #true; open-on-space 2; } }",
        "window-rules { rule app-id=\"a\" { scratchpad \"notes\"; sticky #true; } }",
        "bindings { bind \"Super+grave\" { scratchpad.toggle \"\"; } }",
        "bindings { bind \"Super+grave\" { window.toggle_scratchpad \"a\" \"b\"; } }",
        "bindings { bind \"Super+S\" { window.set_sticky \"yes\"; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-titlebar.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }

    let special = Settings::parse(
        Path::new("sticky-scratchpad.kdl"),
        r#"
window-rules {
    rule app-id="firefox" title="Picture-in-Picture" {
        sticky #true
        always-on-top #true
    }
    rule app-id="org.example.Notes" {
        scratchpad "notes"
    }
    rule app-id="org.example.QuickTerm" {
        scratchpad #true
    }
    rule app-id="org.example.Translator" {
        open-at-cursor #true
        floating-size width=360 height=220
    }
}
bindings {
    bind "Super+Alt+S" { window.set_sticky #true; }
    bind "Super+Alt+N" { scratchpad.toggle "notes"; }
    bind "Super+Shift+N" { window.toggle_scratchpad "notes"; }
}
"#,
    )
    .unwrap();
    let pip = special
        .matching_window_rule(Some("firefox"), Some("Picture-in-Picture"))
        .unwrap();
    assert_eq!(pip.sticky, Some(true));
    assert_eq!(pip.always_on_top, Some(true));
    let notes = special
        .matching_window_rule(Some("org.example.Notes"), None)
        .unwrap();
    assert_eq!(notes.scratchpad.as_ref().and_then(Option::as_deref), Some("notes"));
    let term = special
        .matching_window_rule(Some("org.example.QuickTerm"), None)
        .unwrap();
    assert_eq!(term.scratchpad.as_ref().and_then(Option::as_deref), Some("default"));
    let translator = special
        .matching_window_rule(Some("org.example.Translator"), None)
        .unwrap();
    assert_eq!(translator.open_at_cursor, Some(true));
    assert_eq!(translator.floating_size, Some((360, 220).into()));
    assert_eq!(
        special.bindings.get(&Chord::parse("Super+Alt+N").unwrap()).map(|b| &b.action),
        Some(&Action::ToggleScratchpad(std::sync::Arc::from("notes")))
    );
    assert_eq!(
        special.bindings.get(&Chord::parse("Super+Shift+N").unwrap()).map(|b| &b.action),
        Some(&Action::WindowToggleScratchpad(std::sync::Arc::from("notes")))
    );
}

#[test]
fn shadow_configuration_parses_defaults_custom_values_and_rejects_invalid_settings() {
    let defaults = Settings::defaults();
    assert!(defaults.shadow.enabled);
    assert_eq!(defaults.shadow.radius, 24);
    assert_eq!(defaults.shadow.unfocused_radius, 14);
    assert_eq!(defaults.shadow.spread, 0);
    assert_eq!(defaults.shadow.offset_x, 0);
    assert_eq!(defaults.shadow.offset_y, 8);
    assert!(defaults.shadow.floating_only);

    let custom = Settings::parse(
        Path::new("shadow.kdl"),
        r##"
appearance {
    shadow {
        enabled #true
        radius 32
        unfocused-radius 8
        spread -4
        offset-x 3
        offset-y 12
        color "#00000080"
        unfocused-color "#11223340"
        floating-only #false
    }
}
"##,
    )
    .unwrap();
    assert!(custom.shadow.enabled);
    assert_eq!(custom.shadow.radius, 32);
    assert_eq!(custom.shadow.unfocused_radius, 8);
    assert_eq!(custom.shadow.spread, -4);
    assert_eq!(custom.shadow.offset_x, 3);
    assert_eq!(custom.shadow.offset_y, 12);
    assert!(!custom.shadow.floating_only);
    assert!((custom.shadow.color[3] - 128. / 255.).abs() < 1e-6);

    for invalid in [
        "appearance { shadow { radius 97; } }",
        "appearance { shadow { radius -1; } }",
        "appearance { shadow { unfocused-radius 97; } }",
        "appearance { shadow { spread -33; } }",
        "appearance { shadow { spread 33; } }",
        "appearance { shadow { offset-x -65; } }",
        "appearance { shadow { offset-y 65; } }",
        "appearance { shadow { color \"#123\"; } }",
        "appearance { shadow { unknown #true; } }",
        "appearance { shadow { enabled #true; enabled #false; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-shadow.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn pointer_snap_distance_parses_defaults_custom_values_and_rejects_out_of_range() {
    assert_eq!(Settings::defaults().pointer.snap_distance, 10);
    let disabled = Settings::parse(Path::new("snap.kdl"), "pointer { snap-distance 0; }").unwrap();
    assert_eq!(disabled.pointer.snap_distance, 0);
    let wider = Settings::parse(Path::new("snap.kdl"), "pointer { snap-distance 20; }").unwrap();
    assert_eq!(wider.pointer.snap_distance, 20);
    for invalid in [
        "pointer { snap-distance -1; }",
        "pointer { snap-distance 49; }",
        "pointer { snap-distance \"10\"; }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-snap.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn gestures_configuration_parses_defaults_custom_values_and_rejects_invalid_ranges() {
    let defaults = Settings::defaults().gestures;
    assert!(defaults.enabled);
    assert_eq!(defaults.swipe_fingers, 3);
    assert_eq!(defaults.swipe_threshold, 120);
    assert!(!defaults.natural);

    let custom = Settings::parse(
        Path::new("gestures.kdl"),
        "gestures { enabled #false; fingers 4; threshold 200; natural #true; }",
    )
    .unwrap()
    .gestures;
    assert!(!custom.enabled);
    assert_eq!(custom.swipe_fingers, 4);
    assert_eq!(custom.swipe_threshold, 200);
    assert!(custom.natural);

    for invalid in [
        "gestures { fingers 2; }",
        "gestures { fingers 5; }",
        "gestures { threshold 39; }",
        "gestures { threshold 401; }",
        "gestures { unknown #true; }",
        "gestures { enabled \"yes\"; }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-gestures.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn space_actions_parse_slots_steps_and_reject_out_of_range() {
    let parsed = Settings::parse(
        Path::new("spaces.kdl"),
        r#"
        bindings {
            bind "Super+3" { space.switch 3; }
            bind "Super+Shift+4" { window.move_to_space 4; }
            bind "Super+bracketright" { space.next; }
            bind "Super+bracketleft" { space.previous; }
        }
        "#,
    )
    .unwrap();
    assert_eq!(
        parsed
            .bindings
            .get(&Chord::parse("Super+3").unwrap()),
        Some(&Binding {
            action: Action::SwitchSpace(3),
            allow_when_locked: false,
        })
    );
    assert_eq!(
        parsed
            .bindings
            .get(&Chord::parse("Super+Shift+4").unwrap()),
        Some(&Binding {
            action: Action::Window(Shortcut::MoveToSpace(4)),
            allow_when_locked: false,
        })
    );
    assert_eq!(
        parsed
            .bindings
            .get(&Chord::parse("Super+bracketright").unwrap()),
        Some(&Binding {
            action: Action::StepSpace { previous: false },
            allow_when_locked: false,
        })
    );
    assert_eq!(
        parsed
            .bindings
            .get(&Chord::parse("Super+bracketleft").unwrap()),
        Some(&Binding {
            action: Action::StepSpace { previous: true },
            allow_when_locked: false,
        })
    );

    for invalid in [
        "bindings { bind \"Super+0\" { space.switch 0; } }",
        "bindings { bind \"Super+1\" { space.switch 10; } }",
        "bindings { bind \"Super+Shift+0\" { window.move_to_space 0; } }",
        "bindings { bind \"Super+Shift+1\" { window.move_to_space 10; } }",
        "bindings { bind \"Super+n\" { space.next 1; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-space.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn bindings_support_allow_when_locked_for_spawn_only_and_session_quit() {
    let settings = Settings::parse(
        Path::new("locked-and-quit.kdl"),
        r#"
        bindings {
            bind "XF86AudioRaiseVolume" allow-when-locked=#true {
                app.spawn "wpctl" "set-volume" "@DEFAULT_AUDIO_SINK@" "5%+"
            }
            bind "Super+Shift+E" { session.quit; }
        }
        "#,
    )
    .unwrap();
    assert_eq!(
        settings.bindings[&Chord::parse("XF86AudioRaiseVolume").unwrap()],
        Binding {
            action: Action::Spawn(
                vec![
                    "wpctl".into(),
                    "set-volume".into(),
                    "@DEFAULT_AUDIO_SINK@".into(),
                    "5%+".into(),
                ]
                .into()
            ),
            allow_when_locked: true,
        }
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+Shift+E").unwrap()],
        Binding {
            action: Action::Quit,
            allow_when_locked: false,
        }
    );
    for invalid in [
        "bindings { bind \"Super+Q\" allow-when-locked=#true { window.close; } }",
        "bindings { bind \"Super+Shift+E\" allow-when-locked=#true { session.quit; } }",
        "bindings { bind \"XF86AudioMute\" allow-when-locked=\"yes\" { app.spawn \"true\"; } }",
        "bindings { unbind \"Super+Q\" allow-when-locked=#true; }",
        "bindings { bind \"Super+Shift+E\" { session.quit 1; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-binding.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn cursor_configuration_parses_theme_size_and_hide_when_typing() {
    let settings = Settings::parse(
        Path::new("cursor.kdl"),
        r#"
        cursor {
            theme "Adwaita"
            size 32
            hide-when-typing #true
        }
        "#,
    )
    .unwrap();
    assert_eq!(settings.cursor.theme.as_deref(), Some("Adwaita"));
    assert_eq!(settings.cursor.size, Some(32));
    assert!(settings.cursor.hide_when_typing);

    for invalid in [
        "cursor { theme \"\"; }",
        "cursor { size 0; }",
        "cursor { size 257; }",
        "cursor { hide-when-typing \"yes\"; }",
        "cursor { unknown #true; }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-cursor.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn screenshot_actions_have_defaults_and_parse_custom_bindings() {
    let defaults = Settings::defaults();
    assert_eq!(
        defaults.bindings.get(&Chord::parse("Print").unwrap()),
        Some(&Binding {
            action: Action::ScreenshotRegion,
            allow_when_locked: false,
        })
    );
    assert_eq!(
        defaults.bindings.get(&Chord::parse("Ctrl+Print").unwrap()),
        Some(&Binding {
            action: Action::ScreenshotScreen,
            allow_when_locked: false,
        })
    );
    assert_eq!(
        defaults.bindings.get(&Chord::parse("Alt+Print").unwrap()),
        Some(&Binding {
            action: Action::ScreenshotWindow,
            allow_when_locked: false,
        })
    );

    let custom = Settings::parse(
        Path::new("screenshot.kdl"),
        r#"
        bindings {
            bind "Super+Shift+S" { screenshot; }
            bind "Super+Print" { screenshot.screen; }
            bind "Super+Alt+S" { screenshot.window; }
        }
        "#,
    )
    .unwrap();
    assert_eq!(
        custom
            .bindings
            .get(&Chord::parse("Super+Shift+S").unwrap())
            .map(|b| &b.action),
        Some(&Action::ScreenshotRegion)
    );
    assert_eq!(
        custom
            .bindings
            .get(&Chord::parse("Super+Print").unwrap())
            .map(|b| &b.action),
        Some(&Action::ScreenshotScreen)
    );
    assert_eq!(
        custom
            .bindings
            .get(&Chord::parse("Super+Alt+S").unwrap())
            .map(|b| &b.action),
        Some(&Action::ScreenshotWindow)
    );

    for invalid in [
        "bindings { bind \"Print\" { screenshot 1; } }",
        "bindings { bind \"Print\" { screenshot.screen mode=\"all\"; } }",
        "bindings { bind \"Print\" allow-when-locked=#true { screenshot; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-screenshot.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn portal_appearance_defaults_and_overrides_parse_cleanly() {
    let defaults = Settings::defaults();
    let effective = defaults.effective_portal_appearance();
    // default.kdl sets titlebar theme "dark", focus-ring "#c49bff", animations enabled #true.
    assert_eq!(effective.color_scheme, 1);
    assert_eq!(effective.contrast, 0);
    assert_eq!(effective.reduced_motion, 0);
    assert!((effective.accent_color[0] - (0xc4 as f64 / 255.0)).abs() < 1e-4);
    assert!((effective.accent_color[1] - (0x9b as f64 / 255.0)).abs() < 1e-4);
    assert!((effective.accent_color[2] - 1.0).abs() < 1e-4);

    let custom = Settings::parse(
        Path::new("portal-appearance.kdl"),
        r##"
        animations {
            enabled #false
        }
        appearance {
            color-scheme "light"
            accent-color "#336699"
            contrast "high"
        }
        "##,
    )
    .unwrap();
    let effective = custom.effective_portal_appearance();
    assert_eq!(effective.color_scheme, 2);
    assert_eq!(effective.contrast, 1);
    assert_eq!(effective.reduced_motion, 1);
    assert!((effective.accent_color[0] - (0x33 as f64 / 255.0)).abs() < 1e-9);
    assert!((effective.accent_color[1] - (0x66 as f64 / 255.0)).abs() < 1e-9);
    assert!((effective.accent_color[2] - (0x99 as f64 / 255.0)).abs() < 1e-9);

    let no_pref = Settings::parse(
        Path::new("portal-default.kdl"),
        "appearance { color-scheme \"default\"; }",
    )
    .unwrap();
    assert_eq!(no_pref.effective_portal_appearance().color_scheme, 0);

    for invalid in [
        "appearance { color-scheme \"auto\"; }",
        "appearance { accent-color \"#336699ff\"; }",
        "appearance { accent-color \"blue\"; }",
        "appearance { contrast \"ultra\"; }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-portal-appearance.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn inactive_appearance_window_rule_opacity_open_on_output_and_output_bindings_parse_and_validate() {
    let settings = Settings::parse(
        Path::new("multi-output-visuals.kdl"),
        r##"
        appearance {
            inactive-dim 0.2
            focus-ring {
                width 2
                color "#88c0d0"
                inactive-color "#40404080"
            }
        }
        window-rules {
            rule app-id="foot" {
                opacity 0.85
                open-on-output "DP-2"
                focus-color "#00ff00"
            }
        }
        bindings {
            bind "Super+Alt+Right" { focus.output direction="right"; }
            bind "Super+Shift+Alt+Right" { window.move_to_output direction="right"; }
            bind "Super+Alt+1" { focus.output name="DP-1"; }
            bind "Super+Shift+Alt+1" { window.move_to_output name="DP-1"; }
        }
        "##,
    )
    .unwrap();
    assert!((settings.appearance.inactive_dim - 0.2).abs() < 1e-6);
    assert!(settings.appearance.inactive_focus_color[3] > 0.45);
    assert_eq!(settings.window_rules.len(), 1);
    assert_eq!(
        settings.window_rules[0].rule.open_on_output.as_deref(),
        Some("DP-2")
    );
    assert!((settings.window_rules[0].rule.opacity.unwrap() - 0.85).abs() < 1e-6);
    assert_eq!(
        settings.window_rules[0].rule.focus_color,
        Some([0.0, 1.0, 0.0, 1.0])
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+Alt+Right").unwrap()].action,
        Action::FocusOutput(OutputTarget::Direction(Direction::Right))
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+Shift+Alt+Right").unwrap()].action,
        Action::WindowMoveToOutput(OutputTarget::Direction(Direction::Right))
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+Alt+1").unwrap()].action,
        Action::FocusOutput(OutputTarget::Name("DP-1".into()))
    );
    assert_eq!(
        settings.bindings[&Chord::parse("Super+Shift+Alt+1").unwrap()].action,
        Action::WindowMoveToOutput(OutputTarget::Name("DP-1".into()))
    );

    for invalid in [
        "appearance { inactive-dim -0.1; }",
        "appearance { inactive-dim 1.1; }",
        "appearance { focus-ring { inactive-color \"invalid\"; } }",
        "window-rules { rule app-id=\"foot\" { opacity 0.0; } }",
        "window-rules { rule app-id=\"foot\" { opacity 1.5; } }",
        "window-rules { rule app-id=\"foot\" { focus-color \"red\"; } }",
        "window-rules { rule app-id=\"foot\" { open-on-output \"\"; } }",
        "bindings { bind \"Super+Alt+Right\" { focus.output; } }",
        "bindings { bind \"Super+Alt+Right\" { focus.output direction=\"right\" name=\"DP-1\"; } }",
        "bindings { bind \"Super+Alt+Right\" { focus.output direction=\"diagonal\"; } }",
        "bindings { bind \"Super+Alt+Right\" { window.move_to_output name=\"\"; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-multi-output.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn warp_mouse_to_focus_and_window_center_parse_and_validate() {
    assert!(!Settings::defaults().pointer.warp_mouse_to_focus);
    let parsed = Settings::parse(
        Path::new("warp-center.kdl"),
        r#"
        pointer {
            warp-mouse-to-focus #true
        }
        bindings {
            bind "Super+C" { window.center; }
        }
        "#,
    )
    .unwrap();
    assert!(parsed.pointer.warp_mouse_to_focus);
    assert_eq!(
        parsed.bindings[&Chord::parse("Super+C").unwrap()].action,
        Action::Window(Shortcut::Center)
    );
    for invalid in [
        "pointer { warp-mouse-to-focus \"yes\"; }",
        "bindings { bind \"Super+C\" { window.center 1; } }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-warp-center.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn include_merges_nested_files_handles_optional_and_rejects_cycles_or_errors_with_file_path() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("conf.d");
    std::fs::create_dir(&sub).unwrap();
    let outputs_file = sub.join("outputs.kdl");
    let rules_file = sub.join("rules.kdl");
    let root_file = dir.path().join("config.kdl");

    std::fs::write(
        &outputs_file,
        r#"
        output-defaults { scale 1.5; }
        output "DP-1" { vrr "on-demand"; }
        include "rules.kdl"
        "#,
    )
    .unwrap();
    std::fs::write(
        &rules_file,
        r#"
        window-rules {
            rule app-id="foot" { opacity 0.9; }
        }
        "#,
    )
    .unwrap();
    std::fs::write(
        &root_file,
        r#"
        include "conf.d/outputs.kdl"
        include "local.kdl" optional=#true
        keyboard { operation { fine-step 7; } }
        "#,
    )
    .unwrap();

    let selection = FileSelection {
        path: root_file.clone(),
        watch: false,
        explicit: true,
    };
    let (loaded, watched) = selection.load_required_with_watched();
    let settings = loaded.unwrap();
    assert_eq!(settings.steps.fine, 7);
    assert_eq!(
        settings.configured_output("DP-1").scale,
        Some(afar_core::wayland::OutputScale::new(1.5).unwrap())
    );
    assert_eq!(settings.window_rules.len(), 1);
    assert!(watched.contains(&outputs_file));
    assert!(watched.contains(&rules_file));
    assert!(watched.contains(&dir.path().join("local.kdl")));

    // Missing required include fails with clear error.
    let missing_err = Settings::parse(&root_file, r#"include "missing.kdl""#).unwrap_err();
    assert!(missing_err.message.contains("cannot read include"));

    // Error inside an included file reports the included file's own path and line.
    std::fs::write(&rules_file, "\npointer { edge-threshold -5; }\n").unwrap();
    let inner_err = selection.load_required().unwrap_err();
    assert_eq!(inner_err.path, rules_file);
    assert_eq!(inner_err.line, 2);

    // Cyclic includes (a -> b -> a) are rejected cleanly.
    let a = dir.path().join("a.kdl");
    let b = dir.path().join("b.kdl");
    std::fs::write(&a, r#"include "b.kdl""#).unwrap();
    std::fs::write(&b, r#"include "a.kdl""#).unwrap();
    let cycle_err = Settings::parse(&a, r#"include "b.kdl""#).unwrap_err();
    assert!(
        cycle_err.message.contains("cyclic include"),
        "unexpected error: {cycle_err}"
    );
}

#[test]
fn output_enabled_parses_booleans_and_rejects_invalid_values_or_defaults() {
    let parsed = Settings::parse(
        Path::new("output-enabled.kdl"),
        r#"
        output "drm-226-0-eDP-1" {
            enabled #false
        }
        output "drm-226-0-DP-1" {
            enabled #true
            scale 1.25
        }
        "#,
    )
    .unwrap();
    assert_eq!(parsed.configured_output("drm-226-0-eDP-1").enabled, Some(false));
    assert_eq!(parsed.configured_output("drm-226-0-DP-1").enabled, Some(true));
    assert_eq!(parsed.configured_output("drm-226-0-HDMI-A-1").enabled, None);

    for invalid in [
        "output \"DP-1\" { enabled \"off\"; }",
        "output \"DP-1\" { enabled #false; enabled #true; }",
        "output-defaults { enabled #false; }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-output-enabled.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}

#[test]
fn gpu_configuration_parses_validates_and_roundtrips_updates_without_losing_offload() {
    assert_eq!(Settings::defaults().gpu.mode, afar_core::backend::GpuMode::Hybrid);
    let parsed = Settings::parse(
        Path::new("gpu.kdl"),
        r#"
        gpu {
            mode "discrete"
            render-device "/dev/dri/renderD129"
            offload "blender" "steam"
            offload "game-*"
        }
        "#,
    )
    .unwrap();
    assert_eq!(parsed.gpu.mode, afar_core::backend::GpuMode::Discrete);
    assert_eq!(
        parsed.gpu.render_device.as_deref(),
        Some(Path::new("/dev/dri/renderD129"))
    );
    assert_eq!(parsed.gpu.offload, vec!["blender", "steam", "game-*"]);

    // Updating mode and clearing render-device must preserve offload patterns.
    let updated_kdl = parsed.with_gpu_update(afar_core::backend::GpuMode::Hybrid, Some(None));
    let reparsed = Settings::parse(Path::new("gpu-updated.kdl"), &updated_kdl).unwrap();
    assert_eq!(reparsed.gpu.mode, afar_core::backend::GpuMode::Hybrid);
    assert_eq!(reparsed.gpu.render_device, None);
    assert_eq!(reparsed.gpu.offload, vec!["blender", "steam", "game-*"]);

    // Updating a config that had no gpu block inserts a valid gpu block.
    let inserted_kdl = Settings::defaults().with_gpu_update(
        afar_core::backend::GpuMode::Discrete,
        Some(Some(Path::new("/dev/dri/renderD129"))),
    );
    let inserted = Settings::parse(Path::new("gpu-inserted.kdl"), &inserted_kdl).unwrap();
    assert_eq!(inserted.gpu.mode, afar_core::backend::GpuMode::Discrete);
    assert_eq!(
        inserted.gpu.render_device.as_deref(),
        Some(Path::new("/dev/dri/renderD129"))
    );

    for invalid in [
        "gpu { mode \"turbo\"; }",
        "gpu { mode \"hybrid\"; mode \"discrete\"; }",
        "gpu { render-device \"renderD129\"; }",
        "gpu { render-device \"\"; }",
        "gpu { offload; }",
        "gpu { offload \"\"; }",
        "gpu { unknown #true; }",
    ] {
        assert!(
            Settings::parse(Path::new("invalid-gpu.kdl"), invalid).is_err(),
            "expected failure for {invalid}"
        );
    }
}
