use super::*;

struct RequestObject {
    owner: String,
    cancelled: Arc<AtomicBool>,
}
#[zbus::interface(name = "org.freedesktop.impl.portal.Request")]
impl RequestObject {
    fn close(&self, #[zbus(header)] header: Header<'_>) -> fdo::Result<()> {
        if sender(&header)? != self.owner {
            return Err(fdo::Error::AccessDenied(
                "Request does not belong to this caller".into(),
            ));
        }
        self.cancelled.store(true, Ordering::Release);
        Ok(())
    }
}
pub(super) struct SessionObject {
    owner: String,
    id: u64,
    path: OwnedObjectPath,
    core: Core,
    metadata: Metadata,
}
#[zbus::interface(name = "org.freedesktop.impl.portal.Session")]
impl SessionObject {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
    #[zbus(signal)]
    async fn closed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<()> {
        let owner = sender(&header)?;
        if self.owner != owner {
            return Err(fdo::Error::AccessDenied(
                "Session does not belong to this caller".into(),
            ));
        }
        self.core.action(Action::Close(self.id, owner)).await?;
        self.metadata.lock().unwrap().remove(&self.id);
        server.remove::<SessionObject, _>(&self.path).await?;
        Ok(())
    }
}
pub(super) struct Backend {
    pub(super) core: Core,
    pub(super) creation: Arc<async_lock::Mutex<()>>,
    pub(super) metadata: Metadata,
}
impl Backend {
    async fn session(
        &self,
        server: &ObjectServer,
        path: &OwnedObjectPath,
        owner: &str,
    ) -> fdo::Result<u64> {
        let reference = server
            .interface::<_, SessionObject>(path)
            .await
            .map_err(|_| fdo::Error::InvalidArgs("Unknown shortcut session".into()))?;
        let session = reference.get().await;
        if session.owner != owner {
            return Err(fdo::Error::AccessDenied(
                "Session does not belong to this caller".into(),
            ));
        }
        Ok(session.id)
    }
    async fn request(
        &self,
        server: &ObjectServer,
        path: &OwnedObjectPath,
        owner: String,
    ) -> fdo::Result<Arc<AtomicBool>> {
        let cancelled = Arc::new(AtomicBool::new(false));
        if !server
            .at(
                path,
                RequestObject {
                    owner,
                    cancelled: cancelled.clone(),
                },
            )
            .await?
        {
            return Err(fdo::Error::InvalidArgs(
                "Request path is already in use".into(),
            ));
        }
        Ok(cancelled)
    }
}
#[zbus::interface(name = "org.freedesktop.impl.portal.GlobalShortcuts")]
impl Backend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session_handle: &OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: Dict,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session_handle: &OwnedObjectPath,
        shortcut_id: &str,
        timestamp: u64,
        options: Dict,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn shortcuts_changed(
        emitter: &SignalEmitter<'_>,
        session_handle: &OwnedObjectPath,
        shortcuts: Shortcuts,
    ) -> zbus::Result<()>;

    // D-Bus parameters and injected dispatch context follow the standard interface.
    #[allow(clippy::too_many_arguments)]
    async fn create_session(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        _app_id: String,
        _options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = sender(&header)?;
        let _creation = self.creation.lock().await;
        zbus::fdo::DBusProxy::new(connection)
            .await?
            .get_name_owner(
                owner
                    .as_str()
                    .try_into()
                    .map_err(|_| fdo::Error::AccessDenied("Invalid caller name".into()))?,
            )
            .await?;
        let cancelled = self.request(server, &handle, owner.clone()).await?;
        let result = self
            .core
            .call(Action::Create(owner.clone()), cancelled)
            .await;
        server.remove::<RequestObject, _>(&handle).await?;
        let Answer::Created(id) = result? else {
            unreachable!()
        };
        let installed = server
            .at(
                &session_handle,
                SessionObject {
                    owner: owner.clone(),
                    id,
                    path: session_handle.clone(),
                    core: self.core.clone(),
                    metadata: self.metadata.clone(),
                },
            )
            .await;
        if !matches!(installed, Ok(true)) {
            self.core.action(Action::Close(id, owner)).await?;
            return match installed {
                Ok(_) => Err(fdo::Error::InvalidArgs(
                    "Session path is already in use".into(),
                )),
                Err(error) => Err(error.into()),
            };
        }
        self.metadata.lock().unwrap().insert(
            id,
            SessionInfo {
                path: session_handle,
                owner,
                shortcuts: Vec::new(),
            },
        );
        Ok((0, Dict::new()))
    }
    // The argument list is defined by the standard portal interface.
    #[allow(clippy::too_many_arguments)]
    async fn bind_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        shortcuts: Shortcuts,
        _parent_window: String,
        _options: Dict,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = sender(&header)?;
        let id = self.session(server, &session_handle, &owner).await?;
        if shortcuts.len() > 64 {
            return Err(fdo::Error::LimitsExceeded("Shortcut limit reached".into()));
        }
        let mut names = std::collections::HashSet::new();
        let mut definitions = Vec::new();
        for (name, properties) in shortcuts {
            if name.is_empty()
                || name.len() > 128
                || name.contains('\0')
                || !names.insert(name.clone())
            {
                return Err(fdo::Error::InvalidArgs(
                    "Invalid or duplicate shortcut id".into(),
                ));
            }
            let description = properties
                .get("description")
                .and_then(|value| <&str>::try_from(value).ok())
                .filter(|text| text.len() <= 4096)
                .ok_or_else(|| {
                    fdo::Error::InvalidArgs(
                        "Shortcut description must be a string of at most 4096 bytes".into(),
                    )
                })?
                .to_owned();
            let trigger = properties
                .get("preferred_trigger")
                .map(|value| <&str>::try_from(value).map(str::to_owned))
                .transpose()
                .map_err(|_| {
                    fdo::Error::InvalidArgs("Preferred trigger must be a string".into())
                })?;
            definitions.push(Definition {
                id: name,
                description,
                trigger,
            });
        }
        let cancelled = self.request(server, &handle, owner.clone()).await?;
        let result = self
            .core
            .call(Action::Bind(id, owner, definitions), cancelled)
            .await;
        server.remove::<RequestObject, _>(&handle).await?;
        let Answer::Shortcuts(shortcuts) = result? else {
            unreachable!()
        };
        if let Some(session) = self.metadata.lock().unwrap().get_mut(&id) {
            session.shortcuts = shortcuts
                .iter()
                .map(|(id, values)| {
                    (
                        id.clone(),
                        values
                            .iter()
                            .map(|(k, v)| (k.clone(), v.try_clone().unwrap()))
                            .collect(),
                    )
                })
                .collect();
        }
        Ok((
            0,
            HashMap::from([(
                "shortcuts".into(),
                Value::new(shortcuts)
                    .try_to_owned()
                    .expect("shortcut metadata owns no file descriptors"),
            )]),
        ))
    }
    async fn list_shortcuts(
        &self,
        handle: OwnedObjectPath,
        session_handle: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &ObjectServer,
    ) -> fdo::Result<(u32, Dict)> {
        let owner = sender(&header)?;
        let id = self.session(server, &session_handle, &owner).await?;
        let cancelled = self.request(server, &handle, owner.clone()).await?;
        let result = self.core.call(Action::List(id, owner), cancelled).await;
        server.remove::<RequestObject, _>(&handle).await?;
        let Answer::Shortcuts(shortcuts) = result? else {
            unreachable!()
        };
        Ok((
            0,
            HashMap::from([(
                "shortcuts".into(),
                Value::new(shortcuts)
                    .try_to_owned()
                    .expect("shortcut metadata owns no file descriptors"),
            )]),
        ))
    }
}
