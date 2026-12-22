<script>
  import EngineIcon from './EngineIcon.svelte';
  import { onDestroy, onMount, tick } from 'svelte';
  import { get } from 'svelte/store';
  import SavedConnections from './SavedConnections.svelte';
  import ConnectForm from './ConnectForm.svelte';
  import ObjectFinder from './ObjectFinder.svelte';
  import ConnectionTree from './ConnectionTree.svelte';
  import UpdateModal from './UpdateModal.svelte';
  import { locale, t, toggleLocale } from './i18n.js';
  import {
    buildTreeGroups,
    computeContainerOrders,
    countPgDirtyChanges,
    DEFAULT_PG_SQL,
    DEFAULT_REDIS_CMD,
    invokeTauri,
    isMacPlatform,
    normalizeError,
    quoteIdent,
    reconcileRedisDbChange,
    redisCurrentDb,
    redisExecute,
    redisGet,
    redisMutateKey,
    redisScan,
    scriptMayChangeRedisDb,
    sortFolders,
    sortProfiles,
  } from './ipc.js';

  import { connectionColor, connectionName, loadAppearance, saveAppearance } from './connectionAppearance.js';
  import { readWorkspace, rememberWorkspace } from './workspaceRestore.js';
  import { hasChanges, pgChanges, redisSaveInput, remainingRedisDraft } from './workspaceChanges.js';

  let PgWorkbenchComp = null;
  let RedisWorkbenchComp = null;
  let pgWorkbenchPromise = null;
  let redisWorkbenchPromise = null;

  function ensureWorkbench(engine) {
    if (engine === 'postgres') {
      if (PgWorkbenchComp) return Promise.resolve(PgWorkbenchComp);
      if (!pgWorkbenchPromise) {
        pgWorkbenchPromise = import('./PostgresWorkbench.svelte').then(m => {
          PgWorkbenchComp = m.default;
          return PgWorkbenchComp;
        });
      }
      return pgWorkbenchPromise;
    }
    if (RedisWorkbenchComp) return Promise.resolve(RedisWorkbenchComp);
    if (!redisWorkbenchPromise) {
      redisWorkbenchPromise = import('./RedisWorkbench.svelte').then(m => {
        RedisWorkbenchComp = m.default;
        return RedisWorkbenchComp;
      });
    }
    return redisWorkbenchPromise;
  }

  let guard = null;
  let guarding = false;
  let explorerOpen = true;
  let finderOpen = false;
  let editorOverlayOpen = false;
  const isMac = isMacPlatform();
  const finderShortcut = isMac ? '⌘ P' : 'Ctrl P';

  function chooseObject({ session, item }) {
    finderOpen = false;
    // Prefer the most recently used tab, including its filters and unsaved edits.
    const existing = orderedMruTabs().find(
      tab =>
        tab.connectionId === session.id &&
        (session.engine === 'postgres'
          ? tab.type === 'pg-preview' &&
            tab.database === session.info.database &&
            tab.schema === item.schema &&
            tab.name === item.name
          : tab.type === 'redis-key' && tab.db === session.info.db && tab.key === item.key)
    );
    if (existing) selectWorkTab(existing.id);
    else if (session.engine === 'postgres') openOrFocusPgPreview(session.id, item);
    else openOrFocusRedisKey(session.id, item.key);
  }
  const EXPLORER_WIDTH_STORAGE_KEY = 'dbgate.tauri.explorerWidth';
  const DEFAULT_EXPLORER_WIDTH = 280;
  const MIN_EXPLORER_WIDTH = 220;
  const MAX_EXPLORER_WIDTH = 640;

  const FONT_DELTA_STORAGE_KEY = 'dbgate.tauri.fontDelta';
  const MIN_FONT_DELTA = -3;
  const MAX_FONT_DELTA = 9;
  const BASE_DATA_FONT_SIZE = 13;
  const BASE_EDITOR_FONT_SIZE = 15;
  const BASE_DDL_FONT_SIZE = 14;

  function clampFontDelta(delta) {
    const parsed = Math.round(Number(delta));
    if (!Number.isFinite(parsed)) return 0;
    return Math.max(MIN_FONT_DELTA, Math.min(MAX_FONT_DELTA, parsed));
  }

  function loadFontDelta() {
    try {
      const raw = typeof localStorage !== 'undefined' ? localStorage.getItem(FONT_DELTA_STORAGE_KEY) : null;
      if (raw === null || raw === '') return 0;
      return clampFontDelta(raw);
    } catch {
      // Ignore storage errors in restricted webviews.
    }
    return 0;
  }

  function persistFontDelta(delta) {
    try {
      if (typeof localStorage !== 'undefined') {
        localStorage.setItem(FONT_DELTA_STORAGE_KEY, String(delta));
      }
    } catch {
      // Ignore storage errors.
    }
  }

  let fontDelta = loadFontDelta();

  function setFontDelta(nextDelta) {
    const clamped = clampFontDelta(nextDelta);
    fontDelta = clamped;
    persistFontDelta(fontDelta);
  }

  function adjustFontDelta(step) {
    setFontDelta(fontDelta + step);
  }

  function resetFontDelta() {
    setFontDelta(0);
  }

  $: dataFontSize = BASE_DATA_FONT_SIZE + fontDelta;
  $: editorFontSize = BASE_EDITOR_FONT_SIZE + fontDelta;
  $: ddlFontSize = BASE_DDL_FONT_SIZE + fontDelta;
  $: fontShortcutHint = isMac ? '⌘+ / ⌘- / ⌘0' : 'Ctrl+ / Ctrl- / Ctrl+0';
  $: fontResetTitle = t(lang, 'shell.fontResetTitle', {
    data: dataFontSize,
    editor: editorFontSize,
    shortcuts: fontShortcutHint,
  });

  function clampExplorerWidth(width) {
    const viewportCap =
      typeof window !== 'undefined' && Number.isFinite(window.innerWidth) && window.innerWidth > 0
        ? Math.max(MIN_EXPLORER_WIDTH, Math.min(MAX_EXPLORER_WIDTH, window.innerWidth - 360))
        : MAX_EXPLORER_WIDTH;
    return Math.round(Math.max(MIN_EXPLORER_WIDTH, Math.min(viewportCap, width)));
  }

  function loadExplorerWidth() {
    try {
      const raw = typeof localStorage !== 'undefined' ? localStorage.getItem(EXPLORER_WIDTH_STORAGE_KEY) : null;
      const parsed = raw !== null ? Number(raw) : NaN;
      if (Number.isFinite(parsed) && parsed >= MIN_EXPLORER_WIDTH) {
        return clampExplorerWidth(parsed);
      }
    } catch {
      // Ignore storage errors in restricted webviews.
    }
    return clampExplorerWidth(DEFAULT_EXPLORER_WIDTH);
  }

  function persistExplorerWidth(width) {
    try {
      if (typeof localStorage !== 'undefined') {
        localStorage.setItem(EXPLORER_WIDTH_STORAGE_KEY, String(width));
      }
    } catch {
      // Ignore storage errors.
    }
  }

  let explorerWidth = loadExplorerWidth();
  let tabStrip;
  let groupStrip;

  function showDialog(node) {
    const previous = document.activeElement;
    node.showModal();
    function keepFocus(event) {
      if (event.key !== 'Tab') return;
      const targets = Array.from(node.querySelectorAll('button, input, textarea, select, summary, [tabindex]')).filter(
        el => el.tabIndex >= 0 && !el.disabled && el.getClientRects().length
      );
      if (!targets.length) return;
      const start = targets[0];
      const end = targets[targets.length - 1];
      if ((event.shiftKey && event.target === start) || (!event.shiftKey && event.target === end)) {
        event.preventDefault();
        (event.shiftKey ? end : start).focus();
      }
    }
    node.addEventListener('keydown', keepFocus);
    node
      .querySelector(
        '[data-testid="ObjectFinder_search"], [data-testid="ConnectForm_profileName"], [data-testid="WorkbenchShell_cancelChanges"], [data-testid="WorkbenchShell_confirmDeleteCancel"], [data-testid="UpdateModal_install"], [data-testid="UpdateModal_close"]'
      )
      ?.focus();
    return {
      destroy() {
        node.removeEventListener('keydown', keepFocus);
        node.close();
        if (previous?.isConnected) previous.focus({ preventScroll: true });
      },
    };
  }

  function choose(action) {
    if (!guard || guard.saving) return;
    guard.resolve(action);
  }

  async function protectEdits(tabs) {
    if (guarding) return false;
    guarding = true;
    try {
      for (const candidate of tabs) {
        const tab = getWorkTab(candidate.id);
        if (!tab || !hasChanges(tab)) continue;
        const owner = getSession(tab.connectionId);
        if (!owner || tab.busy) return false;
        const input = tab.type === 'redis-key' ? redisSaveInput(tab) : pgChanges(tab);
        const staleRedisTab = tab.type === 'redis-key' && tab.db !== owner.info?.db;
        const action = await new Promise(resolve => {
          guard = {
            resolve,
            tab,
            owner,
            canSave: Boolean(input) && !owner.sessionLost && !staleRedisTab,
            saving: false,
          };
        });
        if (action === 'cancel') return false;
        if (action === 'review') {
          activeWorkTabId = tab.id;
          return false;
        }
        // Discard only when the requested operation actually removes the tab.
        if (action === 'discard') continue;
        guard = { ...guard, saving: true };
        const ok =
          tab.type === 'redis-key'
            ? await mutateRedisKeyTab(tab.id, input)
            : await applyPgTableChangesTab(tab.id, input);
        if (!ok || hasChanges(getWorkTab(tab.id))) {
          activeWorkTabId = tab.id;
          return false;
        }
      }
      return true;
    } finally {
      guard = null;
      guarding = false;
    }
  }

  async function revealTab(id, strip) {
    if (!strip || !id) return;
    await tick();
    strip.querySelector('[data-active="true"]')?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }

  let explorerResizeRaf = null;
  let pendingExplorerWidth = null;

  function setExplorerWidth(nextWidth, persist = true) {
    explorerWidth = clampExplorerWidth(nextWidth);
    if (persist) persistExplorerWidth(explorerWidth);
  }

  function resizeExplorer(event) {
    pendingExplorerWidth = event.clientX;
    if (explorerResizeRaf !== null) return;
    explorerResizeRaf = requestAnimationFrame(() => {
      explorerResizeRaf = null;
      if (pendingExplorerWidth !== null) {
        setExplorerWidth(pendingExplorerWidth, false);
      }
    });
  }

  function finishResizeExplorer() {
    if (explorerResizeRaf !== null) {
      cancelAnimationFrame(explorerResizeRaf);
      explorerResizeRaf = null;
    }
    if (pendingExplorerWidth !== null) {
      setExplorerWidth(pendingExplorerWidth, true);
      pendingExplorerWidth = null;
    } else {
      persistExplorerWidth(explorerWidth);
    }
  }

  let sessions = [];
  let loadingLayout = true;
  let layoutReady = false;
  let pendingRestore = new Map();
  let recentProfileIds = [];
  let restoreFocus = null;
  let restoreOrder = new Map();
  let savedFolders = [];
  let savedProfiles = [];
  let savedProfilesError = null;
  let layoutBusy = false;
  let connectingProfileIds = new Set();
  let deletingProfileIds = new Set();
  let savedProfileErrors = {};
  let workTabs = [];
  let activeWorkTabId = null;
  let tabMruOrder = [];
  let switcherOpen = false;
  let switcherTabs = [];
  let switcherIndex = 0;
  let showConnectModal = false;
  let connectDraft = null;
  let connectModalLocked = false;
  let pendingDeleteProfile = null;
  let inlineWorkspaceEl = null;
  let workTabCounter = 0;

  let appVersion = '';
  let updateModalOpen = false;
  let updateStatus = 'idle';
  let updateInfo = null;
  let updateProgress = { downloaded: 0, total: null };
  let updateError = null;
  let startupUpdateTimer = null;

  $: updateLocked =
    updateStatus === 'downloading' || updateStatus === 'installing' || updateStatus === 'restarting';
  $: updateAvailableVersion = updateInfo?.available ? updateInfo.version : null;

  async function loadAppVersion() {
    if (!window.__TAURI__) return;
    try {
      const info = await invokeTauri('get_app_version');
      if (info?.version) appVersion = info.version;
    } catch {
      // Ignore outside desktop runtime.
    }
  }

  async function checkForUpdates({ silent = false } = {}) {
    if (!window.__TAURI__ || updateLocked || updateStatus === 'checking') return;
    if (!silent) {
      updateStatus = 'checking';
      updateError = null;
    }
    try {
      const result = await invokeTauri('check_for_update');
      if (result?.currentVersion) appVersion = result.currentVersion;
      updateInfo = result;
      updateError = null;
      if (result?.available) {
        updateStatus = 'available';
      } else if (!silent || updateModalOpen) {
        updateStatus = 'up-to-date';
      } else {
        updateStatus = 'idle';
      }
    } catch (e) {
      if (silent) return;
      updateError = normalizeError(e, 'check_for_update', 'postgres', get(locale));
      updateStatus = 'error';
    }
  }

  function openUpdateModalAndCheck() {
    if (!window.__TAURI__) return;
    closeSwitcher();
    finderOpen = false;
    updateModalOpen = true;
    if (updateLocked || updateStatus === 'checking') return;
    if (updateInfo?.available) {
      updateStatus = 'available';
      return;
    }
    checkForUpdates({ silent: false });
  }

  function closeUpdateModal() {
    if (updateLocked) return;
    updateModalOpen = false;
  }

  function handleUpdateProgress(event) {
    const detail = event?.detail;
    if (!detail) return;
    if (detail.stage === 'installing') {
      updateStatus = 'installing';
    } else if (detail.stage === 'downloading') {
      updateStatus = 'downloading';
    }
    updateProgress = {
      downloaded: Number(detail.downloaded || 0),
      total: typeof detail.total === 'number' && detail.total > 0 ? detail.total : null,
    };
  }

  async function installUpdate() {
    if (updateLocked || !updateInfo?.available) return;
    const accepted = await protectEdits(workTabs);
    if (!accepted) return;
    updateStatus = 'downloading';
    updateProgress = { downloaded: 0, total: null };
    updateError = null;
    try {
      await invokeTauri('install_update');
      updateStatus = 'restarting';
      flushRememberWorkspace();
      await invokeTauri('restart_app');
    } catch (e) {
      updateError = normalizeError(e, 'install_update', 'postgres', get(locale));
      updateStatus = 'error';
    }
  }

  function profileHasKeychainSecrets(profile) {
    return Boolean(
      profile?.saveSecrets &&
      (profile.hasSavedPassword ||
        profile.hasSavedSshPassword ||
        profile.hasSavedSshPassphrase ||
        profile.hasSavedClientKeyPassword)
    );
  }

  $: pendingDeleteDeleting = Boolean(pendingDeleteProfile && deletingProfileIds.has(pendingDeleteProfile.profile.id));

  function applyWorkspaceLayout(layout) {
    const nextFolders = sortFolders(layout?.folders || []);
    const nextProfiles = sortProfiles(layout?.profiles || []);
    const validFolderIds = new Set(nextFolders.map(f => f.id));
    const profileById = new Map(nextProfiles.map(p => [p.id, p]));

    savedFolders = nextFolders;
    savedProfiles = nextProfiles;
    sessions = sessions.map(s => {
      if (s.profileId) {
        const linked = profileById.get(s.profileId);
        if (linked) {
          return {
            ...s,
            profileName: linked.name || s.profileName,
            folderId: linked.folderId && validFolderIds.has(linked.folderId) ? linked.folderId : null,
            sortOrder: linked.sortOrder ?? 0,
          };
        }
      }
      if (s.folderId && !validFolderIds.has(s.folderId)) {
        return { ...s, folderId: null };
      }
      return s;
    });
    if (connectDraft?.folderId && !validFolderIds.has(connectDraft.folderId)) {
      connectDraft = { ...connectDraft, folderId: null };
    }
  }

  async function loadWorkspaceLayout() {
    savedProfilesError = null;
    try {
      const layout = await invokeTauri('list_workspace_layout');
      applyWorkspaceLayout(layout);
      const previous = readWorkspace(savedProfiles);
      pendingRestore = previous.entries;
      recentProfileIds = previous.recent;
      restoreFocus = previous.active;
      restoreOrder = new Map([...pendingRestore.keys()].map((id, i) => [id, i]));
      layoutReady = true;
      for (const profile of savedProfiles) {
        const entry = pendingRestore.get(profile.id);
        if (entry) connectSavedProfile(profile, entry);
      }
    } catch (e) {
      const err = normalizeError(e, 'list_workspace_layout', 'postgres', get(locale));
      if (!err.message.includes('데스크톱 앱') && !err.message.includes('desktop app')) {
        savedProfilesError = err;
      }
    } finally {
      loadingLayout = false;
    }
  }

  function closeSwitcher() {
    switcherOpen = false;
    switcherTabs = [];
    switcherIndex = 0;
  }

  function orderedMruTabs(tabs = workTabs) {
    const byId = new Map(tabs.map(tab => [tab.id, tab]));
    const out = [];
    const seen = new Set();
    for (const id of tabMruOrder) {
      const tab = byId.get(id);
      if (tab && !seen.has(id)) {
        seen.add(id);
        out.push(tab);
      }
    }
    for (const tab of tabs) {
      if (!seen.has(tab.id)) {
        seen.add(tab.id);
        out.push(tab);
      }
    }
    return out;
  }

  function commitSwitcherIndex(idx) {
    const chosen = switcherTabs[idx];
    closeSwitcher();
    if (chosen && workTabs.some(tab => tab.id === chosen.id)) {
      selectWorkTab(chosen.id);
    }
  }

  let quitHintTimer;
  let quitHint = false;

  function clearQuitHint() {
    clearTimeout(quitHintTimer);
    quitHint = false;
  }

  function showAboveDialog(node) {
    // Native dialogs occupy the top layer, above regular fixed elements.
    if (node.showPopover) {
      node.popover = 'manual';
      node.showPopover();
    }
  }

  function showQuitHint() {
    clearTimeout(quitHintTimer);
    quitHint = true;
    quitHintTimer = setTimeout(clearQuitHint, 1500);
  }

  async function confirmQuit() {
    clearQuitHint();
    if (updateLocked) {
      await invokeTauri('finish_quit', { accepted: false });
      return;
    }
    closeSwitcher();
    finderOpen = false;
    pendingDeleteProfile = null;
    updateModalOpen = false;
    let accepted = false;
    try {
      accepted = await protectEdits(workTabs);
    } finally {
      await invokeTauri('finish_quit', { accepted });
    }
  }

  function closeActiveTab() {
    if (
      guarding ||
      pendingDeleteProfile ||
      updateModalOpen ||
      showConnectModal ||
      finderOpen ||
      switcherOpen ||
      editorOverlayOpen ||
      !activeWorkTabId
    ) {
      return;
    }
    closeWorkTab(activeWorkTabId);
  }

  function refreshActiveViewer() {
    if (overlayOpen || editorOverlayOpen || !activeWorkTab) return;
    const { id, type, viewMode } = activeWorkTab;
    if (type === 'pg-preview') {
      if (viewMode === 'ddl') loadPgDdlTab(id, true);
      else runPgPreviewTab(id);
    } else if (type === 'redis-key') {
      runRedisKeyPreviewTab(id);
    }
  }

  function dismissOverlay() {
    if (guard) choose('cancel');
    else if (pendingDeleteProfile) cancelDeleteSavedProfile();
    else if (updateModalOpen) closeUpdateModal();
    else if (finderOpen) finderOpen = false;
    else if (showConnectModal) closeConnectModal();
    else if (switcherOpen) closeSwitcher();
  }

  $: overlayOpen = Boolean(
    guard || pendingDeleteProfile || updateModalOpen || finderOpen || showConnectModal || switcherOpen
  );
  $: if (isMac && window.__TAURI__) {
    invokeTauri('set_escape_target', { active: overlayOpen });
  }

  function handleWorkspaceKeydown(event) {
    restoreFocus = null;
    if (event.key === 'Escape' && overlayOpen && !event.isComposing) {
      event.preventDefault();
      event.stopImmediatePropagation();
      dismissOverlay();
      return;
    }
    const primary = isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
    if (primary && !event.altKey && !event.shiftKey && (event.code === 'KeyW' || event.code === 'KeyR')) {
      event.preventDefault();
      event.stopPropagation();
      if (event.repeat || event.isComposing) return;
      if (event.code === 'KeyW') closeActiveTab();
      else refreshActiveViewer();
      return;
    }

    if (!overlayOpen && primary && !event.altKey && !event.isComposing) {
      if (event.key === '=' || event.key === '+' || event.code === 'NumpadAdd') {
        event.preventDefault();
        event.stopPropagation();
        adjustFontDelta(1);
        return;
      }
      if (event.key === '-' || event.key === '_' || event.code === 'NumpadSubtract') {
        event.preventDefault();
        event.stopPropagation();
        adjustFontDelta(-1);
        return;
      }
      if (event.key === '0' || event.code === 'Numpad0') {
        event.preventDefault();
        event.stopPropagation();
        resetFontDelta();
        return;
      }
    }

    if (guard || pendingDeleteProfile || updateModalOpen || showConnectModal || sessions.length === 0) return;

    if (editorOverlayOpen) {
      if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Tab') {
        event.preventDefault();
        event.stopPropagation();
      }
      return;
    }

    if (
      (event.metaKey || event.ctrlKey) &&
      !event.altKey &&
      !event.shiftKey &&
      event.code === 'KeyP' &&
      !event.isComposing
    ) {
      event.preventDefault();
      event.stopPropagation();
      closeSwitcher();
      finderOpen = true;
      return;
    }
    if (finderOpen) return;

    if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Tab') {
      const candidates = switcherOpen ? switcherTabs : orderedMruTabs();
      if (candidates.length < 2) return;
      event.preventDefault();
      event.stopPropagation();

      if (!switcherOpen) {
        switcherTabs = candidates;
        switcherOpen = true;
        switcherIndex = event.shiftKey ? candidates.length - 1 : 1;
      } else {
        const delta = event.shiftKey ? -1 : 1;
        switcherIndex = (switcherIndex + delta + switcherTabs.length) % switcherTabs.length;
      }
    }
  }

  function handleMruKeyup(event) {
    if (!switcherOpen) return;
    if (event.key === 'Control') {
      commitSwitcherIndex(switcherIndex);
    }
  }

  function handleWindowBlur() {
    clearQuitHint();
    if (switcherOpen) {
      closeSwitcher();
    }
  }

  $: {
    const validIds = new Set(workTabs.map(tab => tab.id));
    let next = tabMruOrder.filter(id => validIds.has(id));
    if (activeWorkTabId && validIds.has(activeWorkTabId)) {
      next = [activeWorkTabId, ...next.filter(id => id !== activeWorkTabId)];
    }
    for (const tab of workTabs) {
      if (!next.includes(tab.id)) {
        next.push(tab.id);
      }
    }
    if (next.length !== tabMruOrder.length || next.some((id, i) => id !== tabMruOrder[i])) {
      tabMruOrder = next;
    }
  }

  $: if ((showConnectModal || Boolean(pendingDeleteProfile) || updateModalOpen || workTabs.length < 2) && switcherOpen) {
    closeSwitcher();
  }

  let rememberWorkspaceTimer = null;
  let pendingRememberArgs = null;

  function flushRememberWorkspace() {
    if (rememberWorkspaceTimer !== null) {
      clearTimeout(rememberWorkspaceTimer);
      rememberWorkspaceTimer = null;
    }
    if (pendingRememberArgs) {
      const args = pendingRememberArgs;
      pendingRememberArgs = null;
      rememberWorkspace(args.sessions, args.active, args.pending, args.profiles, args.recent);
    }
  }

  function scheduleRememberWorkspace(nextSessions, nextActive, nextPending, nextProfiles, nextRecent) {
    pendingRememberArgs = {
      sessions: nextSessions,
      active: nextActive,
      pending: nextPending,
      profiles: nextProfiles,
      recent: nextRecent,
    };
    if (rememberWorkspaceTimer !== null) return;
    rememberWorkspaceTimer = setTimeout(() => {
      flushRememberWorkspace();
    }, 120);
  }

  onMount(() => {
    loadWorkspaceLayout();
    loadAppVersion();
    startupUpdateTimer = setTimeout(() => {
      checkForUpdates({ silent: true });
    }, 2500);
    window.addEventListener('keydown', handleWorkspaceKeydown, true);
    window.addEventListener('keyup', handleMruKeyup);
    window.addEventListener('blur', handleWindowBlur);
    window.addEventListener('beforeunload', flushRememberWorkspace);
  });

  onDestroy(() => {
    flushRememberWorkspace();
    if (startupUpdateTimer !== null) {
      clearTimeout(startupUpdateTimer);
      startupUpdateTimer = null;
    }
    if (explorerResizeRaf !== null) {
      cancelAnimationFrame(explorerResizeRaf);
      explorerResizeRaf = null;
    }
    clearQuitHint();
    window.removeEventListener('keydown', handleWorkspaceKeydown, true);
    window.removeEventListener('keyup', handleMruKeyup);
    window.removeEventListener('blur', handleWindowBlur);
    window.removeEventListener('beforeunload', flushRememberWorkspace);
  });

  function upsertSavedProfile(profile) {
    if (!profile || !profile.id) return;
    const exists = savedProfiles.some(p => p.id === profile.id);
    const next = exists ? savedProfiles.map(p => (p.id === profile.id ? profile : p)) : [...savedProfiles, profile];
    savedProfiles = sortProfiles(next);
    sessions = sessions.map(s =>
      s.profileId === profile.id
        ? {
            ...s,
            profileName: profile.name || s.profileName,
            folderId: profile.folderId ?? null,
            sortOrder: profile.sortOrder ?? 0,
          }
        : s
    );
  }

  async function createFolder(name) {
    const trimmed = String(name || '').trim();
    if (!trimmed || layoutBusy) return false;
    layoutBusy = true;
    savedProfilesError = null;
    try {
      const folder = await invokeTauri('save_connection_folder', {
        input: { name: trimmed, collapsed: false },
      });
      savedFolders = sortFolders([...savedFolders.filter(f => f.id !== folder.id), folder]);
      return true;
    } catch (e) {
      savedProfilesError = normalizeError(e, 'save_connection_folder', 'postgres', get(locale));
      return false;
    } finally {
      layoutBusy = false;
    }
  }

  async function renameFolder(folderId, nextName) {
    const trimmed = String(nextName || '').trim();
    const existing = savedFolders.find(f => f.id === folderId);
    if (!existing || !trimmed || layoutBusy) return false;
    layoutBusy = true;
    savedProfilesError = null;
    try {
      const updated = await invokeTauri('save_connection_folder', {
        input: { id: folderId, name: trimmed, collapsed: Boolean(existing.collapsed) },
      });
      savedFolders = sortFolders(savedFolders.map(f => (f.id === folderId ? updated : f)));
      return true;
    } catch (e) {
      savedProfilesError = normalizeError(e, 'save_connection_folder', 'postgres', get(locale));
      return false;
    } finally {
      layoutBusy = false;
    }
  }

  async function toggleFolderCollapsed(folderId) {
    const existing = savedFolders.find(f => f.id === folderId);
    if (!existing || layoutBusy) return;
    const nextCollapsed = !existing.collapsed;
    savedFolders = savedFolders.map(f => (f.id === folderId ? { ...f, collapsed: nextCollapsed } : f));
    layoutBusy = true;
    savedProfilesError = null;
    try {
      const updated = await invokeTauri('save_connection_folder', {
        input: { id: folderId, name: existing.name, collapsed: nextCollapsed },
      });
      savedFolders = sortFolders(savedFolders.map(f => (f.id === folderId ? updated : f)));
    } catch (e) {
      savedFolders = savedFolders.map(f => (f.id === folderId ? { ...f, collapsed: existing.collapsed } : f));
      savedProfilesError = normalizeError(e, 'save_connection_folder', 'postgres', get(locale));
    } finally {
      layoutBusy = false;
    }
  }

  async function deleteFolder(folderId) {
    if (!folderId || layoutBusy) return;
    layoutBusy = true;
    savedProfilesError = null;
    try {
      const layout = await invokeTauri('delete_connection_folder', { folderId });
      applyWorkspaceLayout(layout);
    } catch (e) {
      savedProfilesError = normalizeError(e, 'delete_connection_folder', 'postgres', get(locale));
    } finally {
      layoutBusy = false;
    }
  }

  async function reorderFolders(orderedFolderIds) {
    if (!Array.isArray(orderedFolderIds) || orderedFolderIds.length < 2 || layoutBusy) return;
    const currentOrder = savedFolders.map(f => f.id);
    if (orderedFolderIds.length === currentOrder.length && orderedFolderIds.every((id, i) => id === currentOrder[i])) {
      return;
    }
    layoutBusy = true;
    savedProfilesError = null;
    try {
      const layout = await invokeTauri('reorder_connections', {
        input: { folderOrder: orderedFolderIds },
      });
      applyWorkspaceLayout(layout);
    } catch (e) {
      savedProfilesError = normalizeError(e, 'reorder_connections', 'postgres', get(locale));
    } finally {
      layoutBusy = false;
    }
  }

  async function moveOrReorderEntry(entry, targetFolderId, options = {}) {
    if (!entry || layoutBusy) return false;
    const normalizedTargetFolderId =
      targetFolderId && savedFolders.some(f => f.id === targetFolderId) ? targetFolderId : null;
    const groups = buildTreeGroups(sessions, savedProfiles, savedFolders);
    const sourceGroup = groups.find(g => g.entries.some(e => e.key === entry.key));
    const targetGroup = groups.find(g => (g.id || null) === normalizedTargetFolderId);
    if (!sourceGroup || !targetGroup) return false;

    const sourceFolderId = sourceGroup.id || null;
    const sameContainer = sourceFolderId === normalizedTargetFolderId;
    const sourceIndex = sourceGroup.entries.findIndex(e => e.key === entry.key);
    const movingEntry = sourceGroup.entries[sourceIndex];
    if (!movingEntry) return false;

    const nextSourceEntries = sourceGroup.entries.filter(e => e.key !== movingEntry.key);
    const baseTargetEntries = sameContainer ? nextSourceEntries : targetGroup.entries.slice();

    let insertIdx = baseTargetEntries.length;
    if (typeof options.delta === 'number' && sameContainer) {
      insertIdx = Math.max(0, Math.min(baseTargetEntries.length, sourceIndex + options.delta));
    } else if (options.targetKey) {
      if (options.targetKey === movingEntry.key) return true;
      const tIdx = baseTargetEntries.findIndex(e => e.key === options.targetKey);
      if (tIdx >= 0) {
        insertIdx = options.position === 'after' ? tIdx + 1 : tIdx;
      }
    }

    const nextTargetEntries = baseTargetEntries.slice();
    nextTargetEntries.splice(insertIdx, 0, { ...movingEntry, folderId: normalizedTargetFolderId });

    if (
      sameContainer &&
      nextTargetEntries.length === sourceGroup.entries.length &&
      nextTargetEntries.every((e, i) => e.key === sourceGroup.entries[i].key)
    ) {
      return true;
    }

    const targetCalc = computeContainerOrders(nextTargetEntries, normalizedTargetFolderId);
    const sourceCalc = sameContainer
      ? { savedPlacements: [], unsavedOrders: new Map() }
      : computeContainerOrders(nextSourceEntries, sourceFolderId);

    const unsavedPatch = new Map();
    for (const [sessId, ord] of targetCalc.unsavedOrders.entries()) {
      unsavedPatch.set(sessId, { folderId: normalizedTargetFolderId, sortOrder: ord });
    }
    for (const [sessId, ord] of sourceCalc.unsavedOrders.entries()) {
      unsavedPatch.set(sessId, { folderId: sourceFolderId, sortOrder: ord });
    }
    if (unsavedPatch.size > 0) {
      sessions = sessions.map(s => {
        const patch = unsavedPatch.get(s.id);
        return patch ? { ...s, ...patch } : s;
      });
    }

    const profilePlacements = [...targetCalc.savedPlacements, ...sourceCalc.savedPlacements];
    if (profilePlacements.length === 0) return true;

    layoutBusy = true;
    savedProfilesError = null;
    try {
      const layout = await invokeTauri('reorder_connections', {
        input: { profilePlacements },
      });
      applyWorkspaceLayout(layout);
      return true;
    } catch (e) {
      savedProfilesError = normalizeError(e, 'reorder_connections', 'postgres', get(locale));
      return false;
    } finally {
      layoutBusy = false;
    }
  }

  function clearSavedProfileError(profileId) {
    if (!savedProfileErrors[profileId]) return;
    const next = { ...savedProfileErrors };
    delete next[profileId];
    savedProfileErrors = next;
  }

  function buildDraftFromProfile(profile, options = {}) {
    const base = {
      engine: profile.engine === 'redis' ? 'redis' : 'postgres',
      profileId: profile.id,
      name: profile.name || '',
      folderId: profile.folderId || null,
      saveProfile: true,
      saveSecrets: Boolean(profile.saveSecrets),
      hasSavedPassword: Boolean(profile.hasSavedPassword),
      hasSavedSshPassword: Boolean(profile.hasSavedSshPassword),
      hasSavedSshPassphrase: Boolean(profile.hasSavedSshPassphrase),
      hasSavedClientKeyPassword: Boolean(profile.hasSavedClientKeyPassword),
      sslCerts: profile.sslCerts
        ? {
            caCertPath: profile.sslCerts.caCertPath || '',
            clientCertPath: profile.sslCerts.clientCertPath || '',
            clientKeyPath: profile.sslCerts.clientKeyPath || '',
          }
        : null,
      sshTunnel: profile.sshTunnel || null,
      initialError: options.initialError || null,
    };

    if (base.engine === 'postgres') {
      return {
        ...base,
        host: profile.host || 'localhost',
        port: profile.port || 5432,
        database: profile.database || '',
        user: profile.user || 'postgres',
        sslMode: profile.sslMode || 'prefer',
      };
    }

    return {
      ...base,
      host: profile.host || 'localhost',
      port: profile.port || 6379,
      db: profile.db !== undefined && profile.db !== null ? profile.db : '',
      username: profile.username || '',
      tls: Boolean(profile.tls),
      tlsVerify: profile.tls ? Boolean(profile.tlsVerify ?? true) : true,
    };
  }

  $: lang = $locale;
  $: revealTab(activeWorkTabId, tabStrip);
  $: activeOwnerSessionId = activeOwnerSession?.id ?? null;
  $: activeOwnerProfileId = activeOwnerSession?.profileId ?? null;
  $: revealTab(activeOwnerSessionId, groupStrip);

  function observeStrip(node) {
    let rafId = null;
    const observer = new ResizeObserver(() => {
      if (rafId !== null) return;
      rafId = requestAnimationFrame(() => {
        rafId = null;
        revealTab(activeWorkTabId, tabStrip);
        revealTab(activeOwnerSessionId, groupStrip);
      });
    });
    observer.observe(node);
    return {
      destroy: () => {
        if (rafId !== null) cancelAnimationFrame(rafId);
        observer.disconnect();
      },
    };
  }
  $: if (switcherOpen) revealSwitcher(switcherIndex);

  async function revealSwitcher(index) {
    await tick();
    document.querySelectorAll('.tab-switcher-list button')[index]?.scrollIntoView({ block: 'nearest' });
  }
  $: sessionMap = new Map(sessions.map(s => [s.id, s]));
  $: activeWorkTab = workTabs.find(tab => tab.id === activeWorkTabId) || null;
  $: activeOwnerSession = activeWorkTab ? sessionMap.get(activeWorkTab.connectionId) || null : null;
  // Primitive key passed to ConnectionTree so Svelte 4 `safe_not_equal` skips re-walking all
  // sidebar relations/keys whenever unrelated tab state changes.
  $: activeTabKey = !activeWorkTab
    ? ''
    : activeWorkTab.type === 'pg-preview'
      ? `pg\0${activeWorkTab.connectionId}\0${activeWorkTab.database}\0${activeWorkTab.schema}\0${activeWorkTab.name}`
      : activeWorkTab.type === 'redis-key'
        ? `redis\0${activeWorkTab.connectionId}\0${activeWorkTab.db}\0${activeWorkTab.key}`
        : '';
  $: if (layoutReady) {
    const active = restoreFocus ?? activeOwnerProfileId;
    if (active && active !== recentProfileIds[0]) {
      recentProfileIds = [active, ...recentProfileIds.filter(id => id !== active)].slice(0, 5);
    }
    scheduleRememberWorkspace(sessions, active, pendingRestore, savedProfiles, recentProfileIds);
  }
  let busyConnectionIds = new Set();
  $: {
    const nextBusy = new Set();
    for (let i = 0; i < workTabs.length; i += 1) {
      if (workTabs[i].busy) nextBusy.add(workTabs[i].connectionId);
    }
    let changed = nextBusy.size !== busyConnectionIds.size;
    if (!changed) {
      for (const id of nextBusy) {
        if (!busyConnectionIds.has(id)) {
          changed = true;
          break;
        }
      }
    }
    if (changed) busyConnectionIds = nextBusy;
  }

  // Each session has a single current PostgreSQL database or Redis DB index.
  // Group by session ID so equal DB names on separate connections stay isolated.
  function groupWorkTabs(tabs, owners) {
    const groups = new Map(owners.map(owner => [owner.id, { owner, tabs: [] }]));
    for (const tab of tabs) groups.get(tab.connectionId)?.tabs.push(tab);
    return [...groups.values()].filter(group => group.tabs.length);
  }

  $: tabGroups = groupWorkTabs(workTabs, sessions);
  $: activeGroup = tabGroups.find(group => group.owner.id === activeWorkTab?.connectionId);

  function databaseLabel(owner) {
    return owner.engine === 'redis' ? 'db' + owner.info.db : owner.info.database;
  }

  function selectGroup(connectionId) {
    const recent = orderedMruTabs().find(tab => tab.connectionId === connectionId);
    if (recent) selectWorkTab(recent.id);
  }

  function nextActiveTab(remaining, connectionId) {
    const recent = orderedMruTabs(remaining);
    return (recent.find(tab => tab.connectionId === connectionId) || recent[0])?.id ?? null;
  }

  function nextTabId() {
    workTabCounter += 1;
    return `tab-${workTabCounter}`;
  }

  function dedupeKeys(list) {
    const map = new Map();
    for (const item of list || []) {
      if (item && typeof item.key === 'string') {
        map.set(item.key, item);
      }
    }
    return Array.from(map.values());
  }

  function getSession(id) {
    return sessions.find(s => s.id === id) || null;
  }

  function updateSession(id, patch) {
    if (!sessions.some(s => s.id === id)) return false;
    sessions = sessions.map(s => (s.id === id ? { ...s, ...patch } : s));
    return true;
  }

  function getWorkTab(id) {
    return workTabs.find(tab => tab.id === id) || null;
  }

  function updateWorkTab(id, patch) {
    if (!workTabs.some(tab => tab.id === id)) return false;
    workTabs = workTabs.map(tab => (tab.id === id ? { ...tab, ...patch } : tab));
    return true;
  }

  // Non-reactive tab draft sync (used on every editor keystroke) to avoid triggering Svelte 4
  // `safe_not_equal` reactivity storms across WorkbenchShell, ConnectionTree, and data grids.
  function updateWorkTabSilent(id, patch) {
    const tab = workTabs.find(t => t.id === id);
    if (!tab) return false;
    Object.assign(tab, patch);
    return true;
  }

  function isConnectionBusy(connectionId) {
    const session = getSession(connectionId);
    if (!session) return false;
    if (session.busy) return true;
    return workTabs.some(tab => tab.connectionId === connectionId && Boolean(tab.busy));
  }

  function createPgQueryTab(connectionId, seq, initialSql = '') {
    return {
      id: nextTabId(),
      connectionId,
      type: 'pg-query',
      seq,
      editorSql: initialSql,
      editorSelection: null,
      result: null,
      elapsed: 0,
      sourceMeta: null,
      columnWidths: {},
      columnOrder: null,
      columnSignature: '',
      error: null,
      busy: '',
    };
  }

  function createPgPreviewTab(connectionId, database, rel, initialOptions = {}) {
    return {
      id: nextTabId(),
      connectionId,
      type: 'pg-preview',
      database,
      schema: rel.schema,
      name: rel.name,
      kind: rel.kind,
      viewMode: 'data',
      limit: initialOptions.limit ?? 100,
      quickFilter: initialOptions.quickFilter ?? '',
      filters: Array.isArray(initialOptions.filters) ? initialOptions.filters : [],
      sort: Array.isArray(initialOptions.sort) ? initialOptions.sort : [],
      focusColumn: initialOptions.focusColumn ?? null,
      focusNonce: initialOptions.focusNonce ?? 0,
      tableData: null,
      dataElapsed: 0,
      dataError: null,
      stagedUpdates: {},
      stagedDeletes: [],
      stagedInserts: [],
      saveMessage: null,
      ddlData: null,
      ddlElapsed: 0,
      ddlError: null,
      columnWidths: {},
      columnOrder: null,
      columnSignature: '',
      sourceMeta: { type: 'relation', schema: rel.schema, name: rel.name, kind: rel.kind },
      error: null,
      busy: '',
    };
  }

  function createRedisConsoleTab(connectionId, seq, initialCommand = '') {
    return {
      id: nextTabId(),
      connectionId,
      type: 'redis-console',
      seq,
      commandText: initialCommand,
      editorSelection: null,
      commandResult: null,
      elapsed: 0,
      sourceMeta: null,
      columnWidths: {},
      columnSignature: '',
      error: null,
      busy: '',
    };
  }

  function createRedisKeyTab(connectionId, db, key) {
    return {
      id: nextTabId(),
      connectionId,
      type: 'redis-key',
      db,
      key,
      keyPreview: null,
      elapsed: 0,
      saveMessage: null,
      columnWidths: {},
      columnSignature: '',
      sourceMeta: { type: 'key', key },
      error: null,
      busy: '',
    };
  }

  function workTabTitle(tab, owner, currentLang) {
    if (!owner) return tab.id;
    return connectionName(owner) + ' / ' + databaseLabel(owner) + ' · ' + tabLabel(tab, currentLang);
  }

  function tabLabel(tab, currentLang) {
    if (tab.type === 'pg-query') {
      return t(currentLang, 'shell.tabPgQuery', { seq: tab.seq });
    }
    if (tab.type === 'pg-preview') {
      return tab.schema === 'public' ? tab.name : `${tab.schema}.${tab.name}`;
    }
    if (tab.type === 'redis-console') {
      return t(currentLang, 'shell.tabRedisConsole', { seq: tab.seq });
    }
    return tab.key;
  }

  function workTabTooltip(tab, owner, currentLang) {
    if (!owner) return '';
    return `${workTabTitle(tab, owner, currentLang)} @ ${owner.info.host}:${owner.info.port}`;
  }

  function pgKindShort(kind) {
    if (kind === 'view') return 'V';
    if (kind === 'materialized_view') return 'MV';
    if (kind === 'foreign_table') return 'FT';
    return 'T';
  }

  async function handleConnected(event) {
    const { reconnectConnectionId: priorId, response: incoming } = event.detail;
    const workbenchReady = ensureWorkbench(incoming.engine);
    const prior = getSession(priorId);
    if (
      prior &&
      prior.engine === incoming.engine &&
      (prior.info.host !== incoming.info.host ||
        prior.info.port !== incoming.info.port ||
        prior.info.database !== incoming.info.database ||
        prior.info.db !== incoming.info.db)
    ) {
      const accepted = await protectEdits(workTabs.filter(tab => tab.connectionId === priorId));
      if (!accepted) {
        invokeTauri('disconnect', { connectionId: incoming.connectionId }).catch(() => {});
        closeConnectModal();
        return;
      }
    }
    await workbenchReady;
    const {
      response,
      savedProfile = null,
      saveWarning = null,
      profileId: explicitProfileId = null,
      folderId: explicitFolderId = null,
      sshDraftMeta,
      reconnectConnectionId,
      preservedEditorSql,
      preservedCommandText,
    } = event.detail;
    if (savedProfile) {
      upsertSavedProfile(savedProfile);
      clearSavedProfileError(savedProfile.id);
    }
    const id = response.connectionId;
    const oldSession = reconnectConnectionId ? getSession(reconnectConnectionId) : null;
    const isReconnectSameEngine = Boolean(oldSession && oldSession.engine === response.engine);
    const resolvedProfileId =
      savedProfile?.id || explicitProfileId || (isReconnectSameEngine ? oldSession.profileId || null : null);
    const linkedProfile = resolvedProfileId
      ? savedProfiles.find(p => p.id === resolvedProfileId) || savedProfile || null
      : null;
    const resolvedProfileName =
      linkedProfile?.name || event.detail.name || (isReconnectSameEngine ? oldSession.profileName || '' : '');
    const rawFolderId =
      linkedProfile?.folderId ?? explicitFolderId ?? (isReconnectSameEngine ? (oldSession.folderId ?? null) : null);
    const resolvedFolderId = rawFolderId && savedFolders.some(f => f.id === rawFolderId) ? rawFolderId : null;
    let resolvedSortOrder = 0;
    if (linkedProfile) {
      resolvedSortOrder = linkedProfile.sortOrder ?? 0;
    } else if (isReconnectSameEngine) {
      resolvedSortOrder = oldSession.sortOrder ?? 0;
    } else {
      const groups = buildTreeGroups(sessions, savedProfiles, savedFolders);
      const targetGroup = groups.find(g => (g.id || null) === resolvedFolderId);
      const maxOrder = (targetGroup?.entries || []).reduce((acc, item) => Math.max(acc, item.sortOrder ?? 0), -1);
      resolvedSortOrder = Math.floor(maxOrder) + 1;
    }
    const sameTarget =
      isReconnectSameEngine &&
      (response.engine === 'postgres'
        ? oldSession.info.host === response.info.host &&
          oldSession.info.port === response.info.port &&
          oldSession.info.database === response.info.database
        : oldSession.info.host === response.info.host &&
          oldSession.info.port === response.info.port &&
          oldSession.info.db === response.info.db);

    let nextSession;
    if (response.engine === 'postgres') {
      nextSession = {
        id,
        profileId: resolvedProfileId,
        profileName: resolvedProfileName,
        folderId: resolvedFolderId,
        sortOrder: resolvedSortOrder,
        engine: 'postgres',
        info: response.info,
        databases: Array.isArray(response.databases) ? response.databases : [response.info.database],
        relations: response.relations || [],
        kindFilter: sameTarget ? oldSession.kindFilter || 'all' : 'all',
        expanded: true,
        nextTabSeq: isReconnectSameEngine ? oldSession.nextTabSeq || 1 : 1,
        error: saveWarning || null,
        busy: '',
        sessionLost: false,
      };
    } else {
      nextSession = {
        id,
        profileId: resolvedProfileId,
        profileName: resolvedProfileName,
        folderId: resolvedFolderId,
        sortOrder: resolvedSortOrder,
        engine: 'redis',
        info: response.info,
        databases: Array.isArray(response.databases) ? response.databases : [response.info.db],
        keys: dedupeKeys(response.keys),
        cursor: response.cursor || 0,
        hasMore: Boolean(response.hasMore),
        pattern: sameTarget ? (oldSession.pattern ?? '*') : '*',
        typeFilter: sameTarget ? oldSession.typeFilter || 'all' : 'all',
        expanded: true,
        nextTabSeq: isReconnectSameEngine ? oldSession.nextTabSeq || 1 : 1,
        scanSeq: 0,
        error: saveWarning || null,
        busy: '',
        sessionLost: false,
      };
    }

    nextSession.sshDraftMeta = sshDraftMeta || null;
    nextSession.passwordless = Boolean(event.detail.passwordless);
    nextSession.skipRestore = Boolean(saveWarning || !savedProfile);
    nextSession.restoreDatabase = event.detail.restoreEntry?.database ?? null;
    Object.assign(nextSession, event.detail.appearance || loadAppearance(resolvedProfileId));
    if (isReconnectSameEngine) {
      const oldId = oldSession.id;
      sessions = sessions.map(s => (s.id === oldId ? nextSession : s));

      const migrated = [];
      let firstMigratedId = null;
      for (const tab of workTabs) {
        if (tab.connectionId !== oldId) {
          migrated.push(tab);
          continue;
        }
        if (tab.type === 'pg-preview' && (!sameTarget || tab.database !== response.info.database)) {
          continue;
        }
        if (tab.type === 'redis-key' && (!sameTarget || tab.db !== response.info.db)) {
          continue;
        }
        const staleResultReset = !sameTarget
          ? tab.type === 'pg-query'
            ? { result: null, elapsed: 0, sourceMeta: null }
            : tab.type === 'redis-console'
              ? { commandResult: null, elapsed: 0, sourceMeta: null }
              : {}
          : {};
        const nextTab = {
          ...tab,
          ...staleResultReset,
          connectionId: id,
          busy: '',
          error: null,
          ...(tab.type === 'pg-preview' ? { dataError: null, ddlError: null } : {}),
        };
        if (!firstMigratedId) firstMigratedId = nextTab.id;
        migrated.push(nextTab);
      }

      if (!firstMigratedId) {
        const seq = nextSession.nextTabSeq;
        nextSession = { ...nextSession, nextTabSeq: seq + 1 };
        sessions = sessions.map(s => (s.id === id ? nextSession : s));
        const defaultTab =
          response.engine === 'postgres'
            ? createPgQueryTab(id, seq, preservedEditorSql || DEFAULT_PG_SQL)
            : createRedisConsoleTab(id, seq, preservedCommandText || DEFAULT_REDIS_CMD);
        migrated.push(defaultTab);
        firstMigratedId = defaultTab.id;
      }

      const activeWasMigrated =
        activeWorkTabId && migrated.some(tab => tab.id === activeWorkTabId && tab.connectionId === id);
      workTabs = migrated;
      if (!activeWasMigrated) {
        activeWorkTabId = firstMigratedId;
      }
      invokeTauri('disconnect', { connectionId: oldId }).catch(() => {});
    } else {
      const defaultTab =
        response.engine === 'postgres'
          ? createPgQueryTab(id, 1, preservedEditorSql || DEFAULT_PG_SQL)
          : createRedisConsoleTab(id, 1, preservedCommandText || DEFAULT_REDIS_CMD);
      nextSession = { ...nextSession, nextTabSeq: 2 };
      sessions = [...sessions, nextSession];
      workTabs = [...workTabs, defaultTab];
      if (event.detail.restoreEntry) {
        const rank = item => restoreOrder.get(item.profileId) ?? Infinity;
        sessions.sort((a, b) => rank(a) - rank(b));
        if (!activeWorkTabId || restoreFocus === resolvedProfileId) activeWorkTabId = defaultTab.id;
        return;
      }
      activeWorkTabId = defaultTab.id;
    }

    showConnectModal = false;
    connectDraft = null;
    connectModalLocked = false;
  }

  function handleProfileSaved(event) {
    const profile = event.detail?.profile;
    if (profile) {
      upsertSavedProfile(profile);
      clearSavedProfileError(profile.id);
    }
  }

  function handleSaveOnlyComplete(event) {
    const profile = event.detail?.profile;
    const editingConnectionId = event.detail?.editingConnectionId || null;
    if (profile) {
      upsertSavedProfile(profile);
      clearSavedProfileError(profile.id);
      if (editingConnectionId) {
        sessions = sessions.map(s =>
          s.id === editingConnectionId && s.engine === profile.engine
            ? {
                ...s,
                profileId: profile.id,
                skipRestore: false,
                restoreDatabase: null,
                profileName: profile.name || s.profileName,
                ...loadAppearance(profile.id),
                folderId: profile.folderId ?? null,
                sortOrder: profile.sortOrder ?? 0,
              }
            : s
        );
      }
    }
    showConnectModal = false;
    connectDraft = null;
    connectModalLocked = false;
  }

  function editSavedProfile(profile, options = {}) {
    if (!profile) return;
    clearSavedProfileError(profile.id);
    connectDraft = buildDraftFromProfile(profile, options);
    showConnectModal = true;
  }

  async function connectSavedProfile(profile, restoreEntry = null) {
    if (!profile || connectingProfileIds.has(profile.id) || deletingProfileIds.has(profile.id)) return;
    const existingSession = sessions.find(s => s.profileId === profile.id);
    if (existingSession) {
      selectGroup(existingSession.id);
      return;
    }

    clearSavedProfileError(profile.id);

    // If Keychain storage is disabled for this profile, open ConnectForm prefilled for password entry.
    if (!profile.saveSecrets && !restoreEntry?.passwordless) {
      editSavedProfile(profile);
      return;
    }

    connectingProfileIds = new Set([...connectingProfileIds, profile.id]);
    // Preload the target engine's lazy workbench chunk in parallel with the DB network handshake.
    void ensureWorkbench(profile.engine);
    try {
      const database = restoreEntry?.database || null;
      const invokeArgs = database ? { profileId: profile.id, databaseOverride: database } : { profileId: profile.id };
      let response = await invokeTauri('connect_saved_connection', invokeArgs);
      if (database && database !== String(response.info.database ?? response.info.db)) {
        const connectionId = response.connectionId;
        try {
          response = await invokeTauri('switch_database', { connectionId, database });
        } catch (error) {
          // Do not silently expose an editor for the wrong database.
          await invokeTauri('disconnect', { connectionId }).catch(() => {});
          throw error;
        }
      }
      const sshDraftMeta = profile.sshTunnel
        ? {
            privateKeyPath: profile.sshTunnel.authMode === 'keyFile' ? profile.sshTunnel.privateKeyPath || null : null,
            strictHostKeyCheck: Boolean(profile.sshTunnel.strictHostKeyCheck),
          }
        : null;
      await handleConnected({
        detail: {
          response,
          restoreEntry,
          passwordless: restoreEntry?.passwordless,
          savedProfile: profile,
          profileId: profile.id,
          sshDraftMeta,
          reconnectConnectionId: null,
          preservedEditorSql: null,
          preservedCommandText: null,
        },
      });
    } catch (e) {
      const err = normalizeError(e, 'connect_saved_connection', profile.engine, get(locale));
      const needsCredentialPrompt =
        err.kind === 'auth' ||
        err.kind === 'ssh_auth' ||
        ((err.kind === 'validation' || err.kind === 'tls_certificate') &&
          /비밀번호|암호|복호화|passphrase|password/i.test(err.message));
      if (needsCredentialPrompt && !restoreEntry) {
        editSavedProfile(profile, { initialError: err });
      } else {
        savedProfileErrors = { ...savedProfileErrors, [profile.id]: err };
      }
    } finally {
      if (restoreEntry) {
        pendingRestore = new Map(pendingRestore);
        pendingRestore.delete(profile.id);
        if (restoreFocus === profile.id) restoreFocus = null;
      }
      const next = new Set(connectingProfileIds);
      next.delete(profile.id);
      connectingProfileIds = next;
    }
  }

  function requestDeleteSavedProfile(profileId) {
    if (
      !profileId ||
      deletingProfileIds.has(profileId) ||
      connectingProfileIds.has(profileId) ||
      pendingDeleteProfile
    ) {
      return;
    }
    const profile = savedProfiles.find(p => p.id === profileId);
    if (!profile) return;
    pendingDeleteProfile = {
      profile,
      production: Boolean(loadAppearance(profile.id).production),
    };
  }

  function cancelDeleteSavedProfile() {
    if (!pendingDeleteProfile || deletingProfileIds.has(pendingDeleteProfile.profile.id)) return;
    pendingDeleteProfile = null;
  }

  async function confirmDeleteSavedProfile() {
    if (!pendingDeleteProfile) return;
    const profileId = pendingDeleteProfile.profile.id;
    if (deletingProfileIds.has(profileId) || connectingProfileIds.has(profileId)) return;
    try {
      await deleteSavedProfile(profileId);
    } finally {
      if (pendingDeleteProfile?.profile?.id === profileId) {
        pendingDeleteProfile = null;
      }
    }
  }

  async function deleteSavedProfile(profileId) {
    if (!profileId || deletingProfileIds.has(profileId) || connectingProfileIds.has(profileId)) return;
    clearSavedProfileError(profileId);
    deletingProfileIds = new Set([...deletingProfileIds, profileId]);
    try {
      await invokeTauri('delete_saved_connection', { profileId });
      saveAppearance(profileId, null);
      savedProfiles = savedProfiles.filter(p => p.id !== profileId);
      sessions = sessions.map(s => (s.profileId === profileId ? { ...s, profileId: null, profileName: '' } : s));
      if (connectDraft?.profileId === profileId) {
        showConnectModal = false;
        connectDraft = null;
        connectModalLocked = false;
      }
    } catch (e) {
      const target = savedProfiles.find(p => p.id === profileId);
      const err = normalizeError(e, 'delete_saved_connection', target?.engine || 'postgres', get(locale));
      savedProfileErrors = { ...savedProfileErrors, [profileId]: err };
    } finally {
      const next = new Set(deletingProfileIds);
      next.delete(profileId);
      deletingProfileIds = next;
    }
  }

  function openNewConnection() {
    if (sessions.length === 0 && savedProfiles.length === 0) {
      connectDraft = null;
      const firstInput = inlineWorkspaceEl?.querySelector('input:not(:disabled)');
      if (firstInput && typeof firstInput.focus === 'function') {
        firstInput.focus();
      }
      return;
    }
    connectDraft = null;
    showConnectModal = true;
  }

  function closeConnectModal() {
    if (connectModalLocked || guard) return;
    showConnectModal = false;
    connectDraft = null;
  }

  function selectWorkTab(tabId) {
    if (workTabs.some(tab => tab.id === tabId)) {
      activeWorkTabId = tabId;
    }
  }

  async function closeWorkTab(tabId) {
    const target = getWorkTab(tabId);
    if (!target || target.busy || !(await protectEdits([target]))) return;
    const remaining = workTabs.filter(tab => tab.id !== tabId);
    if (activeWorkTabId === tabId) {
      activeWorkTabId = nextActiveTab(remaining, target.connectionId);
    }
    workTabs = remaining;
  }

  function openNewPgQueryTab(connectionId, initialSql = '') {
    const session = getSession(connectionId);
    if (!session || session.engine !== 'postgres' || session.busy === 'disconnect') return;
    const seq = session.nextTabSeq || 1;
    updateSession(connectionId, { nextTabSeq: seq + 1 });
    const tab = createPgQueryTab(connectionId, seq, initialSql);
    workTabs = [...workTabs, tab];
    activeWorkTabId = tab.id;
  }

  function openNewRedisConsoleTab(connectionId, initialCmd = '') {
    const session = getSession(connectionId);
    if (!session || session.engine !== 'redis' || session.busy === 'disconnect') return;
    const seq = session.nextTabSeq || 1;
    updateSession(connectionId, { nextTabSeq: seq + 1 });
    const tab = createRedisConsoleTab(connectionId, seq, initialCmd);
    workTabs = [...workTabs, tab];
    activeWorkTabId = tab.id;
  }

  function openPgPreviewInSqlTab(connectionId, schema, name) {
    const sql = `SELECT * FROM ${quoteIdent(schema)}.${quoteIdent(name)} LIMIT 100;`;
    openNewPgQueryTab(connectionId, sql);
  }

  function openPgDdlInSqlTab(connectionId, ddlText) {
    if (!ddlText) return;
    openNewPgQueryTab(connectionId, ddlText);
  }

  async function disconnectSession(connectionId) {
    const current = getSession(connectionId);
    if (!current || isConnectionBusy(connectionId)) return;
    if (!(await protectEdits(workTabs.filter(tab => tab.connectionId === connectionId)))) return;
    updateSession(connectionId, { busy: 'disconnect', error: null });
    try {
      await invokeTauri('disconnect', { connectionId });
    } catch {
      // Remove the session even if backend already dropped it.
    }

    const removedActive = activeWorkTab?.connectionId === connectionId;
    sessions = sessions.filter(s => s.id !== connectionId);
    const remainingTabs = workTabs.filter(tab => tab.connectionId !== connectionId);
    workTabs = remainingTabs;

    if (sessions.length === 0) {
      activeWorkTabId = null;
      showConnectModal = false;
      connectDraft = null;
      connectModalLocked = false;
    } else if (removedActive) {
      activeWorkTabId = orderedMruTabs()[0]?.id ?? null;
    }
  }

  function openSessionEditModal(connectionId, options = {}) {
    const current = getSession(connectionId);
    if (!current || isConnectionBusy(connectionId)) return;
    const linkedProfile = current.profileId ? savedProfiles.find(p => p.id === current.profileId) || null : null;
    const explicitPreservedText = options.explicitPreservedText ?? null;
    const sessionLostReconnect = Boolean(options.sessionLostReconnect);

    const info = current.info;
    const postgres = current.engine === 'postgres';
    const editorType = postgres ? 'pg-query' : 'redis-console';
    const editor =
      activeWorkTab?.connectionId === connectionId && activeWorkTab.type === editorType
        ? activeWorkTab
        : workTabs.find(tab => tab.connectionId === connectionId && tab.type === editorType);
    const draft = {
      engine: current.engine,
      reconnectConnectionId: connectionId,
      editingConnectionId: sessionLostReconnect ? null : connectionId,
      sessionLostReconnect,
      profileId: linkedProfile?.id || current.profileId || null,
      name: linkedProfile?.name || current.profileName || '',
      folderId: linkedProfile?.folderId ?? current.folderId ?? null,
      saveProfile: sessionLostReconnect ? Boolean(linkedProfile) : true,
      saveSecrets: Boolean(linkedProfile?.saveSecrets),
      hasSavedPassword: Boolean(linkedProfile?.hasSavedPassword),
      hasSavedSshPassword: Boolean(linkedProfile?.hasSavedSshPassword),
      hasSavedSshPassphrase: Boolean(linkedProfile?.hasSavedSshPassphrase),
      hasSavedClientKeyPassword: Boolean(linkedProfile?.hasSavedClientKeyPassword),
      host: info.host,
      port: info.port,
      sslCerts: info.sslCerts || null,
      sshTunnel: info.sshTunnel
        ? {
            ...info.sshTunnel,
            privateKeyPath:
              info.sshTunnel.privateKeyPath ??
              current.sshDraftMeta?.privateKeyPath ??
              linkedProfile?.sshTunnel?.privateKeyPath ??
              '',
            strictHostKeyCheck: Boolean(
              current.sshDraftMeta?.strictHostKeyCheck ?? linkedProfile?.sshTunnel?.strictHostKeyCheck
            ),
          }
        : null,
    };
    if (postgres) {
      Object.assign(draft, {
        database: info.database,
        user: info.user,
        sslMode: info.sslMode,
        preservedEditorSql: explicitPreservedText ?? editor?.editorSql ?? DEFAULT_PG_SQL,
      });
    } else {
      Object.assign(draft, {
        db: info.db,
        username: info.username || '',
        tls: Boolean(info.tlsActive),
        tlsVerify: info.tlsActive ? Boolean(info.tlsVerified) : true,
        preservedCommandText: explicitPreservedText ?? editor?.commandText ?? DEFAULT_REDIS_CMD,
      });
    }

    connectDraft = { ...draft, appearance: loadAppearance(null, current) };
    showConnectModal = true;
  }

  function reconnectSession(connectionId, explicitPreservedText = null) {
    openSessionEditModal(connectionId, { explicitPreservedText, sessionLostReconnect: true });
  }

  function editActiveSession(connectionId) {
    openSessionEditModal(connectionId, { sessionLostReconnect: false });
  }

  // Connection-level commands (tree actions)
  async function refreshPg(connectionId) {
    const current = getSession(connectionId);
    if (!current || current.engine !== 'postgres' || isConnectionBusy(connectionId) || current.sessionLost) {
      return;
    }
    updateSession(connectionId, { busy: 'refresh', error: null });
    try {
      const data = await invokeTauri('refresh', { connectionId });
      const latest = getSession(connectionId);
      if (!latest) return;
      const relations = Array.isArray(data) ? data : data?.relations || [];
      const databases = Array.isArray(data?.databases) ? data.databases : latest.databases;
      updateSession(connectionId, { relations, databases, busy: '' });
    } catch (e) {
      if (!getSession(connectionId)) return;
      const err = normalizeError(e, 'refresh', 'postgres', get(locale));
      updateSession(connectionId, {
        busy: '',
        error: err,
        ...(err.disconnected ? { sessionLost: true } : {}),
      });
    }
  }

  async function switchDatabase(connectionId, database) {
    const current = getSession(connectionId);
    if (!current || isConnectionBusy(connectionId) || current.sessionLost) return false;
    const target = String(database ?? '').trim();
    if (!target) return false;
    if (!(await protectEdits(workTabs.filter(tab => tab.connectionId === connectionId)))) return false;
    updateSession(connectionId, { busy: 'switch_database', error: null });
    try {
      const data = await invokeTauri('switch_database', { connectionId, database: target });
      updateSession(connectionId, { restoreDatabase: target });
      const latest = getSession(connectionId);
      if (!latest) return false;

      if (data.engine === 'postgres') {
        const nextDb = data.info.database;
        updateSession(connectionId, {
          busy: '',
          info: data.info,
          relations: data.relations || [],
          databases: Array.isArray(data.databases) ? data.databases : [nextDb],
          kindFilter: 'all',
          error: null,
        });

        // Preserve open pg-query tabs' SQL & selection; close stale pg-preview tabs from the old DB.
        const nextTabs = [];
        for (const tab of workTabs) {
          if (tab.connectionId !== connectionId) {
            nextTabs.push(tab);
            continue;
          }
          if (tab.type === 'pg-preview' && tab.database !== nextDb) {
            continue;
          }
          if (tab.type === 'pg-query') {
            nextTabs.push({
              ...tab,
              result: null,
              elapsed: 0,
              sourceMeta: null,
              columnWidths: {},
              columnOrder: null,
              columnSignature: '',
              error: null,
            });
          } else {
            nextTabs.push(tab);
          }
        }
        workTabs = nextTabs;
        if (activeWorkTabId && !nextTabs.some(tab => tab.id === activeWorkTabId)) {
          activeWorkTabId = nextActiveTab(nextTabs, connectionId);
        }
      } else {
        const nextDb = data.info.db;
        updateSession(connectionId, {
          busy: '',
          info: data.info,
          keys: dedupeKeys(data.keys),
          cursor: data.cursor || 0,
          hasMore: Boolean(data.hasMore),
          databases: Array.isArray(data.databases) ? data.databases : [nextDb],
          pattern: '*',
          typeFilter: 'all',
          scanSeq: (latest.scanSeq || 0) + 1,
          error: null,
        });

        // Preserve open redis-console tabs' command text & selection; close stale redis-key tabs from the old DB.
        const nextTabs = [];
        for (const tab of workTabs) {
          if (tab.connectionId !== connectionId) {
            nextTabs.push(tab);
            continue;
          }
          if (tab.type === 'redis-key' && tab.db !== nextDb) {
            continue;
          }
          if (tab.type === 'redis-console') {
            nextTabs.push({
              ...tab,
              commandResult: null,
              elapsed: 0,
              sourceMeta: null,
              columnWidths: {},
              columnSignature: '',
              error: null,
            });
          } else {
            nextTabs.push(tab);
          }
        }
        workTabs = nextTabs;
        if (activeWorkTabId && !nextTabs.some(tab => tab.id === activeWorkTabId)) {
          activeWorkTabId = nextActiveTab(nextTabs, connectionId);
        }
      }
      return true;
    } catch (e) {
      if (!getSession(connectionId)) return false;
      const err = normalizeError(e, 'switch_database', current.engine, get(locale));
      updateSession(connectionId, {
        busy: '',
        error: err,
        ...(err.disconnected ? { sessionLost: true } : {}),
      });
      if (current.engine === 'redis' && !err.disconnected) {
        await reconcileRedisSessionDbFromServer(connectionId, { rescan: false, preserveError: err });
      }
      return false;
    }
  }

  function makeStaleRedisDbError(tabDb, activeDb) {
    const isKo = get(locale) === 'ko';
    return {
      kind: 'validation',
      code: null,
      message: isKo
        ? `현재 Redis DB가 db${activeDb}(으)로 변경되어 이전 db${tabDb} 탭의 요청을 중단했습니다.`
        : `Active Redis DB changed to db${activeDb}; blocked operation from stale db${tabDb} tab.`,
      disconnected: false,
    };
  }

  async function applyRedisSessionDbSync(
    connectionId,
    nextDb,
    { originConsoleTabId = null, rescan = true, preserveError = null } = {}
  ) {
    const current = getSession(connectionId);
    if (!current || current.engine !== 'redis') return false;
    const reconciled = reconcileRedisDbChange(current, workTabs, nextDb, {
      originConsoleTabId,
      preserveError,
      hasTabChanges: hasChanges,
    });
    if (!reconciled.changed) return false;

    sessions = sessions.map(s => (s.id === connectionId ? reconciled.session : s));
    workTabs = reconciled.workTabs;
    if (activeWorkTabId && !reconciled.workTabs.some(tab => tab.id === activeWorkTabId)) {
      activeWorkTabId = nextActiveTab(reconciled.workTabs, connectionId);
    }

    if (rescan) {
      await scanRedis(connectionId, '*', false, { force: true });
    }
    return true;
  }

  async function reconcileRedisSessionDbFromServer(
    connectionId,
    { originConsoleTabId = null, rescan = true, preserveError = null } = {}
  ) {
    const current = getSession(connectionId);
    if (!current || current.engine !== 'redis' || current.sessionLost) return false;
    try {
      const serverDb = await redisCurrentDb(connectionId);
      return await applyRedisSessionDbSync(connectionId, serverDb, {
        originConsoleTabId,
        rescan,
        preserveError,
      });
    } catch (syncErr) {
      const err = normalizeError(syncErr, 'redis_current_db', 'redis', get(locale));
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      }
      return false;
    }
  }

  async function scanRedis(connectionId, pattern, append, { force = false } = {}) {
    const current = getSession(connectionId);
    if (
      !current ||
      current.engine !== 'redis' ||
      current.sessionLost ||
      current.busy === 'switch_database' ||
      current.busy === 'disconnect' ||
      (!force && current.busy)
    ) {
      return;
    }
    const cursor = append ? current.cursor || 0 : 0;
    const expectedDb = current.info?.db;
    const scanSeq = (current.scanSeq || 0) + 1;
    updateSession(connectionId, { busy: 'scan', error: null, pattern, scanSeq });
    try {
      const data = await redisScan(connectionId, {
        pattern,
        cursor,
        count: 200,
        expectedDb,
      });
      const latest = getSession(connectionId);
      if (!latest || latest.info?.db !== expectedDb || latest.scanSeq !== scanSeq) return;
      const nextKeys = append ? dedupeKeys([...(latest.keys || []), ...(data.keys || [])]) : dedupeKeys(data.keys);
      updateSession(connectionId, {
        busy: '',
        keys: nextKeys,
        cursor: data.cursor || 0,
        hasMore: Boolean(data.hasMore),
        info: { ...latest.info, dbSize: data.dbSize ?? latest.info.dbSize },
      });
    } catch (e) {
      const latest = getSession(connectionId);
      if (!latest) return;
      const err = normalizeError(e, 'redis_scan', 'redis', get(locale));
      if (err.disconnected) {
        updateSession(connectionId, {
          ...(latest.scanSeq === scanSeq ? { busy: '' } : {}),
          error: err,
          sessionLost: true,
        });
        return;
      }
      if (latest.info?.db !== expectedDb || latest.scanSeq !== scanSeq) return;
      updateSession(connectionId, {
        busy: '',
        error: err,
      });
      if (err.kind === 'validation') {
        await reconcileRedisSessionDbFromServer(connectionId, { rescan: true });
      }
    }
  }

  // Tab-level execution & preview commands
  async function executePgQueryTab(tabId, sql, nextSourceMeta) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'pg-query' || tab.busy) return;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return;
    }

    updateWorkTab(tabId, { busy: 'execute', error: null, result: null, sourceMeta: nextSourceMeta });
    const start = performance.now();
    try {
      const data = await invokeTauri('execute', { connectionId, sql });
      const latestTab = getWorkTab(tabId);
      if (!latestTab || latestTab.connectionId !== connectionId) return;
      updateWorkTab(tabId, {
        busy: '',
        elapsed: Math.round(performance.now() - start),
        result: data,
      });
    } catch (e) {
      const err = normalizeError(e, 'execute', 'postgres', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          error: err,
          ...(err.disconnected ? { result: null } : {}),
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      }
    }
  }

  function buildPgLoadTableArgs(connectionId, tab, overrides = null) {
    const rawLimit = Number(overrides?.limit ?? tab.limit ?? 100);
    const limit = Number.isFinite(rawLimit) ? Math.max(1, Math.min(5000, Math.floor(rawLimit))) : 100;
    const quickFilter =
      overrides && Object.prototype.hasOwnProperty.call(overrides, 'quickFilter')
        ? String(overrides.quickFilter ?? '')
        : String(tab.quickFilter ?? '');
    const filters =
      overrides && Object.prototype.hasOwnProperty.call(overrides, 'filters')
        ? overrides.filters || []
        : tab.filters || [];
    const sort =
      overrides && Object.prototype.hasOwnProperty.call(overrides, 'sort') ? overrides.sort || [] : tab.sort || [];

    const trimmedQuick = quickFilter.trim();
    const apiFilters = filters.map(f => ({
      column: f.column,
      operator: f.operator,
      ...(f.operator === 'is_null' || f.operator === 'is_not_null' ? {} : { value: f.value ?? '' }),
    }));
    const apiSort = sort.map(s => ({ column: s.column, direction: s.direction }));

    return {
      effectiveState: { limit, quickFilter, filters, sort },
      args: {
        connectionId,
        schema: tab.schema,
        name: tab.name,
        limit,
        ...(trimmedQuick ? { quickFilter: trimmedQuick } : {}),
        ...(apiFilters.length > 0 ? { filters: apiFilters } : {}),
        ...(apiSort.length > 0 ? { sort: apiSort } : {}),
      },
    };
  }

  async function runPgPreviewTab(tabId, overrides = null) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'pg-preview' || tab.busy || hasChanges(tab)) return;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return;
    }

    const { effectiveState, args } = buildPgLoadTableArgs(connectionId, tab, overrides);
    updateWorkTab(tabId, {
      ...effectiveState,
      busy: 'preview',
      dataError: null,
      error: null,
      saveMessage: null,
    });
    const start = performance.now();
    try {
      const data = await invokeTauri('pg_load_table_data', args);
      const latestTab = getWorkTab(tabId);
      if (!latestTab || latestTab.connectionId !== connectionId) return;
      updateWorkTab(tabId, {
        busy: '',
        limit: data.limit ?? effectiveState.limit,
        dataElapsed: Math.round(performance.now() - start),
        tableData: data,
        dataError: null,
        error: null,
        stagedUpdates: {},
        stagedDeletes: [],
        stagedInserts: [],
      });
    } catch (e) {
      const err = normalizeError(e, 'pg_load_table_data', 'postgres', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          dataError: err,
          error: err,
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      }
    }
  }

  async function loadPgDdlTab(tabId, force = false) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'pg-preview' || tab.busy) return;
    if (!force && tab.ddlData) return;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return;
    }

    updateWorkTab(tabId, { busy: 'ddl', ddlError: null });
    const start = performance.now();
    try {
      const data = await invokeTauri('pg_get_ddl', {
        connectionId,
        schema: tab.schema,
        name: tab.name,
      });
      const latestTab = getWorkTab(tabId);
      if (!latestTab || latestTab.connectionId !== connectionId) return;
      updateWorkTab(tabId, {
        busy: '',
        ddlElapsed: Math.round(performance.now() - start),
        ddlData: data,
        ddlError: null,
      });
    } catch (e) {
      const err = normalizeError(e, 'pg_get_ddl', 'postgres', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          ddlError: err,
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      }
    }
  }

  async function applyPgTableChangesTab(tabId, changesInput) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'pg-preview' || tab.busy) return false;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return false;
    }

    updateWorkTab(tabId, { busy: 'save', dataError: null, error: null, saveMessage: null });
    try {
      const applyResult = await invokeTauri('pg_apply_table_changes', {
        connectionId,
        input: changesInput,
      });
      const afterApplyTab = getWorkTab(tabId);
      if (!afterApplyTab || afterApplyTab.connectionId !== connectionId) return true;

      // Transaction committed; clear staged changes and reload fresh snapshot from PostgreSQL.
      updateWorkTab(tabId, {
        stagedUpdates: {},
        stagedDeletes: [],
        stagedInserts: [],
        saveMessage: applyResult,
        dataError: null,
        error: null,
      });

      const reloadStart = performance.now();
      try {
        const { args: reloadArgs } = buildPgLoadTableArgs(connectionId, afterApplyTab);
        const freshData = await invokeTauri('pg_load_table_data', reloadArgs);
        const latestTab = getWorkTab(tabId);
        if (!latestTab || latestTab.connectionId !== connectionId) return true;
        updateWorkTab(tabId, {
          busy: '',
          limit: freshData.limit ?? latestTab.limit,
          tableData: freshData,
          dataElapsed: Math.round(performance.now() - reloadStart),
        });
      } catch (reloadErr) {
        const err = normalizeError(reloadErr, 'pg_load_table_data', 'postgres', get(locale));
        const latestTab = getWorkTab(tabId);
        if (latestTab && latestTab.connectionId === connectionId) {
          updateWorkTab(tabId, {
            busy: '',
            dataError: err,
            error: err,
          });
        }
        if (err.disconnected && getSession(connectionId)) {
          updateSession(connectionId, { sessionLost: true });
        }
      }
      return true;
    } catch (e) {
      const err = normalizeError(e, 'pg_apply_table_changes', 'postgres', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          dataError: err,
          error: err,
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      }
      return false;
    }
  }

  function openOrFocusPgPreview(connectionId, rel) {
    const session = getSession(connectionId);
    if (
      !session ||
      session.engine !== 'postgres' ||
      session.sessionLost ||
      session.busy === 'switch_database' ||
      session.busy === 'disconnect'
    ) {
      return;
    }
    const existing = workTabs.find(
      tab =>
        tab.type === 'pg-preview' &&
        tab.connectionId === connectionId &&
        tab.database === session.info.database &&
        tab.schema === rel.schema &&
        tab.name === rel.name
    );
    if (existing) {
      activeWorkTabId = existing.id;
      const dirty = countPgDirtyChanges(
        existing.tableData,
        existing.stagedUpdates,
        existing.stagedDeletes,
        existing.stagedInserts
      );
      if (dirty === 0 && !existing.busy) {
        if (existing.viewMode === 'ddl') {
          loadPgDdlTab(existing.id, false);
        } else {
          runPgPreviewTab(existing.id);
        }
      }
      return;
    }
    const tab = createPgPreviewTab(connectionId, session.info.database, rel);
    workTabs = [...workTabs, tab];
    activeWorkTabId = tab.id;
    runPgPreviewTab(tab.id);
  }

  function navigateToRelatedTable(connectionId, targetSchema, targetTable, navFilters) {
    const session = getSession(connectionId);
    if (
      !session ||
      session.engine !== 'postgres' ||
      session.sessionLost ||
      session.busy === 'switch_database' ||
      session.busy === 'disconnect'
    ) {
      return;
    }
    const knownRel = (session.relations || []).find(r => r.schema === targetSchema && r.name === targetTable);
    const rel = knownRel || { schema: targetSchema, name: targetTable, kind: 'table' };
    const normalizedFilters = (navFilters || []).map((f, idx) => ({
      id: `fk-${Date.now()}-${idx}`,
      column: f.column,
      operator: f.operator || 'equals',
      value: f.value ?? '',
    }));

    const existingClean = workTabs.find(tab => {
      if (
        tab.type !== 'pg-preview' ||
        tab.connectionId !== connectionId ||
        tab.database !== session.info.database ||
        tab.schema !== rel.schema ||
        tab.name !== rel.name ||
        tab.busy
      ) {
        return false;
      }
      return countPgDirtyChanges(tab.tableData, tab.stagedUpdates, tab.stagedDeletes, tab.stagedInserts) === 0;
    });

    const focusColumn = normalizedFilters[0]?.column || null;
    const nextFocusNonce = Date.now();

    if (existingClean) {
      activeWorkTabId = existingClean.id;
      updateWorkTab(existingClean.id, {
        viewMode: 'data',
        focusColumn,
        focusNonce: nextFocusNonce,
      });
      runPgPreviewTab(existingClean.id, { quickFilter: '', filters: normalizedFilters, sort: [] });
      return;
    }

    const tab = createPgPreviewTab(connectionId, session.info.database, rel, {
      quickFilter: '',
      filters: normalizedFilters,
      sort: [],
      focusColumn,
      focusNonce: nextFocusNonce,
    });
    workTabs = [...workTabs, tab];
    activeWorkTabId = tab.id;
    runPgPreviewTab(tab.id, { quickFilter: '', filters: normalizedFilters, sort: [] });
  }

  async function executeRedisConsoleTab(tabId, command, nextSourceMeta, requestedExpectedDb = undefined) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'redis-console' || tab.busy) return;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return;
    }

    const expectedDb = requestedExpectedDb ?? session.info?.db;
    updateWorkTab(tabId, {
      busy: 'execute',
      error: null,
      commandResult: null,
      sourceMeta: nextSourceMeta,
    });
    const start = performance.now();
    try {
      const data = await redisExecute(connectionId, command, expectedDb);
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          elapsed: Math.round(performance.now() - start),
          commandResult: data,
        });
      }
      if (data && data.currentDb !== undefined && data.currentDb !== null) {
        await applyRedisSessionDbSync(connectionId, data.currentDb, {
          originConsoleTabId: tabId,
          rescan: true,
        });
      }
    } catch (e) {
      const err = normalizeError(e, 'redis_execute', 'redis', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          error: err,
          ...(err.disconnected ? { commandResult: null } : {}),
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      } else if (!err.disconnected && (scriptMayChangeRedisDb(command) || err.kind === 'validation')) {
        await reconcileRedisSessionDbFromServer(connectionId, {
          originConsoleTabId: tabId,
          rescan: true,
        });
      }
    }
  }

  async function runRedisKeyPreviewTab(tabId) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'redis-key' || tab.busy || hasChanges(tab)) return;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return;
    }
    const expectedDb = tab.db;
    if (expectedDb !== session.info?.db) {
      updateWorkTab(tabId, { error: makeStaleRedisDbError(expectedDb, session.info?.db) });
      return;
    }

    updateWorkTab(tabId, { busy: 'preview', error: null, saveMessage: null });
    const start = performance.now();
    try {
      const data = await redisGet(connectionId, tab.key, expectedDb);
      const latestTab = getWorkTab(tabId);
      const latestSession = getSession(connectionId);
      if (
        !latestTab ||
        latestTab.connectionId !== connectionId ||
        latestTab.db !== expectedDb ||
        !latestSession ||
        latestSession.info?.db !== expectedDb
      ) {
        if (latestTab && latestTab.connectionId === connectionId) {
          updateWorkTab(tabId, { busy: '' });
        }
        return;
      }
      updateWorkTab(tabId, {
        busy: '',
        elapsed: Math.round(performance.now() - start),
        keyPreview: data,
      });
    } catch (e) {
      const err = normalizeError(e, 'redis_get', 'redis', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          error: err,
          ...(err.disconnected ? { keyPreview: null } : {}),
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      } else if (!err.disconnected && err.kind === 'validation') {
        await reconcileRedisSessionDbFromServer(connectionId, { rescan: true });
      }
    }
  }

  async function mutateRedisKeyTab(tabId, input) {
    const tab = getWorkTab(tabId);
    if (!tab || tab.type !== 'redis-key' || tab.busy) return false;
    const connectionId = tab.connectionId;
    const session = getSession(connectionId);
    if (!session || session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') {
      return false;
    }
    const expectedDb = tab.db;
    if (expectedDb !== session.info?.db) {
      updateWorkTab(tabId, { error: makeStaleRedisDbError(expectedDb, session.info?.db) });
      return false;
    }

    updateWorkTab(tabId, { busy: 'mutate', error: null, saveMessage: null });
    const start = performance.now();
    try {
      const mutation = { ...input };
      delete mutation.editing;
      const data = await redisMutateKey(connectionId, mutation, expectedDb);
      const latestTab = getWorkTab(tabId);
      if (!latestTab || latestTab.connectionId !== connectionId) return true;
      updateWorkTab(tabId, {
        busy: '',
        elapsed: Math.round(performance.now() - start),
        keyPreview: data,
        error: null,
        redisDraft: remainingRedisDraft(latestTab, input, data),
        saveMessage: { op: input.op, at: Date.now() },
      });

      const latestSession = getSession(connectionId);
      if (
        latestSession &&
        latestSession.engine === 'redis' &&
        latestSession.info?.db === expectedDb &&
        Array.isArray(latestSession.keys)
      ) {
        const nextKeys = data.exists
          ? latestSession.keys.map(item =>
              item.key === data.key
                ? { ...item, keyType: data.keyType || item.keyType, ttlSeconds: data.ttlSeconds }
                : item
            )
          : latestSession.keys.filter(item => item.key !== data.key);
        updateSession(connectionId, { keys: nextKeys });
      }
      return true;
    } catch (e) {
      const err = normalizeError(e, 'redis_mutate_key', 'redis', get(locale));
      const latestTab = getWorkTab(tabId);
      if (latestTab && latestTab.connectionId === connectionId) {
        updateWorkTab(tabId, {
          busy: '',
          error: err,
        });
      }
      if (err.disconnected && getSession(connectionId)) {
        updateSession(connectionId, { sessionLost: true });
      } else if (!err.disconnected && err.kind === 'validation') {
        await reconcileRedisSessionDbFromServer(connectionId, { rescan: true });
      }
      return false;
    }
  }

  function openOrFocusRedisKey(connectionId, key) {
    const session = getSession(connectionId);
    if (
      !session ||
      session.engine !== 'redis' ||
      session.sessionLost ||
      session.busy === 'switch_database' ||
      session.busy === 'disconnect'
    ) {
      return;
    }
    const existing = workTabs.find(
      tab =>
        tab.type === 'redis-key' && tab.connectionId === connectionId && tab.db === session.info.db && tab.key === key
    );
    if (existing) {
      activeWorkTabId = existing.id;
      if (!hasChanges(existing)) runRedisKeyPreviewTab(existing.id);
      return;
    }
    const tab = createRedisKeyTab(connectionId, session.info.db, key);
    workTabs = [...workTabs, tab];
    activeWorkTabId = tab.id;
    runRedisKeyPreviewTab(tab.id);
  }
