use super::*;

#[derive(Clone)]
pub(super) struct TabCollection {
    pub(super) app_id: String,
    origins: HashMap<WindowMapping, Origin>,
}

#[derive(Clone, Copy)]
struct Origin {
    column: u64,
    row: usize,
}

impl TabCollection {
    pub(super) fn origin_columns(&self) -> impl Iterator<Item = u64> + '_ {
        self.origins.values().map(|origin| origin.column)
    }

    pub(super) fn origin_column(&self, mapping: &WindowMapping) -> Option<u64> {
        self.origins.get(mapping).map(|origin| origin.column)
    }

    pub(super) fn retain(&mut self, live: impl Fn(&WindowMapping) -> bool) {
        self.origins.retain(|mapping, _| live(mapping));
    }

    pub(super) fn forget(&mut self, mapping: &WindowMapping) {
        self.origins.remove(mapping);
    }
}

fn can_collect(window: &Window) -> bool {
    window.accepts_tab_collection()
        && window.parent().is_none()
        && !window.has_floating_override()
        && !window.is_constraint_floating()
        && window.location().is_some()
}

fn tab_app(window: &Window) -> Option<String> {
    can_collect(window)
        .then(|| window.app_id().filter(|id| !id.is_empty()))
        .flatten()
}

impl Scrolling {
    fn collecting_app(&self, app_id: &str) -> Option<usize> {
        self.columns.iter().position(|column| {
            column
                .collection
                .as_ref()
                .is_some_and(|collection| collection.app_id == app_id)
        })
    }

    pub(super) fn configure_tabs(
        &mut self,
        server: &WaylandServer,
        column: usize,
        source: &WindowId,
        enabled: Option<bool>,
    ) -> Result<Option<bool>, LayoutError> {
        self.normal_column(server, column)?;
        let entry = &self.columns[column];
        let visible_windows: Vec<_> = self
            .visible(server, column)
            .filter_map(|mapping| server.window(mapping.id()))
            .collect();
        let enabled = enabled
            .unwrap_or_else(|| entry.collection.is_none() && !self.is_tabbed(entry, &visible_windows));
        if !enabled {
            if entry.collection.is_none() && entry.tabbed == Some(false) {
                return Ok(None);
            }
            self.disband_tabs(column);
            if let Some((origin, _)) = self.position(source) {
                self.columns[origin].tabbed = Some(false);
            }
            return Ok(Some(false));
        }

        if entry.collection.is_some() || entry.tabbed == Some(true) {
            return Ok(None);
        }
        let window = server.window(source).unwrap();
        let source_mapping = window.mapping().unwrap();
        if visible_windows.len() >= 2 && self.tab_group_app(&visible_windows).is_none() {
            if !visible_windows
                .iter()
                .all(|member| member.accepts_tab_collection() && member.mode() == WindowMode::Normal)
            {
                return Err(OperationError::Unsupported.into());
            }
            self.columns[column].focused = Some(source_mapping);
            self.columns[column].tabbed = Some(true);
            return Ok(Some(true));
        }

        let app_id = tab_app(window).ok_or(OperationError::Unsupported)?;
        let members: Vec<_> = self
            .columns
            .iter()
            .flat_map(|entry| {
                let app_id = &app_id;
                entry
                    .members
                    .iter()
                    .enumerate()
                    .filter_map(move |(row, mapping)| {
                        let window = server.window(mapping.id())?;
                        (!window.is_minimized()
                            && window.tiled_geometry().is_some()
                            && window.mode() == WindowMode::Normal
                            && !window.is_changing_mode()
                            && tab_app(window).as_ref() == Some(app_id))
                        .then(|| {
                            (
                                mapping.clone(),
                                Origin {
                                    column: entry.id,
                                    row,
                                },
                            )
                        })
                    })
            })
            .collect();
        let collected: std::collections::HashSet<_> =
            members.iter().map(|(mapping, _)| mapping).collect();
        let destination = if let Some(existing) = self.collecting_app(&app_id) {
            existing
        } else if self.columns[column]
            .members
            .iter()
            .all(|mapping| collected.contains(mapping))
        {
            column
        } else {
            // The original mixed column remains in place for the other apps.
            let new = self.new_column(Vec::new(), self.columns[column].width);
            self.columns.insert(column + 1, new);
            column + 1
        };
        for column in &mut self.columns {
            column
                .members
                .retain(|mapping| !collected.contains(mapping));
        }
        let destination = &mut self.columns[destination];
        let collection = destination.collection.get_or_insert_with(|| TabCollection {
            app_id,
            origins: HashMap::new(),
        });
        let remaining = std::mem::take(&mut destination.members);
        destination.members = members
            .into_iter()
            .map(|(mapping, origin)| {
                collection.origins.entry(mapping.clone()).or_insert(origin);
                mapping
            })
            .chain(remaining)
            .collect();
        destination.focused = Some(source_mapping);
        destination.tabbed = Some(true);
        Ok(Some(true))
    }

