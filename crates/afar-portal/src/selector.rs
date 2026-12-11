use crate::{Result, Source};
use futures_lite::future;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
type Dict = HashMap<String, OwnedValue>;
type Choices = Vec<(String, String, Vec<(String, String)>, String)>;

pub(crate) struct Prompt<'a> {
    pub(crate) title: &'a str,
    pub(crate) subtitle: &'a str,
    pub(crate) body: &'a str,
    pub(crate) choice_label: &'a str,
    pub(crate) grant_label: &'a str,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn select(
    connection: &Connection,
    backend: Option<&str>,
    handle: &OwnedObjectPath,
    app_id: &str,
    parent: &str,
    multiple: bool,
    sources: &[Source],
    cancelled: impl std::future::Future<Output = ()>,
) -> Result<Option<Vec<usize>>> {
    let application = if app_id.is_empty() {
        "An application"
    } else {
        app_id
    };
    let subtitle = format!("{application} wants to share screen content");
    select_with_prompt(
        connection,
        backend,
        handle,
        app_id,
        parent,
        multiple,
        sources,
        Prompt {
            title: "Share your screen",
            subtitle: &subtitle,
            body: "Choose what this application may see.",
            choice_label: "Share",
            grant_label: "Share",
        },
        cancelled,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn select_with_prompt(
    connection: &Connection,
    backend: Option<&str>,
    handle: &OwnedObjectPath,
    app_id: &str,
    parent: &str,
    multiple: bool,
    sources: &[Source],
    prompt: Prompt<'_>,
    cancelled: impl std::future::Future<Output = ()>,
) -> Result<Option<Vec<usize>>> {
    let destination = if let Some(backend) = backend {
        backend.to_owned()
    } else {
        access_backend()?
    };
    let proxy = Proxy::new(
        connection,
        destination.as_str(),
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.impl.portal.Access",
    )
    .await?;
    let labels: Vec<_> = sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            let title = if source.title.is_empty() {
                source.app_id.as_deref().unwrap_or("Untitled window")
            } else {
                &source.title
            };
            let label = if let Some(app_id) = source.app_id.as_deref().filter(|id| !id.is_empty()) {
                format!("{title} — {app_id}")
            } else {
                title.to_owned()
            };
            (index.to_string(), label)
        })
        .collect();
    let choices: Choices = if multiple {
        labels
            .iter()
            .map(|(id, label)| (id.clone(), label.clone(), Vec::new(), "false".into()))
            .collect()
    } else {
        vec![(
            "source".into(),
            prompt.choice_label.into(),
            labels,
            "0".into(),
        )]
    };
    let options: Dict = HashMap::from([
        ("choices".into(), Value::new(choices).try_to_owned()?),
        (
            "grant_label".into(),
            OwnedValue::from(zbus::zvariant::Str::from(prompt.grant_label)),
        ),
        (
            "deny_label".into(),
            OwnedValue::from(zbus::zvariant::Str::from("Cancel")),
        ),
    ]);
    enum Outcome {
        Reply(zbus::Result<(u32, Dict)>),
        Cancelled,
    }
    let outcome = future::or(
        async {
            Outcome::Reply(
                proxy
                    .call(
                        "AccessDialog",
                        &(
                            handle,
                            app_id,
                            parent,
                            prompt.title,
                            prompt.subtitle,
                            prompt.body,
                            options,
                        ),
                    )
                    .await,
            )
        },
        async {
            cancelled.await;
            Outcome::Cancelled
        },
    )
    .await;
    let (response, result) = match outcome {
        Outcome::Cancelled => {
            let request = Proxy::new(
                connection,
                destination.as_str(),
                handle.as_str(),
                "org.freedesktop.impl.portal.Request",
            )
            .await?;
            // Session retirement must not wait for the selector to acknowledge cancellation.
            if let Err(error) = request.call_noreply("Close", &()).await {
                log::debug!("Access dialog cancellation: {error}");
            }
            return Ok(None);
        }
        Outcome::Reply(result) => result?,
    };
    match response {
        0 => (),
        1 => return Ok(None),
        2 => {
            return Err(format!(
                "Access provider {destination} could not complete source selection"
            )
            .into());
        }
        response => {
            return Err(
                format!("Access portal returned an invalid response code: {response}").into(),
            );
        }
    }
    let choices = Vec::<(String, String)>::try_from(
        result
            .get("choices")
            .ok_or("Access portal returned no source choice")?
            .try_clone()?,
    )?;
    let mut selected = Vec::new();
    for (id, value) in choices {
        if multiple {
            if value == "false" {
                continue;
            }
            if value != "true" {
                return Err("Access portal returned an invalid checkbox choice".into());
            }
        } else if id != "source" {
            continue;
        }
        let index: usize = if multiple {
            id.parse()?
        } else {
            value.parse()?
        };
        if index >= sources.len() || selected.contains(&index) {
            return Err("Access portal returned an invalid source choice".into());
        }
        selected.push(index);
    }
    if selected.is_empty() {
        return Ok(None);
    }
    if !multiple && selected.len() != 1 {
        return Err("Access portal selected multiple sources for a single-source request".into());
    }
    Ok(Some(selected))
}