</script>

<svelte:window
  on:pointerdown={() => (restoreFocus = null)}
  on:dbgate:close-tab={closeActiveTab}
  on:dbgate:refresh={refreshActiveViewer}
  on:dbgate:quit-hint={showQuitHint}
  on:dbgate:confirm-quit={confirmQuit}
  on:dbgate:escape={dismissOverlay}
  on:dbgate:check-updates={openUpdateModalAndCheck}
  on:dbgate:update-progress={handleUpdateProgress}
/>

<div class="shell" data-testid="WorkbenchShell_root">
  {#if quitHint}
    <div use:showAboveDialog class="quit-hint" role="status" data-testid="WorkbenchShell_quitHint">
      {t(lang, 'shell.quitHint')}
    </div>
  {/if}
  <header class="top-bar" aria-label={t(lang, 'shell.topBarAria')} data-testid="WorkbenchShell_topBar">
    <div class="brand-group">
      <button
        class="explorer-toggle"
        aria-expanded={explorerOpen}
        aria-label={t(lang, 'ux.explorer')}
        title={t(lang, 'ux.explorer')}
        data-testid="WorkbenchShell_toggleExplorer"
        on:click={() => (explorerOpen = !explorerOpen)}
      >
        <svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" aria-hidden="true">
          <rect x="1" y="2" width="14" height="12" rx="2" /><path d="M6 2v12" />
        </svg>
      </button>
      <span class="shell-brand">
        <img src="./logo.png" alt="" width="23" height="23" draggable="false" />
        <span>DbGate<span class="brand-suffix">.rs</span></span>
      </span>
      {#if updateAvailableVersion}
        <button
          type="button"
          class="version-pill has-update"
          data-testid="WorkbenchShell_updateBtn"
          title={t(lang, 'update.availableTitle', { version: updateAvailableVersion })}
          on:click={openUpdateModalAndCheck}
        >
          ↑ {t(lang, 'update.availablePill', { version: updateAvailableVersion })}
        </button>
      {:else if appVersion}
        <button
          type="button"
          class="version-pill"
          data-testid="WorkbenchShell_versionBtn"
          title={t(lang, 'update.versionTitle', { version: appVersion })}
          on:click={openUpdateModalAndCheck}
        >
          v{appVersion}
        </button>
      {/if}
    </div>

    {#if sessions.length}
      <button
        type="button"
        class="find-object"
        data-testid="WorkbenchShell_findObject"
        aria-haspopup="dialog"
        aria-keyshortcuts="Control+P Meta+P"
        on:click={() => (finderOpen = true)}
      >
        <svg
          width="15"
          height="15"
          viewBox="0 0 20 20"
          stroke="currentColor"
          fill="none"
          stroke-width="1.7"
          aria-hidden="true"
        >
          <circle cx="8" cy="8" r="6" /><path d="m13 13 5 5" />
        </svg>
        {t(lang, 'ux.findObject')}
        <kbd>{finderShortcut}</kbd>
      </button>
    {/if}
    <div class="top-actions">
      <button
        type="button"
        class="add-conn"
        class:active={showConnectModal}
        data-testid="WorkbenchShell_addConnection"
        disabled={loadingLayout}
        on:click={openNewConnection}
      >
        {t(lang, 'shell.addConnection')}
      </button>

      <div
        class="font-controls"
        role="group"
        aria-label={t(lang, 'shell.fontControlsAria')}
        data-testid="WorkbenchShell_fontControls"
      >
        <button
          type="button"
          class="font-btn"
          data-testid="WorkbenchShell_fontDecrease"
          aria-label={t(lang, 'shell.fontDecreaseAria')}
          title={t(lang, 'shell.fontDecreaseTitle', { shortcut: isMac ? '⌘-' : 'Ctrl-' })}
          disabled={fontDelta <= MIN_FONT_DELTA}
          on:click={() => adjustFontDelta(-1)}
        >
          A-
        </button>
        <button
          type="button"
          class="font-btn font-reset"
          class:modified={fontDelta !== 0}
          data-testid="WorkbenchShell_fontReset"
          aria-label={t(lang, 'shell.fontResetAria', { size: dataFontSize })}
          title={fontResetTitle}
          on:click={resetFontDelta}
        >
          {dataFontSize}px
        </button>
        <button
          type="button"
          class="font-btn"
          data-testid="WorkbenchShell_fontIncrease"
          aria-label={t(lang, 'shell.fontIncreaseAria')}
          title={t(lang, 'shell.fontIncreaseTitle', { shortcut: isMac ? '⌘+' : 'Ctrl+' })}
          disabled={fontDelta >= MAX_FONT_DELTA}
          on:click={() => adjustFontDelta(1)}
        >
          A+
        </button>
      </div>

      <button
        type="button"
        class="lang-toggle"
        data-testid="WorkbenchShell_langToggle"
        data-locale={lang}
        aria-label={t(lang, 'app.langToggleAria')}
        title={t(lang, 'app.langToggleAria')}
        on:click={toggleLocale}
      >
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" aria-hidden="true">
          <circle cx="8" cy="8" r="6.5" /><ellipse cx="8" cy="8" rx="3" ry="6.5" /><path d="M2 8h12" />
        </svg>
        {lang === 'ko' ? 'EN' : '한국어'}
      </button>
    </div>
  </header>

  <div class="shell-body">
    <div class="explorer-wrap" class:collapsed={!explorerOpen} style:width={explorerWidth + 'px'}>
      <ConnectionTree
        {sessions}
        {savedFolders}
        {savedProfiles}
        {savedProfilesError}
        {layoutBusy}
        {connectingProfileIds}
        {deletingProfileIds}
        {savedProfileErrors}
        {activeTabKey}
        {busyConnectionIds}
        onAddConnection={openNewConnection}
        onUpdateSession={updateSession}
        onNewPgQuery={id => openNewPgQueryTab(id)}
        onOpenPgPreview={openOrFocusPgPreview}
        onNewRedisConsole={id => openNewRedisConsoleTab(id)}
        onOpenRedisKey={openOrFocusRedisKey}
        onRefreshPg={refreshPg}
        onScanRedis={scanRedis}
        onSwitchDatabase={switchDatabase}
        onDisconnect={disconnectSession}
        onReconnect={id => reconnectSession(id)}
        onEditActive={id => editActiveSession(id)}
        onConnectSaved={connectSavedProfile}
        onEditSaved={profile => editSavedProfile(profile)}
        onDeleteSaved={requestDeleteSavedProfile}
        onCreateFolder={createFolder}
        onRenameFolder={renameFolder}
        onToggleFolderCollapsed={toggleFolderCollapsed}
        onDeleteFolder={deleteFolder}
        onReorderFolders={reorderFolders}
        onMoveEntry={moveOrReorderEntry}
        onDismissSavedError={clearSavedProfileError}
        onDismissProfilesError={() => (savedProfilesError = null)}
      />

      <button
        type="button"
        class="splitter"
        aria-label={t(lang, 'ux.resize')}
        data-testid="WorkbenchShell_splitter"
        on:dblclick={() => setExplorerWidth(DEFAULT_EXPLORER_WIDTH, true)}
        on:pointerdown={e => e.currentTarget.setPointerCapture(e.pointerId)}
        on:pointermove={e => {
          if (e.currentTarget.hasPointerCapture(e.pointerId)) resizeExplorer(e);
        }}
        on:pointerup={() => finishResizeExplorer()}
        on:lostpointercapture={() => finishResizeExplorer()}
        on:keydown={e => {
          if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') {
            e.preventDefault();
            setExplorerWidth(explorerWidth + (e.key === 'ArrowLeft' ? -16 : 16), true);
          }
        }}
      ></button>
    </div>
    <main class="workspace-main" bind:this={inlineWorkspaceEl}>
      {#if loadingLayout}
        <div class="empty-workspace" role="status">{t(lang, 'shell.loadingConnections')}</div>
      {:else if !sessions.length && savedProfiles.length}
        <SavedConnections
          {savedProfiles}
          {recentProfileIds}
          {connectingProfileIds}
          {deletingProfileIds}
          {savedProfileErrors}
          onConnect={connectSavedProfile}
        />
      {:else if sessions.length === 0}
        <ConnectForm
          initialDraft={connectDraft}
          folders={savedFolders}
          canCancel={Boolean(connectDraft)}
          modalMode={false}
          on:connected={handleConnected}
          on:saved={handleSaveOnlyComplete}
          on:profileSaved={handleProfileSaved}
          on:cancel={() => (connectDraft = null)}
        />
      {:else}
        {#if activeGroup}
          <nav
            class="work-tab-bar"
            class:multiple={tabGroups.length > 1}
            aria-label={t(lang, 'shell.workTabsAria')}
            data-testid="WorkbenchShell_workTabBar"
          >
            <div
              class="db-groups"
              role="group"
              aria-label={t(lang, 'shell.tabGroups')}
              bind:this={groupStrip}
              use:observeStrip
            >
              {#each tabGroups as group (group.owner.id)}
                {@const owner = group.owner}
                {@const selected = owner.id === activeGroup.owner.id}
                {@const label = connectionName(owner) + ' / ' + databaseLabel(owner)}
                {@const dirty = group.tabs.some(hasChanges)}
                <button
                  type="button"
                  class="db-group"
                  class:production={owner.production}
                  style:--connection-color={connectionColor(owner)}
                  aria-pressed={selected}
                  data-active={selected}
                  data-testid="WorkbenchShell_tabGroup"
                  data-connection-id={owner.id}
                  title={label + ' @ ' + owner.info.host + ':' + owner.info.port}
                  disabled={tabGroups.length === 1}
                  on:click={() => selectGroup(owner.id)}
                >
                  <EngineIcon engine={owner.engine} />
                  {#if owner.production}<span class="prod">⚠ {t(lang, 'ux.production')}</span>{/if}
                  {#if owner.info.sshTunnel}<span class="ssh-mini">SSH</span>{/if}
                  <span class="alias">{connectionName(owner)}</span>
                  <span class="db-name">{databaseLabel(owner)}</span>
                  <span class="tab-count" data-testid="WorkbenchShell_groupCount">{group.tabs.length}</span>
                  {#if !selected && dirty}
                    <span
                      class="dirty"
                      title={t(lang, 'ux.dirty')}
                      aria-label={t(lang, 'ux.dirty')}
                      data-testid="WorkbenchShell_groupDirty">●</span
                    >
                  {/if}
                  {#if owner.sessionLost}
                    <span class="status-dot lost" title={t(lang, 'shell.statusLost')}></span>
                  {:else if !selected && busyConnectionIds.has(owner.id)}
                    <span class="status-dot busy" title={t(lang, 'shell.statusBusy')}></span>
                  {/if}
                </button>
              {/each}
            </div>
            <div
              class="work-tabs-scroll"
              use:observeStrip
              bind:this={tabStrip}
              role="tablist"
              aria-label={t(lang, 'shell.workTabsAria')}
            >
              {#each activeGroup.tabs as tab (tab.id)}
                {@const owner = activeGroup.owner}
                {@const isActive = activeWorkTabId === tab.id}
                {@const title = workTabTitle(tab, owner, lang)}
                {@const tabBusy = Boolean(tab.busy) || owner.busy === 'switch_database' || owner.busy === 'disconnect'}
                <div
                  class="work-tab"
                  class:active={isActive}
                  class:lost={owner.sessionLost}
                  style:--connection-color={connectionColor(owner)}
                  data-testid="WorkbenchShell_workTab"
                  data-tab-id={tab.id}
                  data-tab-type={tab.type}
                  data-connection-id={tab.connectionId}
                  data-engine={owner.engine}
                  data-active={isActive ? 'true' : 'false'}
                  data-session-lost={owner.sessionLost ? 'true' : 'false'}
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={isActive}
                    class="work-tab-select"
                    title={workTabTooltip(tab, owner, lang)}
                    on:click={() => selectWorkTab(tab.id)}
                  >
                    {#if tab.type === 'pg-preview'}
                      <span class="kind-mini" class:view={tab.kind === 'view' || tab.kind === 'materialized_view'}>
                        {pgKindShort(tab.kind)}
                      </span>
                    {:else if tab.type === 'redis-key'}
                      <span class="kind-mini key">{t(lang, 'shell.tabKeyBadge')}</span>
                    {/if}
                    <span class="work-tab-label">{tabLabel(tab, lang)}</span>
                    {#if hasChanges(tab)}
                      <span
                        class="dirty"
                        title={t(lang, 'ux.dirty')}
                        data-testid="WorkbenchShell_dirty"
                        aria-label={t(lang, 'ux.dirty')}>●</span
                      >
                    {/if}
                    {#if tabBusy}
                      <span class="status-dot busy" title={t(lang, 'shell.statusBusy')}></span>
                    {:else if owner.sessionLost}
                      <span class="status-dot lost" title={t(lang, 'shell.statusLost')}></span>
                    {/if}
                  </button>
                  <button
                    type="button"
                    class="work-tab-close"
                    data-testid="WorkbenchShell_workTabClose"
                    aria-label={t(lang, 'shell.closeWorkTabLabel', { title })}
                    title={t(lang, 'shell.closeWorkTab') + (isMac ? ' (⌘ W)' : ' (Ctrl W)')}
                    disabled={Boolean(tab.busy)}
                    on:click={() => closeWorkTab(tab.id)}
                  >
                    ×
                  </button>
                </div>
              {/each}
            </div>
          </nav>
        {/if}

        <div class="work-pane">
          {#if activeWorkTab && activeOwnerSession}
            {#key `${activeWorkTab.id}:${activeWorkTab.connectionId}`}
              {#if activeWorkTab.type === 'pg-query' || activeWorkTab.type === 'pg-preview'}
                {#if PgWorkbenchComp}
                  <svelte:component
                    this={PgWorkbenchComp}
                    session={activeOwnerSession}
                    tab={activeWorkTab}
                    {editorFontSize}
                    {ddlFontSize}
                    {dataFontSize}
                    modalOpen={showConnectModal ||
                      finderOpen ||
                      updateModalOpen ||
                      Boolean(guard) ||
                      Boolean(pendingDeleteProfile)}
                    connectionBusy={Boolean(activeOwnerSession.busy) || busyConnectionIds.has(activeOwnerSession.id)}
                    onUpdateTab={updateWorkTab}
                    onUpdateTabSilent={updateWorkTabSilent}
                    onExecuteQuery={executePgQueryTab}
                    onRefreshPreview={runPgPreviewTab}
                    onQueryTableData={runPgPreviewTab}
                    onLoadDdl={loadPgDdlTab}
                    onApplyTableChanges={applyPgTableChangesTab}
                    onNavigateRelation={navigateToRelatedTable}
                    onOpenPreviewInSqlTab={openPgPreviewInSqlTab}
                    onOpenDdlInSqlTab={openPgDdlInSqlTab}
                    onReconnect={reconnectSession}
                    onEditorOverlayChange={open => (editorOverlayOpen = Boolean(open))}
                  />
                {/if}
              {:else if RedisWorkbenchComp}
                <svelte:component
                  this={RedisWorkbenchComp}
                  session={activeOwnerSession}
                  tab={activeWorkTab}
                  {editorFontSize}
                  {dataFontSize}
                  modalOpen={showConnectModal ||
                    finderOpen ||
                    updateModalOpen ||
                    Boolean(guard) ||
                    Boolean(pendingDeleteProfile)}
                  connectionBusy={Boolean(activeOwnerSession.busy) || busyConnectionIds.has(activeOwnerSession.id)}
                  onUpdateTab={updateWorkTab}
                  onUpdateTabSilent={updateWorkTabSilent}
                  onExecuteCommand={executeRedisConsoleTab}
                  onRefreshKeyPreview={runRedisKeyPreviewTab}
                  onMutateKey={mutateRedisKeyTab}
                  onReconnect={reconnectSession}
                />
              {/if}
            {/key}
          {:else}
            <div class="empty-workspace" data-testid="WorkbenchShell_emptyWorkspace">
              <h2>{t(lang, 'shell.emptyWorkspaceTitle')}</h2>
              <p>{t(lang, 'shell.emptyWorkspaceBody')}</p>
              <div class="empty-actions">
                {#each sessions as session (session.id)}
                  {#if session.engine === 'postgres'}
                    <button
                      type="button"
                      class="quick-open"
                      disabled={session.busy === 'disconnect'}
                      on:click={() => openNewPgQueryTab(session.id)}
                    >
                      {t(lang, 'shell.openSqlFor', { target: `${session.info.database} @ ${session.info.host}` })}
                    </button>
                  {:else}
                    <button
                      type="button"
                      class="quick-open redis"
                      disabled={session.busy === 'disconnect'}
                      on:click={() => openNewRedisConsoleTab(session.id)}
                    >
                      {t(lang, 'shell.openConsoleFor', { target: `db${session.info.db} @ ${session.info.host}` })}
                    </button>
                  {/if}
                {/each}
              </div>
            </div>
          {/if}
        </div>
      {/if}
    </main>
  </div>

  {#if finderOpen && sessions.length}
    <dialog
      use:showDialog
      class="finder-dialog"
      aria-label={t(lang, 'ux.findObject')}
      on:cancel|preventDefault={() => (finderOpen = false)}
      on:pointerdown={e => {
        if (e.target === e.currentTarget) finderOpen = false;
      }}
    >
      <ObjectFinder
        {sessions}
        activeConnectionId={activeWorkTab?.connectionId}
        onChoose={chooseObject}
        onClose={() => (finderOpen = false)}
      />
    </dialog>
  {/if}

  {#if switcherOpen && switcherTabs.length > 0}
    <div
      class="tab-switcher-overlay"
      role="dialog"
      aria-modal="false"
      aria-label={t(lang, 'shell.tabSwitcherAria')}
      data-testid="WorkbenchShell_tabSwitcher"
    >
      <div class="tab-switcher-card">
        <div class="tab-switcher-list">
          {#each switcherTabs as sTab, idx (sTab.id)}
            {@const owner = sessionMap.get(sTab.connectionId)}
            {#if owner}
              {@const title = workTabTitle(sTab, owner, lang)}
              <button
                type="button"
                class="tab-switcher-item"
                class:selected={idx === switcherIndex}
                data-testid="WorkbenchShell_tabSwitcherItem"
                data-tab-id={sTab.id}
                data-selected={idx === switcherIndex ? 'true' : 'false'}
                on:click={() => commitSwitcherIndex(idx)}
              >
                <EngineIcon engine={owner.engine} />
                {#if sTab.type === 'pg-preview'}
                  <span class="kind-mini" class:view={sTab.kind === 'view' || sTab.kind === 'materialized_view'}>
                    {pgKindShort(sTab.kind)}
                  </span>
                {:else if sTab.type === 'redis-key'}
                  <span class="kind-mini key">{t(lang, 'shell.tabKeyBadge')}</span>
                {/if}
                {#if owner.production}<span class="prod">⚠ {t(lang, 'ux.production')}</span>{/if}
                <span class="tab-switcher-title">{title}</span>
                <span class="tab-switcher-target">
                  {owner.info.host}:{owner.info.port}
                </span>
              </button>
            {/if}
          {/each}
        </div>
        <div class="tab-switcher-hint">{t(lang, 'shell.tabSwitcherHint')}</div>
      </div>
    </div>
  {/if}

  {#if showConnectModal}
    <dialog
      class="modal-overlay"
      use:showDialog
      on:cancel|preventDefault={closeConnectModal}
      aria-label={t(lang, 'shell.addConnection')}
      data-testid="WorkbenchShell_connectModalBackdrop"
    >
      <button
        type="button"
        class="modal-scrim"
        tabindex="-1"
        aria-label={t(lang, 'shell.closeModalAria')}
        disabled={connectModalLocked}
        on:click={closeConnectModal}
      ></button>
      <div class="modal-dialog" data-testid="WorkbenchShell_connectModal">
        <ConnectForm
          initialDraft={connectDraft}
          folders={savedFolders}
          canCancel={true}
          modalMode={true}
          on:connected={handleConnected}
          on:saved={handleSaveOnlyComplete}
          on:profileSaved={handleProfileSaved}
          on:cancel={closeConnectModal}
          on:busyChange={e => (connectModalLocked = Boolean(e.detail))}
        />
      </div>
    </dialog>
  {/if}

  {#if pendingDeleteProfile}
    {@const delProfile = pendingDeleteProfile.profile}
    {@const delHasKeychain = profileHasKeychainSecrets(delProfile)}
    {@const delDisplayName = (delProfile.name || '').trim() || `${delProfile.host}:${delProfile.port}`}
    <dialog
      class="modal-overlay"
      use:showDialog
      aria-labelledby="confirm-delete-title"
      on:cancel|preventDefault={cancelDeleteSavedProfile}
    >
      <button
        type="button"
        class="modal-scrim"
        tabindex="-1"
        data-testid="WorkbenchShell_confirmDeleteBackdrop"
        aria-label={t(lang, 'connect.cancel')}
        disabled={pendingDeleteDeleting}
        on:click={cancelDeleteSavedProfile}
      ></button>
      <div
        class="guard confirm-delete-card"
        role="dialog"
        aria-modal="true"
        aria-labelledby="confirm-delete-title"
        data-testid="WorkbenchShell_confirmDeleteModal"
      >
        <h2 id="confirm-delete-title">{t(lang, 'shell.confirmDeleteTitle')}</h2>
        <div class="confirm-delete-target" class:production={pendingDeleteProfile.production}>
          <div class="confirm-delete-row">
            <EngineIcon engine={delProfile.engine} />
            <span class="confirm-delete-engine" class:redis={delProfile.engine === 'redis'}>
              {delProfile.engine === 'postgres' ? 'PG' : 'Redis'}
            </span>
            <strong class="confirm-delete-name">{delDisplayName}</strong>
            {#if pendingDeleteProfile.production}
              <span class="confirm-delete-prod" data-testid="WorkbenchShell_confirmDeleteProd">
                ⚠ {t(lang, 'ux.production')}
              </span>
            {/if}
          </div>
          <span class="confirm-delete-host">
            {delProfile.host}:{delProfile.port}{#if delProfile.engine === 'postgres' && delProfile.database}/{delProfile.database}{:else if delProfile.engine === 'redis' && delProfile.db !== undefined && delProfile.db !== null}/db{delProfile.db}{/if}
          </span>
        </div>
        <p class="confirm-delete-desc" data-testid="WorkbenchShell_confirmDeleteDesc">
          {t(lang, delHasKeychain ? 'shell.confirmDeleteWithKeychain' : 'shell.confirmDeleteProfileOnly')}
        </p>
        <div class="guard-actions confirm-delete-actions">
          <button
            type="button"
            data-testid="WorkbenchShell_confirmDeleteCancel"
            disabled={pendingDeleteDeleting}
            on:click={cancelDeleteSavedProfile}
          >
            {t(lang, 'connect.cancel')}
          </button>
          <button
            type="button"
            class="confirm-delete-btn"
            data-testid="WorkbenchShell_confirmDeleteConfirm"
            disabled={pendingDeleteDeleting}
            on:click={confirmDeleteSavedProfile}
          >
            {pendingDeleteDeleting ? t(lang, 'tree.savedDeleting') : t(lang, 'tree.savedDelete')}
          </button>
        </div>
      </div>
    </dialog>
  {/if}

  {#if updateModalOpen}
    <dialog
      class="modal-overlay"
      use:showDialog
      aria-labelledby="update-modal-title"
      on:cancel|preventDefault={closeUpdateModal}
    >
      <button
        type="button"
        class="modal-scrim"
        tabindex="-1"
        aria-label={t(lang, 'update.close')}
        disabled={updateLocked}
        on:click={closeUpdateModal}
      ></button>
      <UpdateModal
        {lang}
        {appVersion}
        status={updateStatus}
        {updateInfo}
        progress={updateProgress}
        error={updateError}
        onCheck={() => checkForUpdates({ silent: false })}
        onInstall={installUpdate}
        onClose={closeUpdateModal}
      />
    </dialog>
  {/if}

  {#if guard}
    <dialog
      use:showDialog
      class="guard"
      aria-labelledby="changes-title"
      data-testid="WorkbenchShell_changes"
      on:cancel|preventDefault={() => choose('cancel')}
    >
      <h2 id="changes-title">{t(lang, 'ux.dirty')}</h2>
      <p>{t(lang, 'ux.guard', { target: workTabTooltip(guard.tab, guard.owner, lang) })}</p>
      {#if !guard.canSave}
        <p>{t(lang, guard.owner.sessionLost ? 'ux.noSave' : 'ux.guardReview')}</p>
      {/if}
      <div class="guard-actions">
        <button
          data-testid="WorkbenchShell_discardChanges"
          disabled={guard.saving}
          class="danger"
          on:click={() => choose('discard')}>{t(lang, 'ux.discard')}</button
        >
        <button data-testid="WorkbenchShell_cancelChanges" disabled={guard.saving} on:click={() => choose('cancel')}
          >{t(lang, 'connect.cancel')}</button
        >
        <button
          data-testid="WorkbenchShell_saveChanges"
          disabled={guard.saving}
          class="save"
          on:click={() => choose(guard.canSave ? 'save' : 'review')}
        >
          {t(lang, guard.saving ? 'pg.savingChanges' : guard.canSave ? 'ux.save' : 'ux.review')}
        </button>
      </div>
    </dialog>
  {/if}
</div>

<style>
  :global(body) {
    --canvas: #14181d;
    --panel: #191e25;
    --toolbar: #1c222a;
    --field: #11151a;
    --line: #2c343f;
    --control-line: #384350;
    --control: #252d37;
    --muted: #a3afbe;
    --text: #e7edf4;
    --accent-blue: #69b4ff;
    --focus: #78bbff;
    --radius: 5px;
    --small: 11.5px;
    --ui: 12.5px;
    --gap: 8px;
    color-scheme: dark;
    margin: 0;
    background: var(--canvas);
    color: var(--text);
    font:
      14px system-ui,
      -apple-system,
      sans-serif;
  }
  :global(*) {
    box-sizing: border-box;
  }
  :global(button:focus-visible),
  :global(summary:focus-visible),
  :global([role='tab']:focus-visible) {
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
  .shell {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100vh;
    width: 100vw;
    overflow: hidden;
  }
  .quit-hint {
    position: fixed;
    z-index: 1000;
    inset: auto auto 32px 50%;
    margin: 0;
    transform: translateX(-50%);
    padding: 12px 18px;
    border: 1px solid #465362;
    border-radius: 10px;
    background: #242c36;
    color: #f4f7fa;
    box-shadow: 0 6px 24px #0005;
    white-space: nowrap;
    pointer-events: none;
  }
  .top-bar {
    flex: none;
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto minmax(0, 1fr);
    align-items: center;
    gap: var(--gap);
    height: 40px;
    padding: 0 10px;
    background: #11151a;
    border-bottom: 1px solid var(--line);
  }
  .brand-group,
  .top-actions {
    display: flex;
    align-items: center;
    gap: var(--gap);
  }
  .top-actions {
    grid-column: 3;
    justify-self: end;
  }
  .shell-brand {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    font-size: 13px;
    font-weight: 650;
    letter-spacing: -0.25px;
  }
  .brand-suffix {
    color: #ff8647;
  }
  .version-pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 22px;
    padding: 0 7px;
    border: 1px solid var(--line);
    border-radius: 999px;
    background: var(--panel);
    color: var(--muted);
    font:
      11px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    cursor: pointer;
    white-space: nowrap;
  }
  .version-pill:hover {
    border-color: #526378;
    background: var(--control);
    color: var(--text);
  }
  .version-pill.has-update {
    border-color: #4678b0;
    background: #1a3049;
    color: #a4d4ff;
    font-family: inherit;
    font-size: 11.5px;
    font-weight: 600;
  }
  .version-pill.has-update:hover {
    background: #234062;
    color: #ffffff;
  }
  .add-conn,
  .lang-toggle,
  .explorer-toggle {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    height: 27px;
    padding: 0 7px;
    border: none;
    border-radius: var(--radius);
    background: transparent;
    color: var(--muted);
    font: inherit;
    font-size: var(--small);
    font-weight: 550;
    cursor: pointer;
    white-space: nowrap;
  }
  .explorer-toggle {
    width: 28px;
    color: var(--text);
    padding: 0;
  }
  .add-conn {
    color: #a8d3ff;
    font-size: var(--ui);
  }
  .add-conn:hover,
  .add-conn.active,
  .lang-toggle:hover,
  .explorer-toggle:hover {
    background: var(--control);
    color: var(--text);
  }
  .font-controls {
    display: inline-flex;
    align-items: stretch;
    height: 27px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--canvas);
    overflow: hidden;
    flex: none;
  }
  .font-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: 100%;
    padding: 0 6px;
    border: none;
    border-radius: 0;
    background: transparent;
    color: var(--muted);
    font: inherit;
    font-size: var(--small);
    font-weight: 550;
    cursor: pointer;
    white-space: nowrap;
    line-height: 1;
  }
  .font-btn + .font-btn {
    border-left: 1px solid var(--line);
  }
  .font-btn:enabled:hover {
    background: var(--control);
    color: var(--text);
  }
  .font-btn:disabled {
    opacity: 0.38;
    cursor: default;
  }
  .font-reset {
    min-width: 38px;
    padding: 0 6px;
    font-variant-numeric: tabular-nums;
    color: var(--text);
  }
  .font-reset.modified {
    color: var(--accent-blue);
    background: rgba(105, 180, 255, 0.08);
  }
  .font-reset.modified:enabled:hover {
    background: rgba(105, 180, 255, 0.16);
    color: #a8d3ff;
  }
  @media (max-width: 540px) {
    .shell-brand,
    .find-object kbd,
    .lang-toggle svg {
      display: none;
    }
    .top-actions {
      gap: 4px;
    }
  }
  .shell-body {
    flex: 1;
    min-height: 0;
    display: flex;
    overflow: hidden;
  }
  .workspace-main {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--canvas);
  }
  .work-tab-bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--gap);
    padding: 0 8px;
    background: var(--canvas);
    border-bottom: 1px solid var(--line);
    min-width: 0;
  }
  .work-tab-bar.multiple {
    flex-direction: column;
    align-items: stretch;
    gap: 0;
  }
  .db-groups {
    display: flex;
    gap: 4px;
    max-width: min(52%, 300px);
    min-width: 0;
    border-right: 1px solid #323b46;
    padding-right: 8px;
  }
  .multiple .db-groups {
    max-width: none;
    overflow-x: auto;
    scrollbar-width: thin;
    border: none;
    border-bottom: 1px solid var(--line);
    padding: 0;
  }
  .db-group {
    display: flex;
    align-items: center;
    min-width: 0;
    gap: 6px;
    border: 0;
    padding: 3px 0;
    background: transparent;
    font: inherit;
    font-size: 12px;
    white-space: nowrap;
    color: #e0e8ef;
  }
  .multiple .db-group {
    flex: none;
    max-width: min(100%, 330px);
    padding: 6px 10px;
    cursor: pointer;
  }
  .multiple .db-group:hover {
    background: #1c242d;
  }
  .multiple .db-group[aria-pressed='true'] {
    background: #212a35;
    box-shadow: inset 0 2px var(--connection-color);
  }
  .db-group:focus-visible {
    outline: 2px solid var(--focus);
    outline-offset: -2px;
  }
  .db-name {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-weight: 600;
  }
  .db-name::before {
    content: '/';
    margin-right: 6px;
    color: #798797;
  }
  .tab-count {
    flex: none;
    color: var(--muted);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
  }
  .work-tabs-scroll {
    flex: 1;
    min-height: 33px;
    display: flex;
    align-items: stretch;
    gap: 1px;
    min-width: 0;
    overflow-x: auto;
  }
  .work-tab {
    flex: none;
    display: flex;
    align-items: center;
    max-width: 300px;
    min-height: 33px;
    background: transparent;
  }
  .work-tab:hover {
    background: var(--panel);
  }
  .work-tab.active {
    background: var(--control);
    box-shadow: inset 0 -2px var(--connection-color);
  }
  .work-tab.lost {
    box-shadow: inset 0 -2px #cc9039;
  }
  .work-tab-select {
    display: flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
    padding: 6px 6px 6px 10px;
    border: none;
    background: transparent;
    color: #c5d0dc;
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }
  .work-tab.active .work-tab-select {
    color: #ffffff;
    font-weight: 600;
  }
  .ssh-mini {
    flex: none;
    font-size: 9px;
    font-weight: 700;
    padding: 1px 4px;
    border-radius: 4px;
    background: #1f2b48;
    color: #a9c7ff;
  }
  .kind-mini {
    flex: none;
    font-size: 9.5px;
    font-weight: 700;
    padding: 1px 4px;
    border-radius: 4px;
    background: #21344a;
    color: #8cc7ff;
  }
  .kind-mini.view {
    background: #36294a;
    color: #c8a2ff;
  }
  .kind-mini.key {
    background: #20392c;
    color: #8ae5c1;
  }
  .work-tab-label {
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .status-dot {
    flex: none;
    width: 6px;
    height: 6px;
    border-radius: 999px;
  }
  .status-dot.busy {
    background: var(--accent-blue);
  }
  .status-dot.lost {
    background: #f5b95b;
  }
  .work-tab-close {
    flex: none;
    border: none;
    background: transparent;
    color: #93a0ad;
    padding: 3px;
    margin-right: 5px;
    border-radius: var(--radius);
    font: inherit;
    font-size: 14px;
    line-height: 1;
    cursor: pointer;
  }
  .work-tab-close:enabled:hover {
    background: var(--control-line);
    color: #ffffff;
  }
  .work-tab-close:disabled {
    opacity: 0.4;
    cursor: default;
  }
  .work-pane {
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }
  .empty-workspace {
    height: 100%;
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    padding: 28px;
    text-align: center;
    background: radial-gradient(ellipse at center, #1b222c, #15181c 70%);
  }
  .empty-workspace h2 {
    margin: 0 0 8px;
    font-size: 18px;
    color: var(--text);
  }
  .empty-workspace p {
    margin: 0 0 18px;
    max-width: 460px;
    font-size: 13px;
    line-height: 1.55;
    color: #9ca9b6;
  }
  .empty-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: var(--gap);
    max-width: 640px;
  }
  .quick-open {
    padding: 7px 13px;
    border-radius: 7px;
    border: 1px solid #355880;
    background: #1e3148;
    color: #b4d9ff;
    font: inherit;
    font-size: var(--ui);
    font-weight: 600;
    cursor: pointer;
  }
  .quick-open.redis {
    border-color: #6d3d32;
    background: #3b211c;
    color: #ffb8a3;
  }
  .quick-open:enabled:hover {
    filter: brightness(1.16);
  }
  .quick-open:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .modal-overlay {
    margin: 0;
    width: 100%;
    height: 100%;
    max-width: none;
    max-height: none;
    background: transparent;
    color: inherit;
    border: none;
    position: fixed;
    inset: 0;
    z-index: 40;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 24px;
  }
  .modal-scrim {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    border: none;
    padding: 0;
    background: rgba(8, 11, 15, 0.78);
    cursor: pointer;
  }
  .modal-scrim:disabled {
    cursor: wait;
  }
  .modal-dialog {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 580px;
    max-height: calc(100vh - 48px);
    overflow-y: auto;
    border-radius: 14px;
    background: var(--toolbar);
    border: 1px solid #3e4854;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.65);
  }
  .tab-switcher-overlay {
    position: fixed;
    inset: 0;
    z-index: 50;
    display: flex;
    align-items: center;
    justify-content: center;
    pointer-events: none;
    background: rgba(8, 11, 15, 0.42);
  }
  .tab-switcher-card {
    pointer-events: auto;
    width: min(460px, calc(100vw - 48px));
    max-height: min(420px, calc(100vh - 80px));
    display: flex;
    flex-direction: column;
    border-radius: 12px;
    background: #1a2027;
    border: 1px solid #445364;
    box-shadow: 0 22px 54px rgba(0, 0, 0, 0.72);
    overflow: hidden;
  }
  .tab-switcher-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 8px;
    overflow-y: auto;
  }
  .tab-switcher-item {
    display: flex;
    align-items: center;
    gap: var(--gap);
    width: 100%;
    padding: 8px 10px;
    border: 1px solid transparent;
    border-radius: 7px;
    background: transparent;
    color: #cfd9e3;
    font: inherit;
    font-size: 13px;
    text-align: left;
    cursor: pointer;
  }
  .tab-switcher-item.selected {
    background: #24374d;
    border-color: var(--accent-blue);
    color: #ffffff;
    font-weight: 600;
  }
  .tab-switcher-title {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tab-switcher-target {
    flex: none;
    font-size: var(--small);
    color: #8b9aa8;
    max-width: 160px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tab-switcher-hint {
    padding: 6px 12px;
    font-size: 11px;
    color: #8d9ba9;
    background: #14191f;
    border-top: 1px solid #2b3440;
    text-align: center;
  }
  .guard {
    width: min(440px, 90vw);
    background: #1d232b;
    color: var(--text);
    border: 1px solid #434f60;
    border-radius: 10px;
    padding: 22px;
    overflow-wrap: anywhere;
  }
  .guard::backdrop {
    background: #080b10ba;
  }
  .guard h2 {
    font-size: 17px;
    margin: 0;
  }
  .guard p {
    line-height: 1.6;
    color: #bcc9d7;
  }
  .guard-actions {
    display: flex;
    gap: var(--gap);
    margin-top: 20px;
  }
  .guard button {
    color: #dce6f0;
    border: 1px solid #465365;
    background: var(--control);
    padding: 7px 12px;
    border-radius: var(--radius);
    cursor: pointer;
  }
  .guard .save {
    background: var(--accent-blue);
    color: #101820;
    font-weight: 600;
  }
  .guard .danger {
    color: #ffa9a9;
    margin-right: auto;
  }
  .guard button:disabled {
    opacity: 0.55;
    cursor: default;
  }
  .confirm-delete-card {
    position: relative;
    z-index: 1;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.65);
  }
  .confirm-delete-target {
    margin: 12px 0;
    padding: 10px 12px;
    border-radius: 8px;
    background: #14191f;
    border: 1px solid #303a47;
    display: flex;
    flex-direction: column;
    gap: 5px;
  }
  .confirm-delete-target.production {
    border-color: #7c3840;
    background: #221619;
  }
  .confirm-delete-row {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
    min-width: 0;
  }
  .confirm-delete-engine {
    flex: none;
    font-size: 10px;
    font-weight: 700;
    padding: 1px 6px;
    border-radius: 4px;
    background: #203752;
    color: #84c3ff;
  }
  .confirm-delete-engine.redis {
    background: #42221c;
    color: #ff9c82;
  }
  .confirm-delete-name {
    font-size: 13.5px;
    color: #f0f5fa;
    overflow-wrap: anywhere;
  }
  .confirm-delete-host {
    font:
      12px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    color: #96a5b5;
    overflow-wrap: anywhere;
  }
  .confirm-delete-prod {
    font-size: 11px;
    font-weight: 600;
    color: #ff9e9e;
    white-space: nowrap;
  }
  .confirm-delete-desc {
    margin: 0;
    font-size: 13px;
    line-height: 1.55;
    color: #c4d0dc;
  }
  .confirm-delete-actions {
    justify-content: flex-end;
  }
  .guard .confirm-delete-btn {
    background: #b42d3b;
    border-color: #d64554;
    color: #ffffff;
    font-weight: 650;
  }
  .guard .confirm-delete-btn:enabled:hover {
    filter: brightness(1.12);
  }
  .explorer-wrap {
    flex: none;
    position: relative;
    height: 100%;
    min-height: 0;
    min-width: 220px;
    max-width: min(640px, calc(100vw - 360px));
  }
  .collapsed {
    display: none;
  }
  .splitter {
    padding: 0;
    border: none;
    background: transparent;
    position: absolute;
    top: 0;
    bottom: 0;
    right: -2px;
    width: 5px;
    z-index: 2;
    cursor: col-resize;
    touch-action: none;
  }
  .splitter:hover,
  .splitter:focus-visible {
    background: #459fea;
  }
  .alias {
    max-width: 86px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--connection-color);
  }
  .prod,
  .dirty {
    flex: none;
    color: #ffcc73;
  }
  .production .prod {
    color: #ff9999;
    font-size: 11px;
  }
  .work-tab-close {
    flex: none;
  }
  .work-tab-label {
    min-width: 30px;
  }
  .work-tabs-scroll {
    scrollbar-width: thin;
  }
  .find-object {
    width: min(38vw, 430px);
    display: flex;
    align-items: center;
    gap: var(--gap);
    padding: 5px 8px;
    background: var(--panel);
    color: var(--muted);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }
  .find-object:hover {
    border-color: #6197c9;
    color: white;
  }
  .find-object kbd {
    margin-left: auto;
    font: inherit;
    color: #98a9bb;
  }
  .finder-dialog {
    margin: 10vh auto 0;
    width: min(640px, 90vw);
    padding: 0;
    color: #eef4fa;
    background: var(--panel);
    border: 1px solid #476483;
    border-radius: 10px;
    box-shadow: 0 20px 60px #0008;
  }
  .finder-dialog::backdrop {
    background: #05090f91;
  }
</style>
