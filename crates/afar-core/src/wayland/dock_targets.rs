use std::{collections::HashMap, fmt};

use smithay::{
    output::WeakOutput,
    utils::{Logical, Rectangle},
};

use super::{State, WaylandServer, Window};

pub const DOCK_TARGET_LIMIT: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockWindowTarget {
    pub mapping_order: u64,
    pub rect: Rectangle<i32, Logical>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockAppTarget {
    pub app_id: String,
    pub rect: Rectangle<i32, Logical>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockTargetError {
    NoOutput,
    OutputNotFound,
    ResourceLimit,
}

impl fmt::Display for DockTargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoOutput => "No output is available for dock targets",
            Self::OutputNotFound => "Requested output is not currently published",
            Self::ResourceLimit => "Connection exceeded the 256 dock target limit",
        })
    }
}

impl std::error::Error for DockTargetError {}

struct OutputTargets {
    windows: Vec<DockWindowTarget>,
    apps: Vec<DockAppTarget>,
    sequence: u64,
}

#[derive(Default)]
pub(super) struct DockTargets {
    connections: HashMap<u64, HashMap<WeakOutput, OutputTargets>>,
    next_sequence: u64,
}

impl DockTargets {
    pub fn remove_output(&mut self, output: &WeakOutput) {
        for map in self.connections.values_mut() {
            map.remove(output);
        }
        self.connections.retain(|_, map| !map.is_empty());
    }
}

fn app_ids_match(candidate: &str, query: &str) -> bool {
    let cand = candidate
        .trim()
        .strip_suffix(".desktop")
        .unwrap_or(candidate.trim());
    let q = query
        .trim()
        .strip_suffix(".desktop")
        .unwrap_or(query.trim());
    if cand.is_empty() || q.is_empty() {
        return false;
    }
    if cand.eq_ignore_ascii_case(q) {
        return true;
    }
    let cand_lower = cand.to_ascii_lowercase();
    let q_lower = q.to_ascii_lowercase();
    cand_lower.ends_with(&format!(".{q_lower}")) || q_lower.ends_with(&format!(".{cand_lower}"))
}

impl WaylandServer {
    pub fn set_shell_dock_targets(
        &mut self,
        connection: u64,
        output_name: Option<&str>,
        windows: Vec<DockWindowTarget>,
        apps: Vec<DockAppTarget>,
    ) -> Result<(), DockTargetError> {
        self.state.dock_targets.connections.retain(|_, map| {
            map.retain(|head, _| self.state.outputs.get(head).is_some());
            !map.is_empty()
        });

        let target_output = match output_name {
            Some(name) => self
                .state
                .outputs
                .iter()
                .find(|entry| entry.output.name() == name)
                .map(|entry| entry.output.downgrade())
                .ok_or(DockTargetError::OutputNotFound)?,
            None => self
                .state
                .outputs
                .focused()
                .map(|entry| entry.output.downgrade())
                .ok_or(DockTargetError::NoOutput)?,
        };

        let existing_other: usize =
            self.state
                .dock_targets
                .connections
                .get(&connection)
                .map_or(0, |map| {
                    map.iter()
                        .filter(|(head, _)| *head != &target_output)
                        .map(|(_, entry)| entry.windows.len() + entry.apps.len())
                        .sum()
                });
        let incoming = windows.len() + apps.len();
        if existing_other + incoming > DOCK_TARGET_LIMIT {
            return Err(DockTargetError::ResourceLimit);
        }

        if incoming == 0 {
            if let Some(map) = self.state.dock_targets.connections.get_mut(&connection) {
                map.remove(&target_output);
                if map.is_empty() {
                    self.state.dock_targets.connections.remove(&connection);
                }
            }
        } else {
            self.state.dock_targets.next_sequence = self
                .state
                .dock_targets
                .next_sequence
                .checked_add(1)
                .expect("dock target sequence exhausted");
            let sequence = self.state.dock_targets.next_sequence;
            self.state
                .dock_targets
                .connections
                .entry(connection)
                .or_default()
                .insert(
                    target_output.clone(),
                    OutputTargets {
                        windows,
                        apps,
                        sequence,
                    },
                );
        }

        let has_active_transition = self
            .state
            .closing
            .iter()
            .any(|c| c.output.as_ref() == Some(&target_output))
            || self.state.windows.values().any(|w| {
                w.output_identity().as_ref() == Some(&target_output) && w.visual.opening.is_some()
            });
        if has_active_transition {
            self.state.output_update = true;
        }
        Ok(())
    }

