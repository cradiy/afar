use std::sync::Arc;

use super::{Error, KdlNode, KdlValue, Reader};
use afar_core::backend::{
    AccelSpeed, AccelerationProfile, ClickMethod, DeviceParameters, InputConfiguration, ScrollFactor,
};

impl Reader<'_> {
    pub(super) fn input(&self, node: &KdlNode) -> Result<Arc<InputConfiguration>, Error> {
        let mut configuration = InputConfiguration::default();
        let mut mouse = false;
        let mut touchpad = false;
        for node in self.children(node)?.nodes() {
            match node.name().value() {
                "mouse" | "touchpad" => {
                    self.shape(node, 0, &[], true)?;
                    let seen = if node.name().value() == "mouse" {
                        &mut mouse
                    } else {
                        &mut touchpad
                    };
                    if *seen {
                        return self.fail(node, "duplicate input device class");
                    }
                    *seen = true;
                    let parameters =
                        self.input_parameters(node, node.name().value() == "touchpad")?;
                    if node.name().value() == "mouse" {
                        configuration.mouse = parameters;
                    } else {
                        configuration.touchpad = parameters;
                    }
                }
                "device" => {
                    self.shape(node, 1, &[], true)?;
                    let name = node
                        .get(0)
                        .and_then(KdlValue::as_string)
                        .filter(|name| !name.is_empty() && !name.contains('\0'))
                        .ok_or_else(|| {
                            self.error(node, "device requires a nonempty name without NUL")
                        })?;
                    let parameters = self.input_parameters(node, true)?;
                    if configuration
                        .devices
                        .insert(name.to_owned(), parameters)
                        .is_some()
                    {
                        return self.fail(node, "duplicate input device name");
                    }
                }
                _ => return self.fail(node, "unknown input device class"),
            }
        }
        Ok(Arc::new(configuration))
    }

    fn input_parameters(&self, node: &KdlNode, touchpad: bool) -> Result<DeviceParameters, Error> {
        let children = self.children(node)?;
        self.unique(children)?;
        let mut parameters = DeviceParameters::default();
        for node in children.nodes() {
            match node.name().value() {
                "accel-speed" => {
                    self.shape(node, 1, &[], false)?;
                    let value = node
                        .get(0)
                        .and_then(|value| {
                            value
                                .as_float()
                                .or_else(|| value.as_integer().map(|value| value as f64))
                        })
                        .ok_or_else(|| self.error(node, "accel-speed requires a number"))?;
                    parameters.accel_speed =
                        Some(AccelSpeed::new(value).map_err(|message| self.error(node, message))?);
                }
                "accel-profile" => {
                    parameters.accel_profile = Some(match self.string(node)? {
                        "adaptive" => AccelerationProfile::Adaptive,
                        "flat" => AccelerationProfile::Flat,
                        _ => return self.fail(node, "accel-profile must be adaptive or flat"),
                    })
                }
                "natural-scroll" => parameters.natural_scroll = Some(self.boolean(node)?),
                "left-handed" => parameters.left_handed = Some(self.boolean(node)?),
                "tap" if touchpad => parameters.tap = Some(self.boolean(node)?),
                "tap-drag" if touchpad => parameters.tap_drag = Some(self.boolean(node)?),
                "disable-while-typing" if touchpad => {
                    parameters.disable_while_typing = Some(self.boolean(node)?)
                }
                "click-method" if touchpad => {
                    parameters.click_method = Some(match self.string(node)? {
                        "button-areas" => ClickMethod::ButtonAreas,
                        "clickfinger" => ClickMethod::Clickfinger,
                        _ => {
                            return self
                                .fail(node, "click-method must be button-areas or clickfinger");
                        }
                    })
                }
                "middle-emulation" => parameters.middle_emulation = Some(self.boolean(node)?),
                "scroll-factor" => {
                    self.shape(node, 1, &[], false)?;
                    let value = node
                        .get(0)
                        .and_then(|value| {
                            value
                                .as_float()
                                .or_else(|| value.as_integer().map(|value| value as f64))
                        })
                        .ok_or_else(|| self.error(node, "scroll-factor requires a number"))?;
                    parameters.scroll_factor = Some(
                        ScrollFactor::new(value).map_err(|message| self.error(node, message))?,
                    );
                }
                _ => return self.fail(node, "unknown input setting for this device class"),
            }
        }
        Ok(parameters)
    }
}
