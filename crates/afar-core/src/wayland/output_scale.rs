use std::{collections::BTreeMap, fmt};

use smithay::{
    output::{Mode, WeakOutput},
    utils::{Logical, Physical, Point, Size, Transform},
};

use super::{OutputConfiguration, State, WaylandServer};

const MODE_REFRESH_TOLERANCE_MHZ: i32 = 500;

/// Desired mode constraint from user configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputModePreference {
    pub width: i32,
    pub height: i32,
    pub refresh_millihertz: Option<i32>,
}

impl OutputModePreference {
    /// Selects the closest matching mode advertised by an output head.
    pub fn select(self, modes: &[Mode], preferred: Option<Mode>) -> Option<Mode> {
        let matching = || {
            modes
                .iter()
                .copied()
                .filter(|mode| mode.size.w == self.width && mode.size.h == self.height)
        };
        let Some(target) = self.refresh_millihertz else {
            return preferred
                .filter(|mode| mode.size.w == self.width && mode.size.h == self.height)
                .or_else(|| matching().max_by_key(|mode| mode.refresh));
        };
        if let Some(exact) = matching().find(|mode| mode.refresh == target) {
            return Some(exact);
        }
        matching()
            .filter(|mode| mode.refresh.abs_diff(target) <= MODE_REFRESH_TOLERANCE_MHZ as u32)
            .min_by_key(|mode| {
                (
                    mode.refresh.abs_diff(target),
                    std::cmp::Reverse(mode.refresh),
                )
            })
    }
}

/// Variable refresh rate (Adaptive Sync) policy for a configured output.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum OutputVrr {
    #[default]
    Off,
    On,
    OnDemand,
}

/// Static configuration overrides for a named output head.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ConfiguredOutput {
    pub enabled: Option<bool>,
    pub scale: Option<OutputScale>,
    pub mode: Option<OutputModePreference>,
    pub position: Option<Point<i32, Logical>>,
    pub transform: Option<Transform>,
    pub vrr: Option<OutputVrr>,
    pub allow_tearing: Option<bool>,
}

#[derive(Default, Clone, Copy)]
pub(super) struct OutputConfigState {
    pub mode: Option<OutputModePreference>,
    pub position: Option<Point<i32, Logical>>,
    pub transform: Option<Transform>,
    pub pending_mode: Option<Mode>,
    pub vrr: Option<OutputVrr>,
    pub allow_tearing: Option<bool>,
}

pub(super) struct RuntimeOutputGeometry {
    pub output: WeakOutput,
    pub configuration: OutputConfiguration,
    pub scale_override: Option<OutputScale>,
    pub vrr_override: Option<OutputVrr>,
}

/// A scale representable by the fractional-scale protocol, in 1/120 units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputScale(u32);

impl OutputScale {
    pub fn new(value: f64) -> Result<Self, OutputScaleError> {
        let units = (value * 120.).round();
        if !value.is_finite()
            || value <= 0.
            || units < 1.
            || units > u32::MAX as f64
            || units / 120. > f64::from(i32::MAX) / 256.
        {
            return Err(OutputScaleError::Invalid);
        }
        Ok(Self(units as u32))
    }

    pub fn value(self) -> f64 {
        f64::from(self.0) / 120.
    }

    pub(super) fn fits(self, size: Size<i32, Physical>) -> Result<(), OutputScaleError> {
        if self.value() > f64::from(size.w.min(size.h)) {
            return Err(OutputScaleError::TooLarge);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputScaleError {
    Invalid,
    TooLarge,
    UnsupportedMode,
    DynamicMode,
    DynamicDisable,
    NotFound,
    Locked,
    Inactive,
}
impl fmt::Display for OutputScaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => {
                "Scale must be finite, positive and representable in nonzero 1/120 units"
            }
            Self::TooLarge => {
                "Scale would make the output's logical width or height smaller than one"
            }
            Self::UnsupportedMode => "Output does not advertise the requested mode",
            Self::DynamicMode => "Output mode cannot be configured on a dynamic output",
            Self::DynamicDisable => "Output cannot be disabled on a dynamic output",
            Self::NotFound => "Output does not exist",
            Self::Locked => "Output scale cannot change while the session is locked",
            Self::Inactive => "Output scale cannot change while input is inactive",
        })
    }
}
impl std::error::Error for OutputScaleError {}