fn section_value(path: &Path, section: &str, key: &str) -> Result<Option<String>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("Cannot read {}: {error}", path.display()).into()),
    };
    let mut active = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            active = &line[1..line.len() - 1] == section;
            continue;
        }
        if active
            && let Some((name, value)) = line.split_once('=')
            && name.trim() == key
        {
            return Ok(Some(value.trim().to_owned()));
        }
    }
    Ok(None)
}
fn directories(home_key: &str, default: &str, dirs_key: &str, dirs_default: &str) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(path) = std::env::var_os(home_key)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(default)))
    {
        paths.push(path);
    }
    paths.extend(std::env::split_paths(
        &std::env::var_os(dirs_key)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| dirs_default.into()),
    ));
    paths
}
fn access_backend() -> Result<String> {
    let data = directories(
        "XDG_DATA_HOME",
        ".local/share",
        "XDG_DATA_DIRS",
        "/usr/local/share:/usr/share",
    );
    let desktops: Vec<_> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .filter(|desktop| !desktop.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let configs = directories("XDG_CONFIG_HOME", ".config", "XDG_CONFIG_DIRS", "/etc/xdg");
    let names: Vec<_> = desktops
        .iter()
        .map(|desktop| format!("{desktop}-portals.conf"))
        .chain(std::iter::once("portals.conf".into()))
        .collect();
    let mut preference = None;
    'configuration: for dir in configs.iter().chain(data.iter()) {
        for name in &names {
            let path = dir.join("xdg-desktop-portal").join(name);
            match fs::metadata(&path) {
                Ok(_) => {
                    preference =
                        section_value(&path, "preferred", "org.freedesktop.impl.portal.Access")?
                            .or(section_value(&path, "preferred", "default")?);
                    break 'configuration;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!("Cannot inspect {}: {error}", path.display()).into());
                }
            }
        }
    }
    let mut providers = std::collections::BTreeMap::new();
    for dir in &data {
        let entries = match fs::read_dir(dir.join("xdg-desktop-portal/portals")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|ext| ext != "portal") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|id| id.to_str()) else {
                continue;
            };
            let interfaces = section_value(&path, "portal", "Interfaces")?.unwrap_or_default();
            if interfaces
                .split(';')
                .any(|interface| interface == "org.freedesktop.impl.portal.Access")
                && let Some(bus) = section_value(&path, "portal", "DBusName")?
            {
                providers.entry(id.to_owned()).or_insert(bus);
            }
        }
    }
    if let Some(preference) = preference {
        for provider in preference.split(';') {
            if provider == "none" {
                return Err("Access portal selection is disabled; configure a Shell Access provider to select shared sources".into());
            }
            if provider == "*" {
                return providers
                    .into_values()
                    .next()
                    .ok_or_else(|| "No Access portal provider is installed".into());
            }
            if let Some(bus) = providers.get(provider) {
                return Ok(bus.clone());
            }
        }
        return Err(format!(
            "No installed Access provider matches portals.conf preference {preference:?}"
        )
        .into());
    }
    providers.into_values().next().ok_or_else(|| "No Access portal provider is installed; configure a Shell provider with --access-backend".into())
}
