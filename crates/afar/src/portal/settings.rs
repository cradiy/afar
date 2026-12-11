use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use zbus::{
    DBusError,
    object_server::SignalEmitter,
    zvariant::{OwnedValue, Value},
};

use crate::config::EffectivePortalAppearance;

pub(super) const APPEARANCE_NAMESPACE: &str = "org.freedesktop.appearance";

#[derive(Debug, DBusError)]
#[zbus(prefix = "org.freedesktop.portal.Error")]
pub(super) enum SettingsError {
    NotFound(String),
}

pub(super) struct SettingsBackend {
    pub(super) appearance: Arc<Mutex<EffectivePortalAppearance>>,
}

pub(super) fn matches_namespace(patterns: &[String], namespace: &str) -> bool {
    if patterns.is_empty() {
        return true;
    }
    patterns.iter().any(|pattern| {
        if pattern.is_empty() || pattern == "*" || pattern == namespace {
            return true;
        }
        if let Some(prefix) = pattern.strip_suffix(".*") {
            return namespace == prefix
                || (namespace.starts_with(prefix)
                    && namespace.as_bytes().get(prefix.len()) == Some(&b'.'));
        }
        false
    })
}

fn owned_accent(rgb: [f64; 3]) -> OwnedValue {
    Value::from((rgb[0], rgb[1], rgb[2]))
        .try_to_owned()
        .expect("RGB tuple owns no file descriptors")
}

fn appearance_map(appearance: EffectivePortalAppearance) -> HashMap<String, OwnedValue> {
    HashMap::from([
        ("color-scheme".into(), OwnedValue::from(appearance.color_scheme)),
        ("accent-color".into(), owned_accent(appearance.accent_color)),
        ("contrast".into(), OwnedValue::from(appearance.contrast)),
        (
            "reduced-motion".into(),
            OwnedValue::from(appearance.reduced_motion),
        ),
    ])
}

#[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]
impl SettingsBackend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    #[zbus(signal)]
    pub(super) async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Value<'_>,
    ) -> zbus::Result<()>;

    fn read_all(&self, namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedValue>> {
        let mut out = HashMap::new();
        if matches_namespace(&namespaces, APPEARANCE_NAMESPACE) {
            let appearance = *self.appearance.lock().unwrap();
            out.insert(APPEARANCE_NAMESPACE.into(), appearance_map(appearance));
        }
        out
    }

    fn read(&self, namespace: String, key: String) -> Result<OwnedValue, SettingsError> {
        if namespace != APPEARANCE_NAMESPACE {
            return Err(SettingsError::NotFound(format!(
                "Unknown settings namespace: {namespace}"
            )));
        }
        let appearance = *self.appearance.lock().unwrap();
        match key.as_str() {
            "color-scheme" => Ok(OwnedValue::from(appearance.color_scheme)),
            "accent-color" => Ok(owned_accent(appearance.accent_color)),
            "contrast" => Ok(OwnedValue::from(appearance.contrast)),
            "reduced-motion" => Ok(OwnedValue::from(appearance.reduced_motion)),
            _ => Err(SettingsError::NotFound(format!(
                "Unknown settings key {namespace}.{key}"
            ))),
        }
    }
}

pub(super) async fn emit_changes(
    emitter: &SignalEmitter<'_>,
    previous: EffectivePortalAppearance,
    current: EffectivePortalAppearance,
) -> zbus::Result<()> {
    if previous.color_scheme != current.color_scheme {
        SettingsBackend::setting_changed(
            emitter,
            APPEARANCE_NAMESPACE,
            "color-scheme",
            Value::from(current.color_scheme),
        )
        .await?;
    }
    if previous.accent_color != current.accent_color {
        let [r, g, b] = current.accent_color;
        SettingsBackend::setting_changed(
            emitter,
            APPEARANCE_NAMESPACE,
            "accent-color",
            Value::from((r, g, b)),
        )
        .await?;
    }
    if previous.contrast != current.contrast {
        SettingsBackend::setting_changed(
            emitter,
            APPEARANCE_NAMESPACE,
            "contrast",
            Value::from(current.contrast),
        )
        .await?;
    }
    if previous.reduced_motion != current.reduced_motion {
        SettingsBackend::setting_changed(
            emitter,
            APPEARANCE_NAMESPACE,
            "reduced-motion",
            Value::from(current.reduced_motion),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_glob_matches_exact_empty_and_trailing_wildcard_only() {
        assert!(matches_namespace(&[], APPEARANCE_NAMESPACE));
        assert!(matches_namespace(&[String::new()], APPEARANCE_NAMESPACE));
        assert!(matches_namespace(
            &["org.freedesktop.appearance".into()],
            APPEARANCE_NAMESPACE
        ));
        assert!(matches_namespace(
            &["org.freedesktop.*".into()],
            APPEARANCE_NAMESPACE
        ));
        assert!(matches_namespace(&["org.*".into()], APPEARANCE_NAMESPACE));
        assert!(!matches_namespace(
            &["org.freedesktop.appear".into()],
            APPEARANCE_NAMESPACE
        ));
        assert!(!matches_namespace(
            &["org.freedesktop.appear.*".into()],
            APPEARANCE_NAMESPACE
        ));
        assert!(!matches_namespace(
            &["org.gnome.desktop.interface".into()],
            APPEARANCE_NAMESPACE
        ));
    }

    #[test]
    fn read_and_read_all_expose_appearance_values_and_reject_unknown_keys() {
        let backend = SettingsBackend {
            appearance: Arc::new(Mutex::new(EffectivePortalAppearance {
                color_scheme: 1,
                accent_color: [0.25, 0.5, 0.75],
                contrast: 1,
                reduced_motion: 1,
            })),
        };
        let all = backend.read_all(vec!["org.freedesktop.*".into()]);
        let appearance = &all[APPEARANCE_NAMESPACE];
        assert_eq!(u32::try_from(&appearance["color-scheme"]).unwrap(), 1);
        assert_eq!(
            <(f64, f64, f64)>::try_from(appearance["accent-color"].try_clone().unwrap()).unwrap(),
            (0.25, 0.5, 0.75)
        );
        assert_eq!(u32::try_from(&appearance["contrast"]).unwrap(), 1);
        assert_eq!(u32::try_from(&appearance["reduced-motion"]).unwrap(), 1);

        assert!(backend.read_all(vec!["org.other.*".into()]).is_empty());
        assert_eq!(
            u32::try_from(
                &backend
                    .read(APPEARANCE_NAMESPACE.into(), "color-scheme".into())
                    .unwrap()
            )
            .unwrap(),
            1
        );
        assert!(matches!(
            backend.read(APPEARANCE_NAMESPACE.into(), "unknown".into()),
            Err(SettingsError::NotFound(_))
        ));
        assert!(matches!(
            backend.read("org.other.ns".into(), "color-scheme".into()),
            Err(SettingsError::NotFound(_))
        ));
    }
}
