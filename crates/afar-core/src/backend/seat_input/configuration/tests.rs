use super::*;
use rustix::fs::{Mode, OFlags, open};
use smithay::reexports::input::{Libinput, LibinputInterface};
use std::{os::fd::OwnedFd, path::Path};

struct Interface;
impl LibinputInterface for Interface {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        open(path, OFlags::from_bits_retain(flags as u32), Mode::empty())
            .map_err(|error| -error.raw_os_error())
    }
    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(fd);
    }
}
fn run(path: &Path, touchpad: bool) {
    let mut context = Libinput::new_from_path(Interface);
    let device = context
        .path_add_device(path.to_str().unwrap())
        .expect("input device must be accessible to this isolated context");
    let mut pointer = Pointer::new(&device, &InputConfiguration::default()).unwrap();
    assert_eq!(pointer.touchpad, touchpad);
    if device.config_scroll_has_natural_scroll() {
        assert_eq!(
            device.config_scroll_natural_scroll_enabled(),
            touchpad,
            "touchpad content follows fingers; a mouse keeps traditional wheel direction"
        );
    }
    let speed = if device.config_accel_is_available() {
        Some(AccelSpeed::new(0.35).unwrap())
    } else {
        None
    };
    let natural = device
        .config_scroll_has_natural_scroll()
        .then_some(!touchpad);
    let left = device
        .config_left_handed_is_available()
        .then(|| !device.config_left_handed_default());
    let tap = (device.config_tap_finger_count() > 0).then_some(false);
    let dwt = device
        .config_dwt_is_available()
        .then(|| !device.config_dwt_default_enabled());
    let profile = device
        .config_accel_profiles()
        .contains(&AccelProfile::Flat)
        .then_some(AccelerationProfile::Flat);
    let requested = DeviceParameters {
        accel_speed: speed,
        accel_profile: profile,
        natural_scroll: natural,
        left_handed: left,
        tap,
        tap_drag: tap,
        disable_while_typing: dwt,
        ..Default::default()
    };
    let mut configuration = InputConfiguration::default();
    if touchpad {
        configuration.touchpad = requested;
    } else {
        configuration.mouse = requested;
    }
    pointer.configure(&configuration);
    if speed.is_some() {
        assert_eq!(device.config_accel_speed(), 0.35);
    }
    if natural.is_some() {
        assert_eq!(Some(device.config_scroll_natural_scroll_enabled()), natural);
    }
    if left.is_some() {
        assert_eq!(Some(device.config_left_handed()), left);
    }
    if tap.is_some() {
        assert!(!device.config_tap_enabled());
        assert!(!device.config_tap_drag_enabled());
    }
    if profile.is_some() {
        assert_eq!(device.config_accel_profile(), Some(AccelProfile::Flat));
    }
    if dwt.is_some() {
        assert_eq!(Some(device.config_dwt_enabled()), dwt);
    }

    let name = device.name().into_owned();
    configuration.devices.insert(
        format!("{name} [unmatched]"),
        DeviceParameters {
            accel_speed: Some(AccelSpeed::new(-0.4).unwrap()),
            ..Default::default()
        },
    );
    pointer.configure(&configuration);
    if speed.is_some() {
        assert_eq!(
            device.config_accel_speed(),
            0.35,
            "device names match exactly"
        );
    }
    configuration.devices.insert(
        name.clone(),
        DeviceParameters {
            accel_speed: Some(AccelSpeed::new(-0.4).unwrap()),
            ..Default::default()
        },
    );
    pointer.configure(&configuration);
    if speed.is_some() {
        assert_eq!(device.config_accel_speed(), -0.4);
    }
    if natural.is_some() {
        assert_eq!(
            Some(device.config_scroll_natural_scroll_enabled()),
            natural,
            "unspecified device fields inherit their class"
        );
        configuration.devices.get_mut(&name).unwrap().natural_scroll = Some(touchpad);
        pointer.configure(&configuration);
        assert_eq!(
            device.config_scroll_natural_scroll_enabled(),
            touchpad,
            "a named device overrides its class scroll direction"
        );
    }
    pointer.configure(&InputConfiguration::default());
    if speed.is_some() {
        assert_eq!(
            device.config_accel_speed(),
            device.config_accel_default_speed()
        );
    }
    if natural.is_some() {
        assert_eq!(
            device.config_scroll_natural_scroll_enabled(),
            touchpad,
            "removing overrides restores the device-class default"
        );
    }
    if left.is_some() {
        assert_eq!(
            device.config_left_handed(),
            device.config_left_handed_default()
        );
    }
    if profile.is_some() {
        assert_eq!(
            device.config_accel_profile(),
            device.config_accel_default_profile()
        );
    }
    if dwt.is_some() {
        assert_eq!(
            device.config_dwt_enabled(),
            device.config_dwt_default_enabled()
        );
    }
    if tap.is_some() {
        assert!(device.config_tap_enabled());
        assert!(device.config_tap_drag_enabled());
    }
    context.path_remove_device(device);
    drop(pointer);
    let replacement = context.path_add_device(path.to_str().unwrap()).unwrap();
    let _configured = Pointer::new(&replacement, &configuration).unwrap();
    if speed.is_some() {
        assert_eq!(
            replacement.config_accel_speed(),
            -0.4,
            "new device instances receive the retained named configuration"
        );
    }
    if natural.is_some() {
        assert_eq!(
            Some(replacement.config_scroll_natural_scroll_enabled()),
            Some(touchpad)
        );
    }
    if tap.is_some() {
        assert!(!replacement.config_tap_enabled());
    }
    context.path_remove_device(replacement);
}

