use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
};

use smithay::{
    backend::renderer::{
        Color32F,
        damage::OutputDamageTracker,
        element::{Element, Kind},
    },
    output::WeakOutput,
    utils::{Physical, Rectangle, Transform},
};

use super::{OutputConfiguration, State, WaylandServer};

const MAX_DAMAGE_HISTORY: usize = 32;
const MAX_DAMAGE_RECTS: usize = 16;

pub(in crate::wayland) type Rect = Rectangle<i32, Physical>;
pub(in crate::wayland) type CaptureScope = (WeakOutput, bool);

pub(in crate::wayland) type OutputDamage = DamageHistory<CaptureScope>;

pub(in crate::wayland) struct DamageHistory<K> {
    revision: u64,
    pub(super) scopes: HashMap<K, Damage>,
}

impl<K> Default for DamageHistory<K> {
    fn default() -> Self {
        Self {
            revision: 0,
            scopes: HashMap::new(),
        }
    }
}

pub(super) struct Damage {
    configuration: OutputConfiguration,
    generation: u64,
    clear: Color32F,
    tracker: OutputDamageTracker,
    pub(super) revision: u64,
    floor: u64,
    history: VecDeque<(u64, Vec<Rect>)>,
}

impl Damage {
    pub(super) fn regions(
        history: Option<&Self>,
        baseline: Option<u64>,
        region: Rect,
    ) -> impl Iterator<Item = Rect> + use<'_> {
        let incremental =
            baseline.filter(|last| history.is_none_or(|history| *last >= history.floor));
        incremental.is_none().then_some(region).into_iter().chain(
            history
                .zip(incremental)
                .into_iter()
                .flat_map(|(history, revision)| history.since(revision))
                .filter_map(move |changed| changed.intersection(region)),
        )
    }

    fn since(&self, last: u64) -> impl Iterator<Item = Rect> + '_ {
        self.history
            .iter()
            .rev()
            .take_while(move |(revision, _)| *revision > last)
            .flat_map(|(_, damage)| damage.iter().copied())
    }
}

// Collapse highly fragmented damage to its enclosing box, both in retained
// history and when combining many commits into one frame's events.
pub(in crate::wayland) fn accumulate(
    damage: impl IntoIterator<Item = Rect>,
    rectangles: &mut Vec<Rect>,
) {
    rectangles.clear();
    let mut damage = damage.into_iter();
    rectangles.extend(damage.by_ref().take(MAX_DAMAGE_RECTS));
    if let Some(extra) = damage.next() {
        let bounds = rectangles.drain(..).fold(extra, Rect::merge);
        rectangles.push(damage.fold(bounds, Rect::merge));
    }
}

impl<K: Eq + Hash> DamageHistory<K> {
    pub(in crate::wayland) fn regions(
        &self,
        scope: &K,
        baseline: Option<u64>,
        region: Rect,
    ) -> impl Iterator<Item = Rect> + use<'_, K> {
        Damage::regions(self.scopes.get(scope), baseline, region)
    }

    pub(in crate::wayland) fn current(&self, scope: &K) -> u64 {
        self.scopes.get(scope).map_or(0, |damage| damage.revision)
    }

    pub(in crate::wayland) fn mark_all_damaged(&mut self) {
        if self.scopes.is_empty() {
            return;
        }
        self.revision = self
            .revision
            .checked_add(1)
            .expect("capture damage revision exhausted");
        for damage in self.scopes.values_mut() {
            damage.revision = self.revision;
            damage.floor = self.revision;
            damage.history.clear();
            damage.tracker = OutputDamageTracker::new(
                damage.configuration.size,
                damage.configuration.scale,
                Transform::Normal,
            );
        }
    }

    pub(super) fn observe<E: Element>(
        &mut self,
        scope: K,
        configuration: OutputConfiguration,
        generation: u64,
        elements: &[E],
        clear: Color32F,
    ) {
        let damage = self.scopes.entry(scope).or_insert_with(|| Damage {
            configuration,
            generation,
            clear,
            tracker: OutputDamageTracker::new(
                configuration.size,
                configuration.scale,
                Transform::Normal,
            ),
            revision: 0,
            floor: self.revision,
            history: VecDeque::new(),
        });
        if damage.configuration != configuration
            || damage.clear != clear
            || damage.generation != generation
        {
            damage.configuration = configuration;
            damage.generation = generation;
            damage.clear = clear;
            damage.floor = self.revision;
            damage.history.clear();
            damage.tracker = OutputDamageTracker::new(
                configuration.size,
                configuration.scale,
                Transform::Normal,
            );
        }
        if let Some(changed) = damage
            .tracker
            .damage_output(1, elements)
            .expect("capture tracker has an explicit mode")
            .0
        {
            self.revision = self
                .revision
                .checked_add(1)
                .expect("capture damage revision exhausted");
            damage.revision = self.revision;
            let mut regions = if damage.history.len() == MAX_DAMAGE_HISTORY {
                let (revision, regions) = damage.history.pop_front().unwrap();
                damage.floor = revision;
                regions
            } else {
                Vec::new()
            };
            accumulate(changed.iter().copied(), &mut regions);
            damage.history.push_back((damage.revision, regions));
        }
    }
}

impl State {
    pub(in crate::wayland) fn refresh_capture_damage(&mut self) {
        let allowed = !self.session_lock.active() && self.rendering_active;
        let active = self.capture.as_ref().is_some_and(|capture| {
            capture.supported
                && (capture
                    .sessions
                    .iter()
                    .any(|entry| entry.output_scope.is_some())
                    || capture
                        .pending
                        .iter()
                        .any(|request| request.target.is_none()))
        }) || self.screencopy.as_ref().is_some_and(|copy| copy.active());
        self.output_capture_damage
            .scopes
            .retain(|(identity, _), _| {
                active
                    && allowed
                    && self
                        .outputs
                        .get(identity)
                        .and_then(|output| output.readback_configuration())
                        .is_some()
            });
    }
}

impl WaylandServer {
    /// Observe the upright scene variants shared by both screen capture protocols.
    pub fn update_capture_damage<E: Element>(
        &mut self,
        identity: &WeakOutput,
        elements: &[E],
        clear: Color32F,
    ) {
        self.state.refresh_screencopy();
        let Some(configuration) = self.state.readback_configuration(identity) else {
            return;
        };
        let generation = self.state.outputs.get(identity).unwrap().frame_generation;
        for cursor in [false, true] {
            let scope = (identity.clone(), cursor);
            if !self
                .state
                .screencopy
                .as_ref()
                .is_some_and(|copy| copy.tracks(&scope))
                && !self
                    .state
                    .capture
                    .as_ref()
                    .is_some_and(|capture| capture.tracks_output(&scope))
            {
                self.state.output_capture_damage.scopes.remove(&scope);
                continue;
            }
            let damage = &mut self.state.output_capture_damage;
            if !cursor
                && elements
                    .iter()
                    .any(|element| element.kind() == Kind::Cursor)
            {
                let visible: Vec<_> = elements
                    .iter()
                    .filter(|element| element.kind() != Kind::Cursor)
                    .collect();
                damage.observe(scope, configuration, generation, &visible, clear);
            } else {
                damage.observe(scope, configuration, generation, elements, clear);
            }
        }
    }
}
