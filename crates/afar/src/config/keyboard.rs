use smithay::input::keyboard::{KeymapFile, xkb};

use super::{Error, KdlNode, Reader};

#[derive(Debug, Clone)]
pub(crate) struct Keyboard {
    pub keymap: Option<KeymapFile>,
    pub repeat_delay: i32,
    pub repeat_rate: i32,
}
impl PartialEq for Keyboard {
    fn eq(&self, other: &Self) -> bool {
        self.keymap.as_ref().map(KeymapFile::id) == other.keymap.as_ref().map(KeymapFile::id)
            && self.repeat_delay == other.repeat_delay
            && self.repeat_rate == other.repeat_rate
    }
}

impl Reader<'_> {
    pub(super) fn keymap(&self, node: &KdlNode) -> Result<KeymapFile, Error> {
        self.shape(node, 0, &[], true)?;
        let children = self.children(node)?;
        self.unique(children)?;
        let (mut rules, mut model, mut layout, mut variant, mut options) = ("", "", "", "", None);
        for node in children.nodes() {
            let value = self.string(node)?;
            if value.contains('\0') {
                return self.fail(node, "XKB settings must not contain NUL");
            }
            match node.name().value() {
                "rules" => rules = value,
                "model" => model = value,
                "layout" => layout = value,
                "variant" => variant = value,
                "options" => options = Some(value.to_owned()),
                _ => return self.fail(node, "unknown XKB setting"),
            }
        }
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let compiled = xkb::Keymap::new_from_names(
            &context,
            rules,
            model,
            layout,
            variant,
            options,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .ok_or_else(|| self.error(node, "cannot compile XKB keyboard mapping"))?;
        Ok(KeymapFile::new(&compiled))
    }

    pub(super) fn repeat_value(&self, node: &KdlNode) -> Result<i32, Error> {
        self.shape(node, 1, &[], false)?;
        node.get(0)
            .and_then(super::KdlValue::as_integer)
            .and_then(|value| i32::try_from(value).ok())
            .filter(|value| *value >= 0)
            .ok_or_else(|| self.error(node, "expected an integer between 0 and 2147483647"))
    }
}