    pub(super) fn admit_tab_arrival(&mut self, window: &Window, origin: usize, row: usize) {
        if !can_collect(window) || window.mode() != WindowMode::Normal || window.is_changing_mode()
        {
            return;
        }
        let Some(app_id) = window.app_id().filter(|id| !id.is_empty()) else {
            if self
                .columns
                .iter()
                .any(|column| column.collection.is_some())
            {
                self.pending_tab_identity.insert(window.mapping().unwrap());
            }
            return;
        };
        let Some(destination) = self
            .collecting_app(&app_id)
            .filter(|index| *index != origin)
        else {
            return;
        };
        let origin_id = self.columns[origin].id;
        let mapping = self.columns[origin].members.remove(row);
        let destination = &mut self.columns[destination];
        destination.collection.as_mut().unwrap().origins.insert(
            mapping.clone(),
            Origin {
                column: origin_id,
                row,
            },
        );
        destination.members.push(mapping);
    }

    pub(super) fn resolve_tab_arrivals(&mut self, server: &WaylandServer) {
        let mut resolved: Vec<_> = self
            .pending_tab_identity
            .iter()
            .filter_map(|mapping| {
                let window = server.window(mapping.id())?;
                window
                    .app_id()
                    .is_some_and(|id| !id.is_empty())
                    .then(|| (window.mapping_order().unwrap(), mapping.clone()))
            })
            .collect();
        resolved.sort_by_key(|(order, _)| *order);
        for (_, mapping) in resolved {
            self.pending_tab_identity.remove(&mapping);
            if let Some((origin, row)) = self.position(mapping.id()) {
                self.admit_tab_arrival(server.window(mapping.id()).unwrap(), origin, row);
            }
        }
    }

    pub(super) fn retire_changed_tab_members(&mut self, server: &WaylandServer) {
        let changed: Vec<_> = self
            .columns
            .iter()
            .filter_map(|column| {
                let collection = column.collection.as_ref()?;
                Some((
                    column.id,
                    column
                        .members
                        .iter()
                        .filter(|mapping| {
                            server
                                .window(mapping.id())
                                .and_then(Window::app_id)
                                .as_deref()
                                != Some(&collection.app_id)
                        })
                        .cloned(),
                ))
            })
            .flat_map(|(column, members)| members.map(move |mapping| (column, mapping)))
            .collect();
        for (column, mapping) in changed {
            let (index, row) = self.position(mapping.id()).unwrap();
            let entry = &mut self.columns[index];
            entry.members.remove(row);
            let origin = entry.collection.as_mut().unwrap().origins.remove(&mapping);
            if let Some(origin) = origin.filter(|origin| origin.column != column) {
                let old = self
                    .columns
                    .iter_mut()
                    .find(|entry| entry.id == origin.column)
                    .unwrap();
                old.members
                    .insert(origin.row.min(old.members.len()), mapping);
            } else {
                let new = self.new_column(vec![mapping], self.columns[index].width);
                self.columns.insert(index + 1, new);
            }
        }
    }

    pub(super) fn accepts_tab_member(
        &self,
        server: &WaylandServer,
        column: usize,
        window: &WindowId,
    ) -> bool {
        self.columns[column]
            .collection
            .as_ref()
            .is_none_or(|collection| {
                server.window(window).and_then(tab_app).as_deref() == Some(&collection.app_id)
            })
    }

    fn disband_tabs(&mut self, column: usize) {
        let Some(collection) = self.columns[column].collection.take() else {
            return;
        };
        let mut origins: Vec<_> = collection.origins.into_iter().collect();
        origins.sort_by_key(|(_, origin)| (origin.column, origin.row));
        for (mapping, origin) in origins {
            let entry = &mut self.columns[column];
            if let Some(row) = entry.members.iter().position(|member| *member == mapping) {
                let mapping = entry.members.remove(row);
                let old = self
                    .columns
                    .iter_mut()
                    .find(|entry| entry.id == origin.column)
                    .unwrap();
                old.members
                    .insert(origin.row.min(old.members.len()), mapping);
            } else if let Some(slot) = self.returns.get_mut(&mapping)
                && slot.column == entry.id
            {
                slot.column = origin.column;
                slot.row = origin.row;
                slot.before = None;
                slot.after = None;
            }
        }
    }
}