#[derive(Clone, Copy)]
pub(super) struct Scaling {
    pub natural: f64,
    configured: Option<OutputScale>,
    runtime: Option<OutputScale>,
}
impl Scaling {
    pub fn new(natural: f64) -> Self {
        Self {
            natural,
            configured: None,
            runtime: None,
        }
    }
    pub fn value(self) -> f64 {
        self.runtime
            .or(self.configured)
            .map_or(self.natural, OutputScale::value)
    }
    fn configured(self, configured: Option<OutputScale>) -> Self {
        if self.configured == configured {
            self
        } else {
            Self {
                natural: self.natural,
                configured,
                runtime: None,
            }
        }
    }
    fn validate(self, size: Size<i32, Physical>) -> Result<(), OutputScaleError> {
        if let Some(scale) = self.runtime.or(self.configured) {
            scale.fits(size)?;
        }
        Ok(())
    }
}

impl WaylandServer {
    pub fn validate_configured_outputs(
        &self,
        outputs: &BTreeMap<String, ConfiguredOutput>,
    ) -> Result<(), OutputScaleError> {
        for output in self.state.outputs.iter() {
            let configured = outputs
                .get(&output.output.name())
                .copied()
                .unwrap_or_default();
            if output.dynamic_mode && configured.enabled == Some(false) {
                return Err(OutputScaleError::DynamicDisable);
            }
            let target_size = if let Some(preference) = configured.mode {
                if output.dynamic_mode {
                    return Err(OutputScaleError::DynamicMode);
                }
                preference
                    .select(&output.output.modes(), output.output.preferred_mode())
                    .ok_or(OutputScaleError::UnsupportedMode)?
                    .size
            } else {
                output.configuration.size
            };
            output
                .scaling
                .configured(configured.scale)
                .validate(target_size)?;
        }
        Ok(())
    }

    /// Validate all heads before applying any. Unchanged configured entries
    /// preserve runtime overrides on that head.
    pub fn configure_outputs(
        &mut self,
        outputs: &BTreeMap<String, ConfiguredOutput>,
    ) -> Result<bool, OutputScaleError> {
        self.validate_configured_outputs(outputs)?;
        let mut changed = false;
        let mut position_changed = false;
        let mut presentation_policy_changed = false;
        let next: Vec<_> = self
            .state
            .outputs
            .iter_mut()
            .map(|output| {
                let configured = outputs
                    .get(&output.output.name())
                    .copied()
                    .unwrap_or_default();
                output.scaling = output.scaling.configured(configured.scale);
                let mut configuration = output.configuration;
                configuration.scale = output.scaling.value();
                if configured.transform != output.config.transform {
                    output.config.transform = configured.transform;
                    configuration.transform = configured.transform.unwrap_or(Transform::Normal);
                }
                if configured.position != output.config.position {
                    output.config.position = configured.position;
                    position_changed = true;
                    if let Some(position) = configured.position {
                        configuration.location = position;
                    }
                }
                if configured.mode != output.config.mode {
                    output.config.mode = configured.mode;
                    output.config.pending_mode = configured.mode.and_then(|preference| {
                        let target = preference
                            .select(&output.output.modes(), output.output.preferred_mode())
                            .expect("configured mode was validated");
                        (target
                            != Mode {
                                size: configuration.size,
                                refresh: configuration.refresh_millihertz,
                            })
                        .then_some(target)
                    });
                }
                if configured.vrr != output.config.vrr {
                    output.config.vrr = configured.vrr;
                    output.runtime_vrr = None;
                    presentation_policy_changed = true;
                }
                if configured.allow_tearing != output.config.allow_tearing {
                    output.config.allow_tearing = configured.allow_tearing;
                    presentation_policy_changed = true;
                }
                (output.output.downgrade(), configuration)
            })
            .collect();
        for (identity, configuration) in next {
            changed |= self
                .state
                .stage_output_configuration(&identity, configuration);
        }
        if changed || position_changed || presentation_policy_changed {
            self.state.output_update = true;
        }
        if changed {
            self.state.refresh_output_configuration();
        } else if presentation_policy_changed {
            self.state.refresh_output_management();
        }
        Ok(changed || position_changed || presentation_policy_changed)
    }

    /// Report whether `identity`'s hardware connector supports variable refresh
    /// rate so `zwlr_output_management_v1` v4 can validate `adaptive_sync`
    /// requests accurately.
    pub fn set_output_vrr_supported(&mut self, identity: &WeakOutput, supported: bool) {
        let Some(output) = self.state.outputs.get_mut(identity) else {
            return;
        };
        if output.vrr_supported == supported {
            return;
        }
        output.vrr_supported = supported;
        if !supported {
            output.runtime_vrr = None;
        }
        self.state.refresh_output_management();
    }

