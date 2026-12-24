use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Workspace {
    pub(super) connections: BTreeMap<String, String>,
    pub(super) active: Option<String>,
    pub(super) recent: Vec<String>,
    pub(super) english: bool,
    pub(super) font_delta: i32,
}

impl Workspace {
    pub(super) fn read(path: Option<&Path>) -> Self {
        path.and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn write(&self, path: &Path) -> std::io::Result<()> {
        use std::io::Write;
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp)?;
        let result = (|| {
            file.write_all(&serde_json::to_vec(self)?)?;
            std::fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(temp);
        }
        result
    }
}

impl WorkbenchApp {
    pub(super) fn restore(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.workspace_ready = true;
        self.recent = self
            .workspace
            .recent
            .iter()
            .filter(|id| self.profiles.iter().any(|p| p.id() == *id))
            .take(5)
            .cloned()
            .collect();
        self.restoring = self
            .workspace
            .connections
            .iter()
            .filter(|(id, _)| self.profiles.iter().any(|p| p.id() == *id))
            .map(|(id, db)| (id.clone(), db.clone()))
            .collect();
        for id in self.restoring.keys().cloned().collect::<Vec<_>>() {
            self.connect_saved_profile(id, window, cx);
        }
    }

    pub(super) fn remember(&mut self, cx: &mut Context<Self>) {
        if !self.workspace_ready || self.quitting || !self.restoring.is_empty() {
            return;
        }
        let active = self
            .tabs
            .iter()
            .find(|t| Some(&t.id) == self.active_tab_id.as_ref());
        let mut state = Workspace {
            english: self.lang_en,
            font_delta: self.font_delta,
            recent: self.recent.clone(),
            ..Default::default()
        };
        state
            .recent
            .retain(|id| self.profiles.iter().any(|p| p.id() == id));
        for session in &self.sessions {
            let Some(id) = session.profile_id() else {
                continue;
            };
            if session.reconnect_required()
                || self.temporary_sessions.contains(session.connection_id())
                || !self.profiles.iter().any(|p| p.id() == id)
            {
                continue;
            }
            let database = match session {
                ConnectSession::Postgres { info, .. } => info.database.clone(),
                ConnectSession::Redis { info, .. } => info.db.to_string(),
            };
            if active.is_some_and(|t| t.connection_id == session.connection_id()) {
                state.active = Some(id.to_owned());
            }
            if state.active.as_deref() != Some(id)
                || active.is_some_and(|t| t.connection_id == session.connection_id())
            {
                state.connections.insert(id.to_owned(), database);
            }
        }
        if self.workspace != state
            && let Some(path) = &self.workspace_path
        {
            if let Err(err) = state.write(path) {
                self.banner = Some(WorkbenchBanner::Warning(tr_fmt!(
                    "작업 공간 저장 실패: {err}",
                    "Could not save workspace. {err}"
                )));
                cx.notify();
            }
            self.workspace = state;
        }
    }
}

#[cfg(test)]
#[::core::prelude::v1::test]
fn workspace_roundtrip_contains_only_saved_references() {
    let p = std::env::temp_dir().join(format!("dbgate-{}-workspace.json", std::process::id()));
    let state = Workspace {
        connections: BTreeMap::from([("pg".into(), "app".into()), ("redis".into(), "2".into())]),
        active: Some("pg".into()),
        recent: vec!["pg".into()],
        english: true,
        font_delta: 1,
    };
    state.write(&p).unwrap();
    let data = std::fs::read(&p).unwrap();
    std::fs::remove_file(&p).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&data).unwrap();
    let mut keys: Vec<&str> = json
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["active", "connections", "english", "font_delta", "recent"]);
    assert_eq!(serde_json::from_slice::<Workspace>(&data).unwrap(), state);
}
