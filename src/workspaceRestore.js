// Only reference native saved profiles. Never serialize a session, connection input or tab.
const key = 'dbgate.tauri.openConnections';
let lastPersistedValue = null;

export function readWorkspace(profiles) {
  const entries = new Map();
  try {
    const raw = localStorage.getItem(key);
    lastPersistedValue = raw;
    const saved = JSON.parse(raw);
    const byId = new Map(profiles.map(profile => [profile.id, profile]));
    if (Array.isArray(saved?.connections)) {
      for (const item of saved.connections) {
        const profile = byId.get(item?.id);
        if (!profile || (!profile.saveSecrets && item.passwordless !== true)) continue;
        entries.set(profile.id, {
          id: profile.id,
          passwordless: item.passwordless === true,
          database: typeof item.database === 'string' ? item.database : null,
        });
      }
    }
    const recent = Array.isArray(saved?.recent) ? saved.recent.filter(id => byId.has(id)).slice(0, 5) : [];
    return { entries, recent, active: entries.has(saved?.active) ? saved.active : null };
  } catch {
    return { entries, recent: [], active: null };
  }
}

export function rememberWorkspace(sessions, active, pending, profiles, recent) {
  const entries = new Map(pending);
  const byId = new Map(profiles.map(profile => [profile.id, profile]));
  for (const session of sessions) {
    const profile = byId.get(session.profileId);
    if (!profile || session.skipRestore || (!profile.saveSecrets && !session.passwordless)) continue;
    entries.set(profile.id, {
      id: profile.id,
      passwordless: Boolean(session.passwordless),
      database: session.restoreDatabase ?? null,
    });
  }
  const connections = [...entries.values()].filter(item => byId.has(item.id));
  try {
    const value = JSON.stringify({
      connections,
      recent: recent.filter(id => byId.has(id)),
      active: entries.has(active) ? active : null,
    });
    if (lastPersistedValue !== value) {
      lastPersistedValue = value;
      localStorage.setItem(key, value);
    }
  } catch {
    // WebView storage can be unavailable. Manual connections still work.
  }
}
