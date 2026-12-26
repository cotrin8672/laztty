//! Snapshot of terminal state readable by configuration scripts.

use rune_psychoscript::Data;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScriptView {
    pub session_name: String,
    pub tabs: Vec<ScriptTab>,
    pub active_tab: Option<usize>,
    pub active_pane: Option<ScriptPane>,
    pub focused: bool,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScriptTab {
    pub id: u64,
    pub index: usize,
    pub active: bool,
    pub title: String,
    pub cwd: String,
    pub program: String,
    pub ssh_host: Option<String>,
    pub status: Option<String>,
    pub progress: Option<ScriptProgress>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScriptProgress {
    pub state: &'static str,
    pub percent: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ScriptPane {
    pub id: u64,
    pub title: String,
    pub cwd: String,
    pub program: String,
    pub ssh_host: Option<String>,
    pub user_vars: BTreeMap<String, String>,
}

impl ScriptView {
    pub(crate) fn active_pane(&self) -> Option<&ScriptPane> {
        self.active_pane.as_ref()
    }
}

impl ScriptPane {
    pub(crate) fn fallback(id: u64, vars: impl IntoIterator<Item = (String, String)>) -> Self {
        Self {
            id,
            title: String::new(),
            cwd: String::new(),
            program: String::new(),
            ssh_host: None,
            user_vars: vars.into_iter().collect(),
        }
    }
}

pub(crate) fn pane_data(pane: &ScriptPane) -> Data {
    let mut map = BTreeMap::new();
    map.insert("id".into(), Data::Integer(pane.id as i64));
    map.insert("title".into(), Data::String(pane.title.clone()));
    map.insert("cwd".into(), Data::String(pane.cwd.clone()));
    map.insert("program".into(), Data::String(pane.program.clone()));
    if let Some(host) = &pane.ssh_host {
        map.insert("sshHost".into(), Data::String(host.clone()));
    }
    map.insert(
        "userVars".into(),
        Data::Map(
            pane.user_vars
                .iter()
                .map(|(key, value)| (key.clone(), Data::String(value.clone())))
                .collect(),
        ),
    );
    Data::Map(map)
}
