// Lazy-load Ace Editor (~669 KB minified) and syntax modes only when an editor actually mounts,
// keeping cold startup fast when opening SavedConnections, ConnectForm, or Data Viewer tabs.
let aceBasePromise = null;
const modePromises = new Map();

async function ensureAceBase() {
  if (!aceBasePromise) {
    aceBasePromise = (async () => {
      const aceMod = await import('ace-builds/src-noconflict/ace');
      await import('ace-builds/src-noconflict/theme-tomorrow_night');
      return aceMod.default || aceMod;
    })();
  }
  return aceBasePromise;
}

async function ensureMode(mode) {
  if (!mode) return;
  let promise = modePromises.get(mode);
  if (!promise) {
    if (mode === 'pgsql') {
      promise = import('ace-builds/src-noconflict/mode-pgsql');
    } else if (mode === 'json') {
      promise = import('ace-builds/src-noconflict/mode-json');
    } else {
      return;
    }
    modePromises.set(mode, promise);
  }
  await promise;
}

export async function loadAce(mode = null) {
  const ace = await ensureAceBase();
  await ensureMode(mode);
  return ace;
}

export function prewarmAce(mode = null) {
  if (typeof window === 'undefined') return;
  const run = () => {
    void loadAce(mode).catch(() => {});
  };
  if (typeof window.requestIdleCallback === 'function') {
    window.requestIdleCallback(run, { timeout: 1500 });
  } else {
    setTimeout(run, 300);
  }
}
