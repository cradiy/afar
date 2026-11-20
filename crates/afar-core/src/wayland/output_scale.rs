use std::{collections::BTreeMap, fmt};

use smithay::{
    output::{Mode, WeakOutput},
    utils::{Logical, Physical, Point, Size},
};

use super::{State, WaylandServer};

pub(super) type RuntimeOutputGeometry = (
    WeakOutput,
    Option<OutputScale>,
    Option<Point<i32, Logical>>,
    Option<Mode>,
);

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
    pub fn validate_configured_output_scales(
        &self,
        scales: &BTreeMap<String, OutputScale>,
    ) -> Result<(), OutputScaleError> {
        for output in self.state.outputs.iter() {
            output
                .scaling
                .configured(scales.get(&output.output.name()).copied())
                .validate(output.configuration.size)?;
        }
        Ok(())
    }

    /// Validate all heads before applying any. A changed configured value
    /// retires that head's runtime override; unchanged values preserve it.
    pub fn configure_output_scales(
        &mut self,
        scales: &BTreeMap<String, OutputScale>,
    ) -> Result<bool, OutputScaleError> {
        self.validate_configured_output_scales(scales)?;
        let next: Vec<_> = self
            .state
            .outputs
            .iter_mut()
            .map(|output| {
                output.scaling = output
                    .scaling
                    .configured(scales.get(&output.output.name()).copied());
                let mut configuration = output.configuration;
                configuration.scale = output.scaling.value();
                (output.output.downgrade(), configuration)
            })
            .collect();
        let mut changed = false;
        for (identity, configuration) in next {
            changed |= self
                .state
                .stage_output_configuration(&identity, configuration);
        }
        if changed {
            self.state.refresh_output_configuration();
        }
        Ok(changed)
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
        let identity = self.outputs.named(name).unwrap().output.downgrade();
        if self.stage_runtime_output_geometry(&[(identity, Some(scale), None, None)]) {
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
        for (identity, scale, position, mode) in geometry {
            let output = self.outputs.get_mut(identity).unwrap();
            let mut configuration = output.configuration;
            if let Some(scale) = scale {
                output.scaling.runtime = Some(*scale);
                configuration.scale = scale.value();
            }
            if let Some(position) = position {
                configuration.location = *position;
            }
            if let Some(mode) = mode {
                configuration.size = mode.size;
                configuration.refresh_millihertz = mode.refresh;
            }
            changed |= self.stage_output_configuration(identity, configuration);
        }
        changed
    }
}