#[test]
fn scroll_factor_validation_and_device_override_inheritance() {
    assert!(ScrollFactor::new(0.04).is_err());
    assert!(ScrollFactor::new(20.1).is_err());
    assert!(ScrollFactor::new(f64::NAN).is_err());
    assert!(ScrollFactor::new(f64::INFINITY).is_err());
    assert_eq!(ScrollFactor::new(0.05).unwrap().get(), 0.05);
    assert_eq!(ScrollFactor::new(20.0).unwrap().get(), 20.0);

    let mut config = InputConfiguration::default();
    assert_eq!(config.scroll_factor_for("Any Mouse", false), 1.0);
    assert_eq!(config.scroll_factor_for("Any Touchpad", true), 1.0);

    config.mouse.scroll_factor = Some(ScrollFactor::new(1.5).unwrap());
    config.touchpad.scroll_factor = Some(ScrollFactor::new(0.6).unwrap());
    config.devices.insert(
        "Special Mouse".into(),
        DeviceParameters {
            scroll_factor: Some(ScrollFactor::new(2.25).unwrap()),
            click_method: Some(ClickMethod::Clickfinger),
            middle_emulation: Some(true),
            ..Default::default()
        },
    );
    assert_eq!(config.scroll_factor_for("Other Mouse", false), 1.5);
    assert_eq!(config.scroll_factor_for("Touchpad", true), 0.6);
    assert_eq!(config.scroll_factor_for("Special Mouse", false), 2.25);
}

#[test]
#[ignore = "requires AFAR_TEST_MOUSE_DEVICE; uses a separate libinput context without injecting events"]
fn native_mouse_configuration_applies_overrides_and_restores_defaults() {
    run(
        Path::new(&std::env::var_os("AFAR_TEST_MOUSE_DEVICE").unwrap()),
        false,
    );
}
#[test]
#[ignore = "requires AFAR_TEST_TOUCHPAD_DEVICE; uses a separate libinput context without injecting events"]
fn native_touchpad_configuration_applies_overrides_and_restores_defaults() {
    run(
        Path::new(&std::env::var_os("AFAR_TEST_TOUCHPAD_DEVICE").unwrap()),
        true,
    );
}
