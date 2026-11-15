use std::io;

use smithay::{
    backend::drm::{DrmDeviceFd, WeakDrmDeviceFd},
    reexports::drm::control::{Device, crtc},
};

/// One CRTC's original gamma table. Weak device ownership cannot retain DRM master.
pub struct GammaDevice {
    device: WeakDrmDeviceFd,
    crtc: crtc::Handle,
    original: Vec<u16>,
}

impl GammaDevice {
    /// Read capabilities and the original table without changing display state.
    /// Zero-size hardware tables are unsupported, rather than emulated in rendering.
    pub fn new(device: &DrmDeviceFd, crtc: crtc::Handle) -> io::Result<Option<Self>> {
        let size = device.get_crtc(crtc)?.gamma_length() as usize;
        if size == 0 {
            return Ok(None);
        }
        if size > 65_536 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "gamma table exceeds the 65536-entry hardware limit supported by Afar",
            ));
        }
        let mut original = vec![0; size * 3];
        let (red, rest) = original.split_at_mut(size);
        let (green, blue) = rest.split_at_mut(size);
        device.get_gamma(crtc, red, green, blue)?;
        Ok(Some(Self {
            device: device.downgrade(),
            crtc,
            original,
        }))
    }

    pub(crate) fn size(&self) -> usize {
        self.original.len() / 3
    }

    pub(crate) fn apply(&self, table: &[u16]) -> io::Result<()> {
        assert_eq!(table.len(), self.original.len());
        let device = self.device.upgrade().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotConnected, "gamma device has been retired")
        })?;
        let (red, rest) = table.split_at(self.size());
        let (green, blue) = rest.split_at(self.size());
        device.set_gamma(self.crtc, red, green, blue)
    }

    pub(crate) fn restore(&self) -> io::Result<()> {
        self.apply(&self.original)
    }
}
