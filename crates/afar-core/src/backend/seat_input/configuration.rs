use std::{collections::BTreeMap, sync::Arc};

use smithay::reexports::input::{AccelProfile, Device, DeviceCapability, DeviceConfigError};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AccelSpeed(f64);
impl AccelSpeed {
    pub fn new(value: f64) -> Result<Self, &'static str> {
        if value.is_finite() && (-1. ..=1.).contains(&value) {
            Ok(Self(value))
        } else {
            Err("accel-speed must be a finite number between -1 and 1")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccelerationProfile {
    Adaptive,
    Flat,
}
impl AccelerationProfile {
    fn native(self) -> AccelProfile {
        match self {
            Self::Adaptive => AccelProfile::Adaptive,
            Self::Flat => AccelProfile::Flat,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct DeviceParameters {
    pub accel_speed: Option<AccelSpeed>,
    pub accel_profile: Option<AccelerationProfile>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
    pub tap: Option<bool>,
    pub tap_drag: Option<bool>,
    pub disable_while_typing: Option<bool>,
}
impl DeviceParameters {
    fn overlay(self, other: Self) -> Self {
        Self {
            accel_speed: other.accel_speed.or(self.accel_speed),
            accel_profile: other.accel_profile.or(self.accel_profile),
            natural_scroll: other.natural_scroll.or(self.natural_scroll),
            left_handed: other.left_handed.or(self.left_handed),
            tap: other.tap.or(self.tap),
            tap_drag: other.tap_drag.or(self.tap_drag),
            disable_while_typing: other.disable_while_typing.or(self.disable_while_typing),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct InputConfiguration {
    pub mouse: DeviceParameters,
    pub touchpad: DeviceParameters,
    pub devices: BTreeMap<String, DeviceParameters>,
}

pub(super) struct Pointer {
    device: Device,
    touchpad: bool,
    requested: Option<DeviceParameters>,
}
impl Pointer {
    pub fn new(device: &Device, configuration: &InputConfiguration) -> Option<Self> {
        if !device.has_capability(DeviceCapability::Pointer) {
            return None;
        }
        let udev = match smithay::reexports::udev::Device::from_subsystem_sysname(
            "input".into(),
            device.sysname().into(),
        ) {
            Ok(udev) => udev,
            Err(error) => {
                log::warn!(
                    "Cannot configure input device {:?} ({}): {error}",
                    device.name(),
                    device.sysname()
                );
                return None;
            }
        };
        let touchpad = udev
            .property_value("ID_INPUT_TOUCHPAD")
            .is_some_and(|value| value == "1");
        let mut pointer = Self {
            device: device.clone(),
            touchpad,
            requested: None,
        };
        pointer.configure(configuration);
        Some(pointer)
    }
    pub fn matches(&self, device: &Device) -> bool {
        self.device == *device
    }

    pub fn configure(&mut self, configuration: &InputConfiguration) {
        let base = if self.touchpad {
            configuration.touchpad
        } else {
            configuration.mouse
        };
        let requested = base.overlay(
            configuration
                .devices
                .get(self.device.name().as_ref())
                .copied()
                .unwrap_or_default(),
        );
        if self.requested == Some(requested) {
            return;
        }
        self.requested = Some(requested);
        let device = &mut self.device;
        macro_rules! setting {
            ($name:literal, $requested:expr, $available:expr, $default:expr, $current:expr, $set:ident) => {
                if $available {
                    let value = $requested.unwrap_or_else(|| $default);
                    if $current != value {
                        if let Err(error) = device.$set(value) {
                            report(device, $name, error);
                        }
                    }
                } else if $requested.is_some() {
                    report(device, $name, DeviceConfigError::Unsupported);
                }
            };
        }
        setting!(
            "accel-speed",
            requested.accel_speed.map(|speed| speed.0),
            device.config_accel_is_available(),
            device.config_accel_default_speed(),
            device.config_accel_speed(),
            config_accel_set_speed
        );
        let profile = requested
            .accel_profile
            .map(AccelerationProfile::native)
            .or_else(|| device.config_accel_default_profile());
        if let Some(profile) = profile {
            if device.config_accel_profiles().contains(&profile) {
                if device.config_accel_profile() != Some(profile)
                    && let Err(error) = device.config_accel_set_profile(profile)
                {
                    report(device, "accel-profile", error);
                }
            } else if requested.accel_profile.is_some() {
                report(device, "accel-profile", DeviceConfigError::Unsupported);
            }
        }
        setting!(
            "natural-scroll",
            requested.natural_scroll,
            device.config_scroll_has_natural_scroll(),
            device.config_scroll_default_natural_scroll_enabled(),
            device.config_scroll_natural_scroll_enabled(),
            config_scroll_set_natural_scroll_enabled
        );
        setting!(
            "left-handed",
            requested.left_handed,
            device.config_left_handed_is_available(),
            device.config_left_handed_default(),
            device.config_left_handed(),
            config_left_handed_set
        );
        setting!(
            "tap",
            requested.tap,
            device.config_tap_finger_count() > 0,
            true,
            device.config_tap_enabled(),
            config_tap_set_enabled
        );
        setting!(
            "tap-drag",
            requested.tap_drag,
            device.config_tap_finger_count() > 0,
            true,
            device.config_tap_drag_enabled(),
            config_tap_set_drag_enabled
        );
        setting!(
            "disable-while-typing",
            requested.disable_while_typing,
            device.config_dwt_is_available(),
            device.config_dwt_default_enabled(),
            device.config_dwt_enabled(),
            config_dwt_set_enabled
        );
        log::info!(target: "afar::interaction", "Input configured device={:?} sysname={} touchpad={} accel_speed={} accel_profile={:?} natural_scroll={} left_handed={} tap={} tap_drag={} disable_while_typing={}",
            device.name(), device.sysname(), self.touchpad, device.config_accel_speed(), device.config_accel_profile(),
            device.config_scroll_natural_scroll_enabled(), device.config_left_handed(), device.config_tap_enabled(),
            device.config_tap_drag_enabled(), device.config_dwt_enabled());
    }
}
fn report(device: &Device, setting: &str, error: DeviceConfigError) {
    log::warn!(
        "Input configuration device={:?} sysname={} setting={} failed: {:?}",
        device.name(),
        device.sysname(),
        setting,
        error
    );
}

pub(super) fn synchronize(
    current: &mut Arc<InputConfiguration>,
    next: &Arc<InputConfiguration>,
    pointers: &mut [Pointer],
) {
    if Arc::ptr_eq(current, next) {
        return;
    }
    if current.as_ref() != next.as_ref() {
        for pointer in pointers {
            pointer.configure(next);
        }
    }
    *current = next.clone();
}

#[cfg(test)]
mod tests;
