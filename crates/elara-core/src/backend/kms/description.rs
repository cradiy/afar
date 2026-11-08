use smithay::{
    output::{Mode, PhysicalProperties},
    reexports::drm::control::{Mode as DrmMode, ModeTypeFlags, connector},
};

use super::{DrmOutputSnapshot, KmsDevice, KmsError, KmsFramebuffer, KmsOutputId};
use crate::wayland::{OutputDescription, OutputModeSet};

impl<F: KmsFramebuffer> KmsDevice<F> {
    /// Describe the selected mode and connector from this device's accepted
    /// snapshot. This is configuration metadata, not proof of presentation.
    pub fn describe_output(
        &self,
        snapshot: &DrmOutputSnapshot,
        id: &KmsOutputId,
    ) -> Result<(OutputDescription, Mode), KmsError> {
        if snapshot.probe() != &self.probe {
            return Err(KmsError::DeviceInstance);
        }
        let output = self.output(id).ok_or(KmsError::UnknownOutput)?;
        let connector = snapshot
            .connectors()
            .iter()
            .find(|connector| {
                connector.handle == output.connector
                    && connector.state == connector::State::Connected
                    && connector.modes.contains(&output.pending_mode)
            })
            .ok_or(KmsError::ModeUnavailable(output.connector))?;
        let modes = connector
            .modes
            .iter()
            .copied()
            .map(mode)
            .collect::<Result<Vec<_>, _>>()?;
        let preferred = connector
            .modes
            .iter()
            .find(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED))
            .copied()
            .map(mode)
            .transpose()?;
        let size = match connector.physical_size {
            Some((width, height)) => (
                i32::try_from(width).map_err(|_| {
                    KmsError::OutputMetadata("physical width exceeds Wayland's signed range")
                })?,
                i32::try_from(height).map_err(|_| {
                    KmsError::OutputMetadata("physical height exceeds Wayland's signed range")
                })?,
            ),
            None => (0, 0),
        };
        let description = OutputDescription {
            name: format!(
                "drm-{}-{}-{}",
                snapshot.node().major(),
                snapshot.node().minor(),
                connector.name
            ),
            description: format!("Elara DRM output {}", connector.name),
            physical: PhysicalProperties {
                size: size.into(),
                subpixel: connector.subpixel.into(),
                // Connector discovery has no monitor EDID identity yet.
                make: String::new(),
                model: String::new(),
                serial_number: String::new(),
            },
            modes: OutputModeSet::Fixed { modes, preferred },
        };
        Ok((description, mode(output.pending_mode)?))
    }
}

fn mode(mode: DrmMode) -> Result<Mode, KmsError> {
    if mode.hsync().2 == 0 || mode.vsync().2 == 0 {
        return Err(KmsError::OutputMetadata("DRM mode has zero timing totals"));
    }
    Ok(mode.into())
}