    pub fn has_pending_configured_output_modes(&self) -> bool {
        self.state
            .outputs
            .iter()
            .any(|output| output.config.pending_mode.is_some())
    }

    pub fn pending_configured_output_mode(&self) -> Option<(WeakOutput, Mode)> {
        self.state.outputs.iter().find_map(|output| {
            output
                .config
                .pending_mode
                .map(|mode| (output.output.downgrade(), mode))
        })
    }

    pub fn clear_pending_configured_output_mode(&mut self, identity: &WeakOutput) {
        if let Some(output) = self.state.outputs.get_mut(identity) {
            output.config.pending_mode = None;
        }
    }

    pub fn set_output_scale(
        &mut self,
        name: &str,
        scale: OutputScale,
    ) -> Result<f64, OutputScaleError> {
        self.state.set_output_scale(name, scale)
    }
}

impl State {
    pub(super) fn check_output_scale(
        &self,
        name: &str,
        scale: OutputScale,
    ) -> Result<(), OutputScaleError> {
        let output = self.outputs.named(name).ok_or(OutputScaleError::NotFound)?;
        if self.session_lock.active() {
            return Err(OutputScaleError::Locked);
        }
        if self.input_activity != super::InputActivity::Enabled {
            return Err(OutputScaleError::Inactive);
        }
        scale.fits(output.configuration.size)
    }

    pub(super) fn set_output_scale(
        &mut self,
        name: &str,
        scale: OutputScale,
    ) -> Result<f64, OutputScaleError> {
        self.check_output_scale(name, scale)?;
        let output = self.outputs.named(name).unwrap();
        if self.stage_runtime_output_geometry(&[RuntimeOutputGeometry {
            output: output.output.downgrade(),
            configuration: OutputConfiguration {
                scale: scale.value(),
                ..output.configuration
            },
            scale_override: Some(scale),
            vrr_override: None,
        }]) {
            self.refresh_output_configuration();
        }
        Ok(scale.value())
    }

