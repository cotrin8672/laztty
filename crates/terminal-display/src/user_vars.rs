use std::{collections::BTreeMap, sync::Arc};

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(transparent)]
pub struct UserVars(BTreeMap<String, String>);

impl UserVars {
    pub const MAX_KEYS: usize = 64;
    pub const MAX_NAME: usize = 128;
    pub const MAX_VALUE: usize = 4096;
    /// Set by an editor while it runs in the pane.
    pub const EDITOR_MARKER: &str = "IS_NVIM";

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }

    pub fn from_entries(entries: impl IntoIterator<Item = (String, String)>) -> Option<Self> {
        let mut vars = Self::default();
        for (name, value) in entries {
            if !Self::valid_name(&name)
                || value.len() > Self::MAX_VALUE
                || vars.0.len() == Self::MAX_KEYS
                || vars.0.insert(name, value).is_some()
            {
                return None;
            }
        }
        Some(vars)
    }

    /// Replace a validated entry without copying the snapshot for no-op updates.
    pub fn update(vars: &mut Arc<Self>, name: &str, value: &str) {
        if !Self::valid_name(name) || value.len() > Self::MAX_VALUE {
            return;
        }
        match vars.0.get(name) {
            Some(old) if old == value => return,
            None if vars.0.len() == Self::MAX_KEYS => return,
            _ => {}
        }
        Arc::make_mut(vars)
            .0
            .insert(name.to_owned(), value.to_owned());
    }

    pub fn remove(vars: &mut Arc<Self>, name: &str) {
        if vars.0.contains_key(name) {
            Arc::make_mut(vars).0.remove(name);
        }
    }

    pub fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= Self::MAX_NAME
            && !name.contains([';', '='])
            && !name.chars().any(char::is_control)
    }
}