    pub fn retain_shell_dock_connections(&mut self, mut live: impl FnMut(u64) -> bool) {
        self.state
            .dock_targets
            .connections
            .retain(|&connection, map| {
                if !live(connection) {
                    return false;
                }
                map.retain(|head, _| self.state.outputs.get(head).is_some());
                !map.is_empty()
            });
    }
}

impl State {
    fn resolve_output_rect(
        configuration: super::OutputConfiguration,
        local: Rectangle<i32, Logical>,
    ) -> Option<Rectangle<f64, Logical>> {
        if local.size.w <= 0 || local.size.h <= 0 {
            return None;
        }
        let global = Rectangle::new(
            (configuration.location + local.loc).to_f64(),
            local.size.to_f64(),
        );
        global.intersection(configuration.bounds())
    }

    fn latest_output_targets(&self, head: &WeakOutput) -> Vec<&OutputTargets> {
        let mut list: Vec<&OutputTargets> = self
            .dock_targets
            .connections
            .values()
            .filter_map(|map| map.get(head))
            .collect();
        list.sort_by_key(|entry| std::cmp::Reverse(entry.sequence));
        list
    }

    pub(super) fn shell_window_destination(
        &self,
        window: &Window,
    ) -> Option<Rectangle<f64, Logical>> {
        if self.dock_targets.connections.is_empty() {
            return None;
        }
        let output = self.window_output(window)?;
        let head = output.output.downgrade();
        let sets = self.latest_output_targets(&head);
        if sets.is_empty() {
            return None;
        }
        if window.mapping_order > 0 {
            for set in &sets {
                if let Some(found) = set
                    .windows
                    .iter()
                    .find(|item| item.mapping_order == window.mapping_order)
                    && let Some(rect) = Self::resolve_output_rect(output.configuration, found.rect)
                {
                    return Some(rect);
                }
            }
        }
        if let Some(app_id) = window.app_id().filter(|id| !id.trim().is_empty()) {
            for set in &sets {
                if let Some(found) = set
                    .apps
                    .iter()
                    .find(|item| app_ids_match(&item.app_id, &app_id))
                    && let Some(rect) = Self::resolve_output_rect(output.configuration, found.rect)
                {
                    return Some(rect);
                }
            }
        }
        None
    }

    pub(super) fn dock_edge(
        &self,
        window: &Window,
        dock: Rectangle<f64, Logical>,
    ) -> super::transition::dock::DockEdge {
        let Some(output) = self.window_output(window) else {
            return super::transition::dock::DockEdge::from_window(
                window
                    .geometry()
                    .map(|g| {
                        Rectangle::new(
                            window.location.unwrap_or_default().to_f64(),
                            g.size.to_f64(),
                        )
                    })
                    .unwrap_or(dock),
                dock,
            );
        };
        let bounds = output.configuration.bounds();
        let head = output.output.downgrade();
        let cluster = (!self.dock_targets.connections.is_empty()).then(|| {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut count = 0usize;
            if let Some(latest) = self.latest_output_targets(&head).first() {
                for rect in latest
                    .windows
                    .iter()
                    .map(|w| w.rect)
                    .chain(latest.apps.iter().map(|a| a.rect))
                {
                    if let Some(resolved) = Self::resolve_output_rect(output.configuration, rect) {
                        min_x = min_x.min(resolved.loc.x);
                        min_y = min_y.min(resolved.loc.y);
                        max_x = max_x.max(resolved.loc.x + resolved.size.w);
                        max_y = max_y.max(resolved.loc.y + resolved.size.h);
                        count += 1;
                    }
                }
            }
            (count >= 2).then(|| {
                Rectangle::new(
                    (min_x, min_y).into(),
                    ((max_x - min_x).max(1.), (max_y - min_y).max(1.)).into(),
                )
            })
        })
        .flatten();
        super::transition::dock::DockEdge::from_output_bounds(bounds, dock, cluster)
    }

    pub(super) fn launch_origin_for_surface(
        &self,
        target: &super::ObjectId,
    ) -> Option<Rectangle<f64, Logical>> {
        let window = self.windows.get(target)?;
        if let Some(explicit) = self.shell_window_destination(window) {
            return Some(explicit);
        }
        let output = self.window_output(window)?;
        let app_id = window.app_id().filter(|id| !id.trim().is_empty())?;
        // If another window of the same application already has a dock slot on this output,
        // emerge cleanly from that slot.
        self.windows
            .values()
            .filter(|other| {
                other.id != window.id
                    && other.mapped
                    && other.output.as_ref() == Some(&output.output)
                    && other
                        .app_id()
                        .is_some_and(|other_app| app_ids_match(&other_app, &app_id))
            })
            .max_by_key(|other| other.mapping_order)
            .and_then(|other| self.minimize_destination(&other.id.surface))
    }
}
