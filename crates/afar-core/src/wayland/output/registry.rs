use std::collections::BTreeMap;

use smithay::output::WeakOutput;
use smithay::utils::{Logical, Point};

use super::SceneOutput;

#[derive(Default)]
pub(in super::super) struct Outputs {
    entries: BTreeMap<String, SceneOutput>,
    focused: Option<String>,
}

impl Outputs {
    pub fn clamp_input(&self, point: Point<f64, Logical>) -> Option<Point<f64, Logical>> {
        let mut nearest = None;
        for output in self.entries.values() {
            let candidate = output.configuration.clamp_input(point);
            let delta = candidate - point;
            let distance = delta.x * delta.x + delta.y * delta.y;
            if distance == 0. {
                return Some(point);
            }
            if nearest.as_ref().is_none_or(|(best, _)| distance < *best) {
                nearest = Some((distance, candidate));
            }
        }
        nearest.map(|(_, candidate)| candidate)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn focused(&self) -> Option<&SceneOutput> {
        self.focused.as_ref().map(|name| &self.entries[name])
    }

    pub fn focused_mut(&mut self) -> Option<&mut SceneOutput> {
        let name = self.focused.as_ref()?;
        Some(
            self.entries
                .get_mut(name)
                .expect("focused output is registered"),
        )
    }

    pub fn focus(&mut self, identity: &WeakOutput) -> bool {
        if self
            .focused()
            .is_some_and(|output| output.output == *identity)
        {
            return false;
        }
        let output = self
            .get(identity)
            .expect("focus target is a registered output");
        self.focused = Some(output.output.name());
        true
    }

    pub fn get(&self, identity: &WeakOutput) -> Option<&SceneOutput> {
        self.entries
            .values()
            .find(|output| output.output == *identity)
    }

    pub fn get_mut(&mut self, identity: &WeakOutput) -> Option<&mut SceneOutput> {
        self.entries
            .values_mut()
            .find(|output| output.output == *identity)
    }

    pub fn named(&self, name: &str) -> Option<&SceneOutput> {
        self.entries.get(name)
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = &SceneOutput> {
        self.entries.values()
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut SceneOutput> {
        self.entries.values_mut()
    }

    pub fn insert(&mut self, output: SceneOutput) {
        let name = output.output.name();
        assert!(!self.entries.contains_key(&name), "output names are unique");
        self.focused.get_or_insert_with(|| name.clone());
        self.entries.insert(name, output);
    }

    pub fn remove(&mut self, identity: &WeakOutput) -> Option<SceneOutput> {
        let name = self.get(identity)?.output.name();
        let output = self.entries.remove(&name).unwrap();
        if self.focused.as_ref() == Some(&name) {
            self.focused = self.entries.first_key_value().map(|(name, _)| name.clone());
        }
        Some(output)
    }
}
