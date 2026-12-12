use std::{fs, io, io::Write, os::unix::fs::PermissionsExt, path::PathBuf};

use super::{FileSelection, KdlDocument, KdlNode, Settings};

// Source formatting is metadata, not a change to applied settings.
impl PartialEq for Settings {
    fn eq(&self, other: &Self) -> bool {
        self.autostart == other.autostart
            && self.startup == other.startup
            && self.gpu == other.gpu
            && self.output_defaults == other.output_defaults
            && self.outputs == other.outputs
            && self.animations == other.animations
            && self.appearance == other.appearance
            && self.portal_appearance == other.portal_appearance
            && self.shadow == other.shadow
            && self.titlebar == other.titlebar
            && self.bindings == other.bindings
            && self.steps == other.steps
            && self.keyboard == other.keyboard
            && self.cursor == other.cursor
            && self.input == other.input
            && self.pointer == other.pointer
            && self.switcher == other.switcher
            && self.gestures == other.gestures
            && self.layout == other.layout
            && self.width_presets == other.width_presets
            && self.window_rules == other.window_rules
    }
}

impl Settings {
    pub fn document(&self, outputs: Vec<(String, f64)>) -> String {
        if outputs.is_empty() {
            return self.source.to_string();
        }
        let mut document = self.source.parse::<KdlDocument>().expect("validated KDL");
        for (name, scale) in outputs {
            let mut scale_node = KdlNode::new("scale");
            scale_node.push(scale);
            if let Some(existing) = document.nodes_mut().iter_mut().find(|node| {
                node.name().value() == "output"
                    && node.get(0).and_then(super::KdlValue::as_string) == Some(&name)
            }) {
                if existing.children().is_none() {
                    existing.set_children(KdlDocument::new());
                }
                let children = existing.children_mut().as_mut().unwrap();
                if let Some(existing_scale) = children
                    .nodes_mut()
                    .iter_mut()
                    .find(|child| child.name().value() == "scale")
                {
                    *existing_scale = scale_node;
                } else {
                    children.nodes_mut().push(scale_node);
                }
            } else {
                let mut node = KdlNode::new("output");
                node.push(name);
                let mut children = KdlDocument::new();
                children.nodes_mut().push(scale_node);
                node.set_children(children);
                document.nodes_mut().push(node);
            }
        }
        document.autoformat();
        document.to_string()
    }

    /// Returns a formatted KDL document with the top-level `gpu` block updated
    /// to `mode` and optional `render_device` override (`Some(Some(path))` sets
    /// `render-device`, `Some(None)` removes it, `None` keeps existing value).
    pub fn with_gpu_update(
        &self,
        mode: afar_core::backend::GpuMode,
        render_device: Option<Option<&std::path::Path>>,
    ) -> String {
        let mut document = self.source.parse::<KdlDocument>().expect("validated KDL");
        let mut mode_node = KdlNode::new("mode");
        mode_node.push(mode.as_str());

        let gpu_node = if let Some(existing) = document
            .nodes_mut()
            .iter_mut()
            .find(|node| node.name().value() == "gpu")
        {
            existing
        } else {
            let mut node = KdlNode::new("gpu");
            node.set_children(KdlDocument::new());
            document.nodes_mut().push(node);
            document.nodes_mut().last_mut().unwrap()
        };
        if gpu_node.children().is_none() {
            gpu_node.set_children(KdlDocument::new());
        }
        let children = gpu_node.children_mut().as_mut().unwrap();
        if let Some(existing_mode) = children
            .nodes_mut()
            .iter_mut()
            .find(|child| child.name().value() == "mode")
        {
            *existing_mode = mode_node;
        } else {
            children.nodes_mut().insert(0, mode_node);
        }
        match render_device {
            Some(Some(path)) => {
                let mut render_node = KdlNode::new("render-device");
                render_node.push(path.to_string_lossy().into_owned());
                if let Some(existing) = children
                    .nodes_mut()
                    .iter_mut()
                    .find(|child| child.name().value() == "render-device")
                {
                    *existing = render_node;
                } else {
                    children.nodes_mut().push(render_node);
                }
            }
            Some(None) => {
                children
                    .nodes_mut()
                    .retain(|child| child.name().value() != "render-device");
            }
            None => {}
        }
        document.autoformat();
        document.to_string()
    }

    pub(super) fn source(&self) -> &str {
        &self.source
    }

    pub fn update_source(&mut self, other: &Self) {
        self.source = other.source.clone();
    }
}

struct TemporaryFile(Option<PathBuf>);
impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0
            && let Err(error) = fs::remove_file(path)
        {
            log::warn!(
                "Cannot remove temporary configuration {}: {error}",
                path.display()
            );
        }
    }
}

impl FileSelection {
    pub(super) fn save(&self, candidate: u64, source: &str) -> io::Result<()> {
        let path = match fs::symlink_metadata(&self.path) {
            Ok(metadata) if metadata.is_symlink() => fs::canonicalize(&self.path)?,
            Ok(_) => self.path.clone(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.path.clone(),
            Err(error) => return Err(error),
        };
        let permissions = match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => Some(metadata.permissions()),
            Ok(_) => return Err(io::Error::other("configuration must be a regular file")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let directory = path
            .parent()
            .expect("absolute configuration path has a parent");
        fs::create_dir_all(directory)?;
        let name = path.file_name().expect("configuration has a file name");
        let mut temporary_name = name.to_os_string();
        temporary_name.push(format!(".afar-{}-{candidate}", std::process::id()));
        let mut temporary = TemporaryFile(None);
        let temporary_path = directory.join(temporary_name);
        let mut file = fs::File::options()
            .write(true)
            .create_new(true)
            .open(&temporary_path)?;
        temporary.0 = Some(temporary_path.clone());
        file.set_permissions(permissions.unwrap_or_else(|| fs::Permissions::from_mode(0o600)))?;
        file.write_all(source.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary_path, &path)?;
        temporary.0 = None;
        Ok(())
    }
}