    /// All targets and geometry must be validated together on the owner loop.
    pub(super) fn stage_runtime_output_geometry(
        &mut self,
        geometry: &[RuntimeOutputGeometry],
    ) -> bool {
        let mut changed = false;
        let mut vrr_changed = false;
        for change in geometry {
            if let Some(scale) = change.scale_override {
                self.outputs
                    .get_mut(&change.output)
                    .unwrap()
                    .scaling
                    .runtime = Some(scale);
            }
            if let Some(vrr) = change.vrr_override {
                let output = self.outputs.get_mut(&change.output).unwrap();
                if output.runtime_vrr != Some(vrr) {
                    output.runtime_vrr = Some(vrr);
                    vrr_changed = true;
                }
            }
            changed |= self.stage_output_configuration(&change.output, change.configuration);
        }
        if vrr_changed {
            self.output_update = true;
        }
        changed || vrr_changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wayland::{OutputDescription, OutputModeSet};

    fn mode(w: i32, h: i32, refresh: i32) -> Mode {
        Mode {
            size: (w, h).into(),
            refresh,
        }
    }

    #[test]
    fn mode_preference_matches_exact_nearest_millihertz_or_preferred_refresh() {
        let m60_exact = mode(2560, 1440, 60_000);
        let m59 = mode(2560, 1440, 59_951);
        let m144 = mode(2560, 1440, 143_998);
        let m1080 = mode(1920, 1080, 60_000);
        let modes = [m1080, m59, m144];

        assert_eq!(
            OutputModePreference {
                width: 2560,
                height: 1440,
                refresh_millihertz: Some(144_000),
            }
            .select(&modes, Some(m59)),
            Some(m144)
        );
        assert_eq!(
            OutputModePreference {
                width: 2560,
                height: 1440,
                refresh_millihertz: Some(60_000),
            }
            .select(&[m1080, m59, m60_exact], Some(m59)),
            Some(m60_exact)
        );
        assert_eq!(
            OutputModePreference {
                width: 2560,
                height: 1440,
                refresh_millihertz: None,
            }
            .select(&modes, Some(m59)),
            Some(m59)
        );
        assert_eq!(
            OutputModePreference {
                width: 2560,
                height: 1440,
                refresh_millihertz: None,
            }
            .select(&modes, Some(m1080)),
            Some(m144)
        );
        assert_eq!(
            OutputModePreference {
                width: 2560,
                height: 1440,
                refresh_millihertz: Some(120_000),
            }
            .select(&modes, Some(m59)),
            None
        );
    }

    #[test]
    fn configure_outputs_validates_fixed_modes_scale_position_and_transform() {
        let mut server = WaylandServer::new().unwrap();
        let m1080 = mode(1920, 1080, 60_000);
        let m4k = mode(3840, 2160, 60_000);
        assert!(server.publish_output(
            OutputDescription {
                name: "DP-1".into(),
                modes: OutputModeSet::Fixed {
                    modes: vec![m4k, m1080],
                    preferred: Some(m4k),
                },
                ..OutputDescription::nested()
            },
            OutputConfiguration {
                size: m4k.size,
                refresh_millihertz: m4k.refresh,
                scale: 1.,
                location: (0, 0).into(),
                transform: Transform::Normal,
            },
        ));
        let dynamic = OutputDescription {
            name: "afar-nested-0".into(),
            ..OutputDescription::nested()
        };
        assert!(server.publish_output(
            dynamic,
            OutputConfiguration {
                size: (1280, 720).into(),
                refresh_millihertz: 0,
                scale: 1.,
                location: (0, 0).into(),
                transform: Transform::Normal,
            },
        ));

        let dynamic_mode = [(
            "afar-nested-0".into(),
            ConfiguredOutput {
                mode: Some(OutputModePreference {
                    width: 1280,
                    height: 720,
                    refresh_millihertz: None,
                }),
                ..Default::default()
            },
        )]
        .into();
        assert_eq!(
            server.validate_configured_outputs(&dynamic_mode),
            Err(OutputScaleError::DynamicMode)
        );

        let missing_mode = [(
            "DP-1".into(),
            ConfiguredOutput {
                mode: Some(OutputModePreference {
                    width: 1280,
                    height: 720,
                    refresh_millihertz: Some(60_000),
                }),
                ..Default::default()
            },
        )]
        .into();
        assert_eq!(
            server.validate_configured_outputs(&missing_mode),
            Err(OutputScaleError::UnsupportedMode)
        );

        let oversized_for_new_mode = [(
            "DP-1".into(),
            ConfiguredOutput {
                mode: Some(OutputModePreference {
                    width: 1920,
                    height: 1080,
                    refresh_millihertz: Some(60_000),
                }),
                scale: Some(OutputScale::new(1500.).unwrap()),
                ..Default::default()
            },
        )]
        .into();
        assert_eq!(
            server.validate_configured_outputs(&oversized_for_new_mode),
            Err(OutputScaleError::TooLarge)
        );

        let valid = [(
            "DP-1".into(),
            ConfiguredOutput {
                mode: Some(OutputModePreference {
                    width: 1920,
                    height: 1080,
                    refresh_millihertz: Some(60_000),
                }),
                scale: Some(OutputScale::new(1.5).unwrap()),
                position: Some((100, 50).into()),
                transform: Some(Transform::_90),
                ..Default::default()
            },
        )]
        .into();
        assert!(server.configure_outputs(&valid).unwrap());
        let dp1 = server
            .outputs()
            .find(|(output, _)| output.name() == "DP-1")
            .unwrap()
            .1;
        assert_eq!(dp1.scale, 1.5);
        assert_eq!(dp1.location, (100, 50).into());
        assert_eq!(dp1.transform, Transform::_90);
        let pending = server.pending_configured_output_mode().unwrap();
        assert_eq!(pending.1, m1080);

        // Runtime scale overrides survive unrelated config reloads.
        server
            .set_output_scale("DP-1", OutputScale::new(2.).unwrap())
            .unwrap();
        assert!(!server.configure_outputs(&valid).unwrap());
        assert_eq!(
            server
                .outputs()
                .find(|(output, _)| output.name() == "DP-1")
                .unwrap()
                .1
                .scale,
            2.
        );

        // Fixed KMS outputs accept enabled=false; dynamic outputs reject it.
        let disable_fixed = [(
            "DP-1".into(),
            ConfiguredOutput {
                enabled: Some(false),
                ..Default::default()
            },
        )]
        .into();
        assert!(server.validate_configured_outputs(&disable_fixed).is_ok());

        let disable_dynamic = [(
            "afar-nested-0".into(),
            ConfiguredOutput {
                enabled: Some(false),
                ..Default::default()
            },
        )]
        .into();
        assert_eq!(
            server.validate_configured_outputs(&disable_dynamic),
            Err(OutputScaleError::DynamicDisable)
        );
    }
}
