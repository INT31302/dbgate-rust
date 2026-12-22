// Only display preferences are kept here. Credentials and endpoints stay in the native profile.
export const colors = ['#74baff', '#60d6b0', '#f5c163', '#ff8585', '#bf9cff', '#ff9d70'];

const appearanceCache = new Map();
const MISS = Symbol('miss');

if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
  window.addEventListener('storage', event => {
    if (!event?.key || event.key.startsWith('dbgate.appearance.')) {
      appearanceCache.clear();
    }
  });
}

export function loadAppearance(profileId, fallback = {}) {
  if (profileId) {
    let cached = appearanceCache.get(profileId);
    if (cached === undefined) {
      try {
        const raw = localStorage.getItem('dbgate.appearance.' + profileId);
        const stored = raw ? JSON.parse(raw) : null;
        cached = stored
          ? { color: colors.includes(stored.color) ? stored.color : '', production: stored.production === true }
          : MISS;
      } catch {
        // WebView storage may be disabled.
        cached = MISS;
      }
      appearanceCache.set(profileId, cached);
    }
    if (cached !== MISS) return cached;
  }
  return { color: fallback.color || '', production: Boolean(fallback.production) };
}

export function saveAppearance(profileId, appearance) {
  if (profileId) {
    if (appearance) {
      appearanceCache.set(profileId, {
        color: colors.includes(appearance.color) ? appearance.color : '',
        production: appearance.production === true,
      });
    } else {
      appearanceCache.set(profileId, MISS);
    }
  }
  try {
    const key = 'dbgate.appearance.' + profileId;
    if (appearance) localStorage.setItem(key, JSON.stringify(appearance));
    else localStorage.removeItem(key);
  } catch {
    // The current session still receives the selected appearance.
  }
}

export function connectionName(session) {
  return session.profileName || `${session.info.host}:${session.info.port}`;
}

export function connectionColor(session) {
  return session.color || (session.production ? '#ff8585' : session.engine === 'redis' ? '#ff9d70' : '#74baff');
}
