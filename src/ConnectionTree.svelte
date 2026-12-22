<script>
  import { onDestroy } from 'svelte';
  import SshBadge from './SshBadge.svelte';
  import EngineIcon, { engineName } from './EngineIcon.svelte';
  import { connectionColor, loadAppearance } from './connectionAppearance.js';
  import { locale, t } from './i18n.js';
  import {
    buildTreeGroups,
    ensurePgDatabases,
    ensureRedisDatabases,
    errorLabel,
    formatErrorCode,
    formatSslCertTag,
    formatSslModeBadge,
    formatTtl,
    formatTtlShort,
    sslCertSummaryTooltip,
    sslModeTitle,
    tlsStatusTooltip,
  } from './ipc.js';

  export let sessions = [];
  export let savedFolders = [];
  export let savedProfiles = [];
  export let savedProfilesError = null;
  export let layoutBusy = false;
  export let connectingProfileIds = new Set();
  export let deletingProfileIds = new Set();
  export let savedProfileErrors = {};
  export let activeTabKey = '';
  export let busyConnectionIds = new Set();
  export let onAddConnection;
  export let onUpdateSession;
  export let onNewPgQuery;
  export let onOpenPgPreview;
  export let onNewRedisConsole;
  export let onOpenRedisKey;
  export let onRefreshPg;
  export let onScanRedis;
  export let onSwitchDatabase;
  export let onDisconnect;
  export let onReconnect;
  export let onEditActive;
  export let onConnectSaved;
  export let onEditSaved;
  export let onDeleteSaved;
  export let onCreateFolder;
  export let onRenameFolder;
  export let onToggleFolderCollapsed;
  export let onDeleteFolder;
  export let onReorderFolders;
  export let onMoveEntry;
  export let onDismissSavedError;
  export let onDismissProfilesError;

  let search = '';
  let query = '';
  let searchDebounceTimer = null;
  let expandedActions = null;
  let patternDrafts = {};
  let expandedLimits = {};
  const TREE_ITEM_PAGE = 150;

  $: if (!sessions.length) {
    search = '';
    query = '';
  }
  $: totalLoadedObjects = sessions.reduce(
    (sum, s) => sum + (s.relations?.length || 0) + (s.keys?.length || 0),
    0
  );
  $: {
    const trimmed = search.trim().toLowerCase();
    if (searchDebounceTimer !== null) {
      clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
    if (!trimmed || totalLoadedObjects <= 250) {
      query = trimmed;
    } else {
      searchDebounceTimer = setTimeout(() => {
        searchDebounceTimer = null;
        query = trimmed;
      }, 80);
    }
  }
  $: activeOwnerId = activeTabKey ? activeTabKey.split('\0')[1] || '' : '';

  onDestroy(() => {
    if (searchDebounceTimer !== null) {
      clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
  });

  function showMoreItems(bucketKey, currentLimit) {
    expandedLimits = { ...expandedLimits, [bucketKey]: currentLimit + TREE_ITEM_PAGE };
  }

  function redisPatternValue(session) {
    return Object.prototype.hasOwnProperty.call(patternDrafts, session.id)
      ? patternDrafts[session.id]
      : session.pattern ?? '*';
  }

  function handleRedisPatternInput(session, value) {
    patternDrafts = { ...patternDrafts, [session.id]: value };
  }

  function commitRedisPatternDraft(session) {
    if (!Object.prototype.hasOwnProperty.call(patternDrafts, session.id)) return;
    const next = patternDrafts[session.id];
    if (next !== (session.pattern ?? '*')) {
      onUpdateSession(session.id, { pattern: next });
    }
  }

  function toggleActions(key) {
    expandedActions = expandedActions === key ? null : key;
  }

  let addingFolder = false;
  let newFolderName = '';
  let renamingFolderId = null;
  let renameFolderValue = '';

  // Drag-and-drop state
  let dragging = null;
  let dropTarget = null;
  let collapsedSchemas = {};

  $: lang = $locale;
  $: treeGroups = buildTreeGroups(sessions, savedProfiles, savedFolders);
  $: folderGroups = treeGroups.filter(g => g.kind === 'folder');
  $: hasAnyContent = sessions.length > 0 || (savedProfiles || []).length > 0 || (savedFolders || []).length > 0;
  $: isDraggingFolderEntry = Boolean(dragging?.type === 'entry' && dragging.folderId !== null);

  const isViewKind = kind => kind === 'view' || kind === 'materialized_view';

  const TYPE_BADGES = {
    string: 'STR',
    hash: 'HASH',
    list: 'LIST',
    set: 'SET',
    zset: 'ZSET',
    stream: 'STRM',
  };

  function pgKindBadge(kind) {
    if (kind === 'view') return 'V';
    if (kind === 'materialized_view') return 'MV';
    if (kind === 'foreign_table') return 'FT';
    return 'T';
  }

  function pgKindLabel(kind, currentLang) {
    if (kind === 'view') return t(currentLang, 'pg.kind.view');
    if (kind === 'materialized_view') return t(currentLang, 'pg.kind.materialized_view');
    if (kind === 'foreign_table') return t(currentLang, 'pg.kind.foreign_table');
    return t(currentLang, 'pg.kind.table');
  }

  function redisTypeBadge(keyType) {
    const normalized = String(keyType || '').toLowerCase();
    return TYPE_BADGES[normalized] || (normalized ? normalized.slice(0, 4).toUpperCase() : 'KEY');
  }

  function redisTypeClass(keyType) {
    const normalized = String(keyType || '').toLowerCase();
    if (normalized === 'string') return 't-string';
    if (normalized === 'hash') return 't-hash';
    if (normalized === 'list') return 't-list';
    if (normalized === 'set') return 't-set';
    if (normalized === 'zset') return 't-zset';
    return 't-other';
  }

  function hostPortLabel(session) {
    return `${session.info.host}:${session.info.port}`;
  }

  function profileHostPort(profile) {
    return `${profile.host}:${profile.port}`;
  }

  function profileDisplayName(profile) {
    return (profile.name || '').trim() || profileHostPort(profile);
  }

  function profileFullTooltip(profile) {
    if (profile.engine === 'postgres') {
      const userPrefix = profile.user ? `${profile.user}@` : '';
      const dbSuffix = profile.database ? `/${profile.database}` : '';
      return `${userPrefix}${profile.host}:${profile.port}${dbSuffix}`;
    }
    const userPrefix = profile.username ? `${profile.username}@` : '';
    const dbSuffix = profile.db !== undefined && profile.db !== null ? `/db${profile.db}` : '';
    return `${userPrefix}${profile.host}:${profile.port}${dbSuffix}`;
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

  function sessionDisplayName(session) {
    return (session.profileName || '').trim() || hostPortLabel(session);
  }

  function dbShortLabel(session) {
    return session.engine === 'postgres' ? session.info.database : `db${session.info.db}`;
  }

  function fullTargetTooltip(session) {
    if (session.engine === 'postgres') {
      return `${session.info.user}@${session.info.host}:${session.info.port}/${session.info.database}`;
    }
    const prefix = session.info.username ? `${session.info.username}@` : '';
    return `${prefix}${session.info.host}:${session.info.port}/db${session.info.db}`;
  }

  const pgRelationsCache = new WeakMap();
  const redisKeysCache = new WeakMap();

  function getPgTreeSnapshot(session, q) {
    const relations = session.relations || [];
    const kindFilter = session.kindFilter || 'all';
    let entry = pgRelationsCache.get(relations);
    if (!entry) {
      let tableCount = 0;
      let viewCount = 0;
      const prepared = new Array(relations.length);
      for (let i = 0; i < relations.length; i += 1) {
        const r = relations[i];
        if (isViewKind(r.kind)) viewCount += 1;
        else tableCount += 1;
        prepared[i] = { rel: r, searchKey: `${r.schema}.${r.name}`.toLowerCase() };
      }
      entry = { tableCount, viewCount, prepared, lastKey: null, lastGroups: null };
      pgRelationsCache.set(relations, entry);
    }
    const cacheKey = `${kindFilter}\0${q}`;
    if (entry.lastKey === cacheKey) {
      return { tableCount: entry.tableCount, viewCount: entry.viewCount, schemaGroups: entry.lastGroups };
    }
    const groups = [];
    const bySchema = new Map();
    const prep = entry.prepared;
    for (let i = 0; i < prep.length; i += 1) {
      const { rel, searchKey } = prep[i];
      if (kindFilter === 'tables' && isViewKind(rel.kind)) continue;
      if (kindFilter === 'views' && !isViewKind(rel.kind)) continue;
      if (q && !searchKey.includes(q)) continue;
      const schemaName = rel.schema || 'public';
      let bucket = bySchema.get(schemaName);
      if (!bucket) {
        bucket = { schema: schemaName, items: [] };
        bySchema.set(schemaName, bucket);
        groups.push(bucket);
      }
      bucket.items.push(rel);
    }
    entry.lastKey = cacheKey;
    entry.lastGroups = groups;
    return { tableCount: entry.tableCount, viewCount: entry.viewCount, schemaGroups: groups };
  }

  function schemaCollapseKey(session, schema) {
    return `${session.id}\u0000${session.info.database}\u0000${schema}`;
  }

  function toggleSchemaCollapsed(session, schema) {
    const key = schemaCollapseKey(session, schema);
    collapsedSchemas = {
      ...collapsedSchemas,
      [key]: !collapsedSchemas[key],
    };
  }

  function visibleRedisKeys(session, q) {
    const keys = session.keys || [];
    const typeFilter = session.typeFilter || 'all';
    let entry = redisKeysCache.get(keys);
    if (!entry) {
      const prepared = new Array(keys.length);
      for (let i = 0; i < keys.length; i += 1) {
        const item = keys[i];
        const typeName = String(item.keyType || '').toLowerCase();
        prepared[i] = { item, typeName, keyLower: item.key.toLowerCase() };
      }
      entry = { prepared, lastKey: null, lastVisible: null };
      redisKeysCache.set(keys, entry);
    }
    const cacheKey = `${typeFilter}\0${q}`;
    if (entry.lastKey === cacheKey) return entry.lastVisible;
    const out = [];
    const prep = entry.prepared;
    for (let i = 0; i < prep.length; i += 1) {
      const { item, typeName, keyLower } = prep[i];
      if (typeFilter !== 'all' && typeName !== typeFilter) continue;
      if (q && !keyLower.includes(q) && !typeName.includes(q)) continue;
      out.push(item);
    }
    entry.lastKey = cacheKey;
    entry.lastVisible = out;
    return out;
  }

  async function handlePgDatabaseChange(session, event) {
    const selectEl = event.currentTarget;
    const nextDb = selectEl.value;
    if (!nextDb || nextDb === session.info.database) return;
    const previousDb = session.info.database;
    const ok = await onSwitchDatabase(session.id, nextDb);
    if (!ok && selectEl) {
      selectEl.value = previousDb;
    }
  }

  async function handleRedisDatabaseChange(session, event) {
    const selectEl = event.currentTarget;
    const nextDb = selectEl.value;
    const previousDb = String(session.info.db);
    if (nextDb === '' || nextDb === previousDb) return;
    const ok = await onSwitchDatabase(session.id, nextDb);
    if (!ok && selectEl) {
      selectEl.value = previousDb;
    }
  }

  function handleRedisScanSubmit(session) {
    if (session.busy || session.sessionLost) return;
    const raw = redisPatternValue(session);
    commitRedisPatternDraft(session);
    const nextPattern = raw.trim() || '*';
    onScanRedis(session.id, nextPattern, false);
  }

  function handleRedisLoadMore(session) {
    if (session.busy || session.sessionLost || !session.hasMore) return;
    const nextPattern = redisPatternValue(session).trim() || '*';
    onScanRedis(session.id, nextPattern, true);
  }

  // Folder UI actions
  function startAddFolder() {
    addingFolder = true;
    newFolderName = '';
  }

  function cancelAddFolder() {
    addingFolder = false;
    newFolderName = '';
  }

  async function submitNewFolder() {
    const trimmed = newFolderName.trim();
    if (!trimmed || layoutBusy) return;
    const ok = await onCreateFolder(trimmed);
    if (ok) {
      addingFolder = false;
      newFolderName = '';
    }
  }

  function startRenameFolder(folder) {
    renamingFolderId = folder.id;
    renameFolderValue = folder.name || '';
  }

  function cancelRenameFolder() {
    renamingFolderId = null;
    renameFolderValue = '';
  }

  async function submitRenameFolder() {
    if (!renamingFolderId || layoutBusy) return;
    const trimmed = renameFolderValue.trim();
    if (!trimmed) return;
    const ok = await onRenameFolder(renamingFolderId, trimmed);
    if (ok) {
      renamingFolderId = null;
      renameFolderValue = '';
    }
  }

  function moveFolderByDelta(folderId, delta) {
    if (layoutBusy) return;
    const ids = folderGroups.map(g => g.id);
    const idx = ids.indexOf(folderId);
    const nextIdx = idx + delta;
    if (idx < 0 || nextIdx < 0 || nextIdx >= ids.length) return;
    const next = ids.slice();
    const [moved] = next.splice(idx, 1);
    next.splice(nextIdx, 0, moved);
    onReorderFolders(next);
  }

  async function handleEntryFolderSelect(entry, event) {
    const selectEl = event.currentTarget;
    const previousFolderId = entry.folderId || '';
    const nextFolderId = selectEl.value || null;
    if ((entry.folderId || null) === nextFolderId) return;
    const ok = await onMoveEntry(entry, nextFolderId);
    if (!ok && selectEl) {
      selectEl.value = previousFolderId;
    }
  }

  // HTML5 Drag-and-Drop handlers
  function clearDrag() {
    dragging = null;
    dropTarget = null;
  }

  function isInteractiveControl(target) {
    return Boolean(target && typeof target.closest === 'function' && target.closest('input, select, textarea'));
  }

  function handleFolderDragStart(folder, event) {
    if (layoutBusy || renamingFolderId === folder.id || isInteractiveControl(event.target)) {
      event.preventDefault();
      return;
    }
    dragging = { type: 'folder', folderId: folder.id };
    if (event.dataTransfer) {
      event.dataTransfer.effectAllowed = 'move';
      event.dataTransfer.setData('text/plain', `folder:${folder.id}`);
    }
  }

  function handleEntryDragStart(entry, event) {
    if (layoutBusy || isInteractiveControl(event.target)) {
      event.preventDefault();
      return;
    }
    dragging = { type: 'entry', key: entry.key, entry, folderId: entry.folderId ?? null };
    if (event.dataTransfer) {
      event.dataTransfer.effectAllowed = 'move';
      event.dataTransfer.setData('text/plain', entry.key);
    }
  }

  function verticalPosition(event) {
    const rect = event.currentTarget.getBoundingClientRect();
    return event.clientY >= rect.top + rect.height / 2 ? 'after' : 'before';
  }

  function handleFolderHeaderDragOver(folder, event) {
    if (!dragging || layoutBusy) return;
    if (dragging.type === 'folder' && dragging.folderId !== folder.id) {
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
      dropTarget = { type: 'folder-reorder', folderId: folder.id, position: verticalPosition(event) };
    } else if (dragging.type === 'entry') {
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
      dropTarget = { type: 'folder-into', folderId: folder.id };
    }
  }

  function handleFolderHeaderDrop(folder, event) {
    if (!dragging || layoutBusy) return;
    event.preventDefault();
    event.stopPropagation();
    if (dragging.type === 'folder' && dragging.folderId !== folder.id) {
      const pos = verticalPosition(event);
      const ids = folderGroups.map(g => g.id).filter(id => id !== dragging.folderId);
      const targetIdx = ids.indexOf(folder.id);
      if (targetIdx >= 0) {
        ids.splice(pos === 'after' ? targetIdx + 1 : targetIdx, 0, dragging.folderId);
        onReorderFolders(ids);
      }
    } else if (dragging.type === 'entry') {
      onMoveEntry(dragging.entry, folder.id);
    }
    clearDrag();
  }

  function handleFolderBodyDragOver(folder, event) {
    if (!dragging || dragging.type !== 'entry' || layoutBusy) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
    dropTarget = { type: 'folder-into', folderId: folder.id };
  }

  function handleFolderBodyDrop(folder, event) {
    if (!dragging || dragging.type !== 'entry' || layoutBusy) return;
    event.preventDefault();
    event.stopPropagation();
    onMoveEntry(dragging.entry, folder.id);
    clearDrag();
  }

  function handleEntryDragOver(groupFolderId, targetEntry, event) {
    if (!dragging || dragging.type !== 'entry' || dragging.key === targetEntry.key || layoutBusy) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
    dropTarget = {
      type: 'entry',
      containerFolderId: groupFolderId || null,
      targetKey: targetEntry.key,
      position: verticalPosition(event),
    };
  }

  function handleEntryDrop(groupFolderId, targetEntry, event) {
    if (!dragging || dragging.type !== 'entry' || dragging.key === targetEntry.key || layoutBusy) return;
    event.preventDefault();
    event.stopPropagation();
    const position = verticalPosition(event);
    onMoveEntry(dragging.entry, groupFolderId || null, {
      targetKey: targetEntry.key,
      position,
    });
    clearDrag();
  }

  function handleRootDropZoneDragOver(event) {
    if (!dragging || dragging.type !== 'entry' || layoutBusy) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
    dropTarget = { type: 'root' };
  }

  function handleRootDropZoneDrop(event) {
    if (!dragging || dragging.type !== 'entry' || layoutBusy) return;
    event.preventDefault();
    event.stopPropagation();
    onMoveEntry(dragging.entry, null);
    clearDrag();
  }
</script>

<aside class="explorer" aria-label={t(lang, 'tree.explorerAria')} data-testid="ConnectionTree_root">
  <div class="explorer-header">
    <div class="explorer-title-group">
      <span class="explorer-title">{t(lang, 'tree.explorerTitle')}</span>
      {#if sessions.length > 0}
        <span class="conn-count" data-testid="ConnectionTree_count">{sessions.length}</span>
      {/if}
    </div>
    <button
      type="button"
      class="header-folder-btn"
      data-testid="ConnectionTree_addFolder"
      title={t(lang, 'tree.addFolderTitle')}
      disabled={layoutBusy}
      on:click={startAddFolder}
    >
      {t(lang, 'tree.addFolder')}
    </button>
  </div>

  {#if sessions.length}
    <div class="search">
      <input
        type="search"
        class="tree-input"
        data-testid="ConnectionTree_search"
        bind:value={search}
        placeholder={t(lang, 'ux.search')}
        aria-label={t(lang, 'ux.search')}
      />
    </div>
  {/if}
  {#if addingFolder}
    <form class="new-folder-bar" on:submit|preventDefault={submitNewFolder}>
      <input
        type="text"
        class="tree-input"
        data-testid="ConnectionTree_newFolderInput"
        aria-label={t(lang, 'tree.newFolderAria')}
        placeholder={t(lang, 'tree.newFolderPlaceholder')}
        bind:value={newFolderName}
        disabled={layoutBusy}
      />
      <button
        type="submit"
        class="primary folder-form-btn"
        data-testid="ConnectionTree_newFolderSubmit"
        disabled={layoutBusy || !newFolderName.trim()}
      >
        {t(lang, 'tree.folderCreate')}
      </button>
      <button
        type="button"
        class="folder-form-btn"
        data-testid="ConnectionTree_newFolderCancel"
        disabled={layoutBusy}
        on:click={cancelAddFolder}
      >
        {t(lang, 'tree.folderCancel')}
      </button>
    </form>
  {/if}

  <div class="explorer-scroll">
    {#if savedProfilesError}
      <div
        class="inline-error"
        role="alert"
        data-testid="ConnectionTree_profilesError"
        data-error-kind={savedProfilesError.kind}
      >
        <div class="inline-error-head">
          <span class="inline-error-kind">{errorLabel(savedProfilesError.kind, lang)}</span>
          <button
            type="button"
            class="inline-error-dismiss"
            aria-label={t(lang, 'tree.dismissError')}
            on:click={onDismissProfilesError}
          >
            ×
          </button>
        </div>
        <p class="inline-error-msg">{savedProfilesError.message}</p>
      </div>
    {/if}

    {#if !hasAnyContent}
      <div class="empty-tree" data-testid="ConnectionTree_empty">
        <strong>{t(lang, 'tree.emptyTitle')}</strong>
        <p>{t(lang, 'tree.emptyBody')}</p>
        <button
          type="button"
          class="primary empty-cta"
          data-testid="ConnectionTree_emptyAdd"
          on:click={onAddConnection}
        >
          {t(lang, 'shell.addConnection')}
        </button>
      </div>
    {:else}
      {#each treeGroups as group, groupIdx (group.kind === 'folder' ? `folder:${group.id}` : 'root')}
        {#if group.kind === 'folder' || group.entries.length > 0 || (folderGroups.length > 0 && isDraggingFolderEntry)}
          {@const isFolder = group.kind === 'folder'}
          {@const folder = isFolder ? group.folder : null}
          {@const folderId = isFolder ? folder.id : null}
          {@const isRenaming = isFolder && renamingFolderId === folder.id}
          {@const folderConnectedCount = isFolder ? group.entries.filter(e => e.kind === 'connected').length : 0}
          {@const showEntries = !isFolder || !folder.collapsed || Boolean(query)}
          <div
            class={isFolder ? 'folder-card' : 'root-section'}
            class:has-folders={!isFolder && folderGroups.length > 0}
            class:drop-before={isFolder &&
              dropTarget?.type === 'folder-reorder' &&
              dropTarget.folderId === folder.id &&
              dropTarget.position === 'before'}
            class:drop-after={isFolder &&
              dropTarget?.type === 'folder-reorder' &&
              dropTarget.folderId === folder.id &&
              dropTarget.position === 'after'}
            class:drop-into={isFolder
              ? dropTarget?.type === 'folder-into' && dropTarget.folderId === folder.id
              : dropTarget?.type === 'root'}
            data-testid={isFolder ? 'ConnectionTree_folder' : 'ConnectionTree_rootDropZone'}
            data-folder-id={folderId || undefined}
            data-collapsed={isFolder ? (folder.collapsed ? 'true' : 'false') : undefined}
            role={!isFolder ? 'group' : undefined}
            on:dragover={e => !isFolder && handleRootDropZoneDragOver(e)}
            on:drop={e => !isFolder && handleRootDropZoneDrop(e)}
          >
            {#if isFolder}
              <div
                class="folder-header"
                role="group"
                draggable={!layoutBusy && !isRenaming}
                on:dragstart={e => handleFolderDragStart(folder, e)}
                on:dragover={e => handleFolderHeaderDragOver(folder, e)}
                on:drop={e => handleFolderHeaderDrop(folder, e)}
                on:dragend={clearDrag}
              >
                {#if isRenaming}
                  <form class="folder-rename-form" on:submit|preventDefault={submitRenameFolder}>
                    <input
                      type="text"
                      class="tree-input folder-rename-input"
                      data-testid="ConnectionTree_folderRenameInput"
                      aria-label={t(lang, 'tree.folderRenameAria')}
                      bind:value={renameFolderValue}
                      disabled={layoutBusy}
                    />
                    <button
                      type="submit"
                      class="primary folder-mini-btn"
                      data-testid="ConnectionTree_folderRenameSave"
                      disabled={layoutBusy || !renameFolderValue.trim()}
                    >
                      {t(lang, 'tree.folderSave')}
                    </button>
                    <button
                      type="button"
                      class="folder-mini-btn"
                      data-testid="ConnectionTree_folderRenameCancel"
                      disabled={layoutBusy}
                      on:click={cancelRenameFolder}
                    >
                      {t(lang, 'tree.folderCancel')}
                    </button>
                  </form>
                {:else}
                  <button
                    type="button"
                    class="folder-toggle"
                    data-testid="ConnectionTree_folderToggle"
                    aria-expanded={!folder.collapsed || Boolean(query)}
                    aria-label={t(lang, folder.collapsed ? 'tree.folderExpand' : 'tree.folderCollapse', {
                      name: folder.name,
                    })}
                    disabled={layoutBusy}
                    on:click={() => onToggleFolderCollapsed(folder.id)}
                  >
                    <span class="chevron" aria-hidden="true">{folder.collapsed ? '▸' : '▾'}</span>
                    <span class="folder-name">{folder.name}</span>
                    <span class="folder-count">
                      {folderConnectedCount > 0
                        ? `${folderConnectedCount}/${group.entries.length}`
                        : group.entries.length}
                    </span>
                  </button>
                  <div class="folder-actions">
                    <button
                      type="button"
                      class="node-action icon-btn"
                      data-testid="ConnectionTree_folderMoveUp"
                      aria-label={t(lang, 'tree.folderMoveUp', { name: folder.name })}
                      title={t(lang, 'tree.folderMoveUp', { name: folder.name })}
                      disabled={layoutBusy || groupIdx === 0}
                      on:click={() => moveFolderByDelta(folder.id, -1)}
                    >
                      ↑
                    </button>
                    <button
                      type="button"
                      class="node-action icon-btn"
                      data-testid="ConnectionTree_folderMoveDown"
                      aria-label={t(lang, 'tree.folderMoveDown', { name: folder.name })}
                      title={t(lang, 'tree.folderMoveDown', { name: folder.name })}
                      disabled={layoutBusy || groupIdx === folderGroups.length - 1}
                      on:click={() => moveFolderByDelta(folder.id, 1)}
                    >
                      ↓
                    </button>
                    <button
                      type="button"
                      class="node-action icon-btn"
                      data-testid="ConnectionTree_folderRename"
                      aria-label={t(lang, 'tree.folderRenameTitle', { name: folder.name })}
                      title={t(lang, 'tree.folderRenameTitle', { name: folder.name })}
                      disabled={layoutBusy}
                      on:click={() => startRenameFolder(folder)}
                    >
                      ✎
                    </button>
                    <button
                      type="button"
                      class="node-action icon-btn danger"
                      data-testid="ConnectionTree_folderDelete"
                      aria-label={t(lang, 'tree.folderDeleteTitle', { name: folder.name })}
                      title={t(lang, 'tree.folderDeleteTitle', { name: folder.name })}
                      disabled={layoutBusy}
                      on:click={() => onDeleteFolder(folder.id)}
                    >
                      ×
                    </button>
                  </div>
                {/if}
              </div>
            {:else if folderGroups.length > 0}
              <div class="section-heading">
                {t(lang, 'tree.rootSection', { count: group.entries.length })}
              </div>
            {/if}

            {#if showEntries}
              <div
                class={isFolder ? 'folder-body' : 'root-entries'}
                role={isFolder ? 'group' : undefined}
                on:dragover={e => isFolder && handleFolderBodyDragOver(folder, e)}
                on:drop={e => isFolder && handleFolderBodyDrop(folder, e)}
              >
                {#if group.entries.length === 0}
                  {#if isFolder}
                    <p class="folder-empty">{t(lang, 'tree.folderEmpty')}</p>
                  {:else if folderGroups.length > 0}
                    <p class="root-drop-hint">{t(lang, 'tree.rootDropHint')}</p>
                  {/if}
                {:else}
                  {#each group.entries as entry, entryIdx (entry.key)}
                    {@const isDropBefore =
                      dropTarget?.type === 'entry' &&
                      dropTarget.targetKey === entry.key &&
                      dropTarget.position === 'before'}
                    {@const isDropAfter =
                      dropTarget?.type === 'entry' &&
                      dropTarget.targetKey === entry.key &&
                      dropTarget.position === 'after'}
                    {#if entry.kind === 'connected'}
                      {@const session = entry.session}
                      {@const connBusy = Boolean(session.busy) || busyConnectionIds.has(session.id)}
                      {@const isActiveOwner = activeOwnerId === session.id}
                      {@const target = hostPortLabel(session)}
                      {@const displayName = sessionDisplayName(session)}
                      <div
                        class="tree-node"
                        class:show-actions={expandedActions === entry.key}
                        style:--accent={connectionColor(session)}
                        class:active-owner={isActiveOwner}
                        class:lost={session.sessionLost}
                        class:drop-before={isDropBefore}
                        class:drop-after={isDropAfter}
                        data-testid="ConnectionTree_node"
                        data-connection-id={session.id}
                        data-profile-id={session.profileId || undefined}
                        data-folder-id={folderId || undefined}
                        data-engine={session.engine}
                        data-expanded={session.expanded ? 'true' : 'false'}
                        data-session-lost={session.sessionLost ? 'true' : 'false'}
                        role="group"
                        on:dragover={e => handleEntryDragOver(folderId, entry, e)}
                        on:drop={e => handleEntryDrop(folderId, entry, e)}
                      >
                        <div
                          class="node-header"
                          on:contextmenu|preventDefault={() => toggleActions(entry.key)}
                          role="group"
                          draggable={!layoutBusy}
                          on:dragstart={e => handleEntryDragStart(entry, e)}
                          on:dragend={clearDrag}
                        >
                          <div class="node-row-top">
                            <button
                              type="button"
                              class="node-toggle"
                              data-testid="ConnectionTree_toggle"
                              aria-expanded={Boolean(session.expanded || query)}
                              aria-label={t(lang, session.expanded ? 'tree.collapseNode' : 'tree.expandNode', {
                                target: engineName(session.engine) + ' ' + displayName,
                              })}
                              title={fullTargetTooltip(session)}
                              on:click={() => onUpdateSession(session.id, { expanded: !session.expanded })}
                            >
                              <span class="chevron" aria-hidden="true">{session.expanded ? '▾' : '▸'}</span>
                              <EngineIcon engine={session.engine} />
                              {#if session.info.sshTunnel}
                                <span class="ssh-mini" data-testid="ConnectionTree_sshBadge">SSH</span>
                              {/if}
                              <span class="node-target">{displayName}</span>
                            </button>
                            {#if session.production}<span class="prod">⚠ {t(lang, 'ux.production')}</span>{/if}
                            <button
                              type="button"
                              class="node-action more"
                              aria-expanded={expandedActions === entry.key}
                              data-testid="ConnectionTree_more"
                              title={t(lang, 'ux.details')}
                              aria-label={t(lang, 'ux.more') + ' · ' + displayName}
                              on:click={() => toggleActions(entry.key)}>•••</button
                            >
                            <span
                              class="status-dot"
                              class:busy={connBusy}
                              class:lost={!connBusy && session.sessionLost}
                              class:ok={!connBusy && !session.sessionLost}
                              title={connBusy
                                ? t(lang, 'shell.statusBusy')
                                : session.sessionLost
                                  ? t(lang, 'shell.statusLost')
                                  : t(lang, 'shell.statusConnected')}
                            ></span>
                          </div>

                          <div class="node-row-actions">
                            <div class="node-meta-pills">
                              <span class="node-db-pill" title={fullTargetTooltip(session)}
                                >{dbShortLabel(session)}</span
                              >
                              {#if displayName !== target}
                                <span class="node-host-sub" title={fullTargetTooltip(session)}>{target}</span>
                              {/if}
                            </div>
                            <div class="node-btn-group">
                              {#if session.engine === 'postgres'}
                                <button
                                  type="button"
                                  class="node-action new-tab"
                                  data-testid="ConnectionTree_newQuery"
                                  title={t(lang, 'tree.newSqlTitle', { target })}
                                  aria-label={t(lang, 'tree.newSqlTitle', { target })}
                                  disabled={session.busy === 'disconnect'}
                                  on:click={() => onNewPgQuery(session.id)}
                                >
                                  {t(lang, 'tree.newSql')}
                                </button>
                                <button
                                  type="button"
                                  class="node-action icon-btn"
                                  data-testid="ConnectionTree_refresh"
                                  aria-label={t(lang, 'tree.refreshTitle', { target })}
                                  title={t(lang, 'tree.refreshTitle', { target })}
                                  disabled={connBusy || session.sessionLost}
                                  on:click={() => onRefreshPg(session.id)}
                                >
                                  ↻
                                </button>
                              {:else}
                                <button
                                  type="button"
                                  class="node-action new-tab redis"
                                  data-testid="ConnectionTree_newConsole"
                                  title={t(lang, 'tree.newConsoleTitle', { target })}
                                  aria-label={t(lang, 'tree.newConsoleTitle', { target })}
                                  disabled={session.busy === 'disconnect'}
                                  on:click={() => onNewRedisConsole(session.id)}
                                >
                                  {t(lang, 'tree.newConsole')}
                                </button>
                                <button
                                  type="button"
                                  class="node-action icon-btn"
                                  data-testid="ConnectionTree_refresh"
                                  aria-label={t(lang, 'tree.refreshTitle', { target })}
                                  title={t(lang, 'tree.refreshTitle', { target })}
                                  disabled={connBusy || session.sessionLost}
                                  on:click={() => handleRedisScanSubmit(session)}
                                >
                                  ↻
                                </button>
                              {/if}
                              <button
                                type="button"
                                class="node-action icon-btn"
                                data-testid="ConnectionTree_editActive"
                                aria-label={t(lang, 'tree.editActiveTitle', { target: displayName })}
                                title={t(lang, 'tree.editActiveTitle', { target: displayName })}
                                disabled={connBusy}
                                on:click={() => onEditActive(session.id)}
                              >
                                ✎
                              </button>
                              <button
                                type="button"
                                class="node-action icon-btn danger"
                                data-testid="ConnectionTree_disconnect"
                                aria-label={t(lang, 'tree.disconnectTitle', { target })}
                                title={t(lang, 'tree.disconnectTitle', { target })}
                                disabled={connBusy}
                                on:click={() => onDisconnect(session.id)}
                              >
                                ×
                              </button>
                            </div>
                          </div>

                          {#if isFolder || group.entries.length > 1 || folderGroups.length > 0}
                            <div class="order-row">
                              <button
                                type="button"
                                class="node-action icon-btn order-btn"
                                data-testid="ConnectionTree_moveUp"
                                aria-label={t(lang, 'tree.moveUpTitle', { target: displayName })}
                                title={t(lang, 'tree.moveUpTitle', { target: displayName })}
                                disabled={layoutBusy || entryIdx === 0}
                                on:click={() => onMoveEntry(entry, folderId, { delta: -1 })}
                              >
                                ↑
                              </button>
                              <button
                                type="button"
                                class="node-action icon-btn order-btn"
                                data-testid="ConnectionTree_moveDown"
                                aria-label={t(lang, 'tree.moveDownTitle', { target: displayName })}
                                title={t(lang, 'tree.moveDownTitle', { target: displayName })}
                                disabled={layoutBusy || entryIdx === group.entries.length - 1}
                                on:click={() => onMoveEntry(entry, folderId, { delta: 1 })}
                              >
                                ↓
                              </button>
                              {#if folderGroups.length > 0}
                                <select
                                  class="folder-move-select"
                                  data-testid="ConnectionTree_moveFolder"
                                  aria-label={t(lang, 'tree.moveFolderAria', { target: displayName })}
                                  title={t(lang, 'tree.moveFolderTitle', { target: displayName })}
                                  value={folderId || ''}
                                  disabled={layoutBusy}
                                  on:change={e => handleEntryFolderSelect(entry, e)}
                                >
                                  <option value="">{t(lang, 'tree.rootOption')}</option>
                                  {#each folderGroups as fg (fg.id)}
                                    <option value={fg.id}>{fg.folder.name}</option>
                                  {/each}
                                </select>
                              {/if}
                            </div>
                          {/if}
                        </div>

                        {#if session.expanded || query}
                          <div class="node-body">
                            {#if session.engine === 'postgres'}
                              {@const databases = ensurePgDatabases(session.databases, session.info.database)}
                              {@const relations = session.relations || []}
                              {@const pgTree = getPgTreeSnapshot(session, query)}
                              {@const tableCount = pgTree.tableCount}
                              {@const viewCount = pgTree.viewCount}
                              {@const schemaGroups = pgTree.schemaGroups}
                              {@const pgCaVerified =
                                session.info.sslMode === 'verify-ca' || session.info.sslMode === 'verify-full'}
                              {@const pgCertTag = session.info.sslActive
                                ? formatSslCertTag(session.info.sslCerts, pgCaVerified)
                                : ''}

                              <div class="status-line" data-testid="ConnectionTree_statusLine">
                                <SshBadge tunnel={session.info.sshTunnel} data-testid="ConnectionTree_sshDetails" />
                                <span
                                  class="mini-badge"
                                  class:tls={session.info.sslActive}
                                  class:plain={!session.info.sslActive}
                                  title={tlsStatusTooltip(
                                    session.info.sslActive,
                                    session.info.sslCerts,
                                    pgCaVerified,
                                    lang
                                  )}
                                >
                                  {t(lang, session.info.sslActive ? 'tls.active' : 'tls.plain')}
                                </span>
                                {#if pgCertTag}
                                  <span
                                    class="mini-badge cert"
                                    data-testid="ConnectionTree_sslCertBadge"
                                    title={sslCertSummaryTooltip(session.info.sslCerts, pgCaVerified, lang)}
                                  >
                                    {pgCertTag}
                                  </span>
                                {/if}
                                <span
                                  class="mini-badge"
                                  class:verified={session.info.sslMode === 'verify-full' ||
                                    session.info.sslMode === 'verify-ca'}
                                  class:warn={session.info.sslMode === 'require'}
                                  title={sslModeTitle(session.info.sslMode, session.info.sslActive, lang)}
                                >
                                  {formatSslModeBadge(session.info.sslMode, lang)}
                                </span>
                                <EngineIcon engine={session.engine} version={session.info.serverVersion} />
                              </div>

                              <div class="db-select-row">
                                <label class="db-label" for={`pg-db-select-${session.id}`}
                                  >{t(lang, 'tree.dbLabel')}</label
                                >
                                <select
                                  id={`pg-db-select-${session.id}`}
                                  class="db-select"
                                  data-testid="ConnectionTree_pgDatabaseSelect"
                                  aria-label={t(lang, 'pg.switchDbAria')}
                                  title={t(lang, 'pg.switchDbTitle')}
                                  value={session.info.database}
                                  disabled={connBusy || session.sessionLost || databases.length === 0}
                                  on:change={e => handlePgDatabaseChange(session, e)}
                                >
                                  {#each databases as dbName}
                                    <option value={dbName}>{dbName}</option>
                                  {/each}
                                </select>
                              </div>

                              {#if session.sessionLost}
                                <div class="inline-reconnect" role="alert" data-testid="ConnectionTree_reconnectBanner">
                                  <span>{t(lang, 'tree.sessionLostShort')}</span>
                                  <button
                                    type="button"
                                    class="primary reconnect-btn"
                                    data-testid="ConnectionTree_reconnect"
                                    disabled={connBusy}
                                    on:click={() => onReconnect(session.id)}
                                  >
                                    {t(lang, 'pg.reconnect')}
                                  </button>
                                </div>
                              {/if}

                              {#if session.error}
                                <div
                                  class="inline-error"
                                  role="alert"
                                  data-testid="ConnectionTree_error"
                                  data-error-kind={session.error.kind}
                                  data-error-code={session.error.code || undefined}
                                >
                                  <div class="inline-error-head">
                                    <span class="inline-error-kind">{errorLabel(session.error.kind, lang)}</span>
                                    {#if session.error.code}
                                      <span class="inline-error-code">{formatErrorCode(session.error, 'postgres')}</span
                                      >
                                    {/if}
                                    <button
                                      type="button"
                                      class="inline-error-dismiss"
                                      aria-label={t(lang, 'tree.dismissError')}
                                      on:click={() => onUpdateSession(session.id, { error: null })}
                                    >
                                      ×
                                    </button>
                                  </div>
                                  <p class="inline-error-msg">{session.error.message}</p>
                                </div>
                              {/if}

                              <div class="kind-tabs" role="tablist" aria-label={t(lang, 'pg.kindFilterAria')}>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={(session.kindFilter || 'all') === 'all'}
                                  class:active={(session.kindFilter || 'all') === 'all'}
                                  data-testid="ConnectionTree_pgKindAll"
                                  on:click={() => onUpdateSession(session.id, { kindFilter: 'all' })}
                                >
                                  {t(lang, 'pg.kindAll', { count: relations.length })}
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.kindFilter === 'tables'}
                                  class:active={session.kindFilter === 'tables'}
                                  data-testid="ConnectionTree_pgKindTables"
                                  on:click={() => onUpdateSession(session.id, { kindFilter: 'tables' })}
                                >
                                  {t(lang, 'pg.kindTables', { count: tableCount })}
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.kindFilter === 'views'}
                                  class:active={session.kindFilter === 'views'}
                                  data-testid="ConnectionTree_pgKindViews"
                                  on:click={() => onUpdateSession(session.id, { kindFilter: 'views' })}
                                >
                                  {t(lang, 'pg.kindViews', { count: viewCount })}
                                </button>
                              </div>

                              <div class="node-list">
                                {#each schemaGroups as sg (sg.schema)}
                                  {@const schemaKey = schemaCollapseKey(session, sg.schema)}
                                  {@const schemaExpanded = Boolean(query) || !collapsedSchemas[schemaKey]}
                                  <div
                                    class="schema-group"
                                    data-schema={sg.schema}
                                    data-collapsed={schemaExpanded ? 'false' : 'true'}
                                  >
                                    <button
                                      type="button"
                                      class="schema-toggle"
                                      data-testid="ConnectionTree_schemaToggle"
                                      data-connection-id={session.id}
                                      data-schema={sg.schema}
                                      aria-expanded={schemaExpanded}
                                      aria-label={t(
                                        lang,
                                        schemaExpanded ? 'tree.schemaCollapse' : 'tree.schemaExpand',
                                        { schema: sg.schema, count: sg.items.length }
                                      )}
                                      title={`${sg.schema} (${sg.items.length})`}
                                      on:click={() => toggleSchemaCollapsed(session, sg.schema)}
                                    >
                                      <span class="schema-chevron" aria-hidden="true">
                                        {schemaExpanded ? '▾' : '▸'}
                                      </span>
                                      <span class="schema-name">{sg.schema}</span>
                                      <span class="schema-count">({sg.items.length})</span>
                                    </button>
                                    {#if schemaExpanded}
                                      {@const schemaLimit = expandedLimits[schemaKey] || TREE_ITEM_PAGE}
                                      {@const shownItems =
                                        sg.items.length > schemaLimit ? sg.items.slice(0, schemaLimit) : sg.items}
                                      {#each shownItems as rel (rel.schema + '.' + rel.name)}
                                        {@const isPreviewSelected =
                                          activeTabKey ===
                                          `pg\0${session.id}\0${session.info.database}\0${rel.schema}\0${rel.name}`}
                                        <button
                                          type="button"
                                          class="relation-row"
                                          class:selected={isPreviewSelected}
                                          disabled={session.busy === 'switch_database' ||
                                            session.busy === 'disconnect' ||
                                            session.sessionLost}
                                          data-testid="ConnectionTree_relation"
                                          data-connection-id={session.id}
                                          data-relation-kind={rel.kind}
                                          data-schema={rel.schema}
                                          data-name={rel.name}
                                          title={`${rel.schema}.${rel.name} (${pgKindLabel(rel.kind, lang)})`}
                                          on:click={() => onOpenPgPreview(session.id, rel)}
                                        >
                                          <span class="kind-pill" class:view={isViewKind(rel.kind)}
                                            >{pgKindBadge(rel.kind)}</span
                                          >
                                          <span class="item-name">{rel.name}</span>
                                        </button>
                                      {/each}
                                      {#if sg.items.length > schemaLimit}
                                        <button
                                          type="button"
                                          class="show-more-items"
                                          on:click={() => showMoreItems(schemaKey, schemaLimit)}
                                        >
                                          +{sg.items.length - schemaLimit} …
                                        </button>
                                      {/if}
                                    {/if}
                                  </div>
                                {:else}
                                  <p class="empty-list">{t(lang, 'pg.emptyRelations')}</p>
                                {/each}
                              </div>
                            {:else}
                              {@const databases = ensureRedisDatabases(session.databases, session.info.db)}
                              {@const keys = session.keys || []}
                              {@const visible = visibleRedisKeys(session, query)}
                              {@const redisCaVerified = Boolean(session.info.tlsVerified)}
                              {@const redisCertTag = session.info.tlsActive
                                ? formatSslCertTag(session.info.sslCerts, redisCaVerified)
                                : ''}

                              <div class="status-line" data-testid="ConnectionTree_statusLine">
                                <SshBadge tunnel={session.info.sshTunnel} data-testid="ConnectionTree_sshDetails" />
                                <span
                                  class="mini-badge"
                                  class:tls={session.info.tlsActive}
                                  class:plain={!session.info.tlsActive}
                                  title={tlsStatusTooltip(
                                    session.info.tlsActive,
                                    session.info.sslCerts,
                                    redisCaVerified,
                                    lang
                                  )}
                                >
                                  {t(lang, session.info.tlsActive ? 'tls.active' : 'tls.plain')}
                                </span>
                                {#if redisCertTag}
                                  <span
                                    class="mini-badge cert"
                                    data-testid="ConnectionTree_sslCertBadge"
                                    title={sslCertSummaryTooltip(session.info.sslCerts, redisCaVerified, lang)}
                                  >
                                    {redisCertTag}
                                  </span>
                                {/if}
                                {#if session.info.tlsActive}
                                  <span
                                    class="mini-badge"
                                    class:verified={redisCaVerified}
                                    class:warn={!redisCaVerified}
                                    title={t(
                                      lang,
                                      redisCaVerified ? 'redis.tlsVerifiedTitle' : 'redis.tlsUnverifiedTitle'
                                    )}
                                  >
                                    {t(lang, redisCaVerified ? 'redis.tlsVerifiedBadge' : 'redis.tlsUnverifiedBadge')}
                                  </span>
                                {/if}
                                {#if session.info.dbSizeKnown === false}
                                  <span
                                    class="mini-badge"
                                    title={t(lang, 'redis.dbSizeUnknownTitle', { db: session.info.db })}
                                  >
                                    {t(lang, 'redis.dbSizeUnknown')}
                                  </span>
                                {:else}
                                  <span class="mini-badge" title={t(lang, 'redis.dbSizeTitle', { db: session.info.db })}>
                                    {t(lang, 'redis.dbSize', { count: session.info.dbSize })}
                                  </span>
                                {/if}
                                <EngineIcon engine={session.engine} version={session.info.serverVersion} />
                              </div>

                              <div class="db-select-row">
                                <label class="db-label" for={`redis-db-select-${session.id}`}
                                  >{t(lang, 'tree.dbLabel')}</label
                                >
                                <select
                                  id={`redis-db-select-${session.id}`}
                                  class="db-select"
                                  data-testid="ConnectionTree_redisDatabaseSelect"
                                  aria-label={t(lang, 'redis.switchDbAria')}
                                  title={t(lang, 'redis.switchDbTitle')}
                                  value={String(session.info.db)}
                                  disabled={connBusy || session.sessionLost || databases.length === 0}
                                  on:change={e => handleRedisDatabaseChange(session, e)}
                                >
                                  {#each databases as dbIdx}
                                    <option value={String(dbIdx)}>db{dbIdx}</option>
                                  {/each}
                                </select>
                              </div>

                              {#if session.sessionLost}
                                <div class="inline-reconnect" role="alert" data-testid="ConnectionTree_reconnectBanner">
                                  <span>{t(lang, 'tree.sessionLostShort')}</span>
                                  <button
                                    type="button"
                                    class="primary reconnect-btn"
                                    data-testid="ConnectionTree_reconnect"
                                    disabled={connBusy}
                                    on:click={() => onReconnect(session.id)}
                                  >
                                    {t(lang, 'redis.reconnect')}
                                  </button>
                                </div>
                              {/if}

                              {#if session.error}
                                <div
                                  class="inline-error"
                                  role="alert"
                                  data-testid="ConnectionTree_error"
                                  data-error-kind={session.error.kind}
                                  data-error-code={session.error.code || undefined}
                                >
                                  <div class="inline-error-head">
                                    <span class="inline-error-kind">{errorLabel(session.error.kind, lang)}</span>
                                    {#if session.error.code}
                                      <span class="inline-error-code">{formatErrorCode(session.error, 'redis')}</span>
                                    {/if}
                                    <button
                                      type="button"
                                      class="inline-error-dismiss"
                                      aria-label={t(lang, 'tree.dismissError')}
                                      on:click={() => onUpdateSession(session.id, { error: null })}
                                    >
                                      ×
                                    </button>
                                  </div>
                                  <p class="inline-error-msg">{session.error.message}</p>
                                </div>
                              {/if}

                              <form class="scan-form" on:submit|preventDefault={() => handleRedisScanSubmit(session)}>
                                <input
                                  type="text"
                                  class="tree-input"
                                  data-testid="ConnectionTree_redisPattern"
                                  aria-label={t(lang, 'redis.patternAria')}
                                  placeholder={t(lang, 'redis.patternPlaceholder')}
                                  value={redisPatternValue(session)}
                                  on:input={e => handleRedisPatternInput(session, e.currentTarget.value)}
                                  on:blur={() => commitRedisPatternDraft(session)}
                                  disabled={Boolean(session.busy) || session.sessionLost}
                                />
                                <button
                                  type="submit"
                                  class="scan-btn"
                                  data-testid="ConnectionTree_redisScan"
                                  disabled={Boolean(session.busy) || session.sessionLost}
                                >
                                  {t(lang, 'redis.scanBtn')}
                                </button>
                              </form>

                              <div class="type-tabs" role="tablist" aria-label={t(lang, 'redis.typeFilterAria')}>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={(session.typeFilter || 'all') === 'all'}
                                  class:active={(session.typeFilter || 'all') === 'all'}
                                  data-testid="ConnectionTree_redisTypeAll"
                                  on:click={() => onUpdateSession(session.id, { typeFilter: 'all' })}
                                >
                                  {t(lang, 'redis.typeAll')}
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.typeFilter === 'string'}
                                  class:active={session.typeFilter === 'string'}
                                  data-testid="ConnectionTree_redisTypeString"
                                  on:click={() => onUpdateSession(session.id, { typeFilter: 'string' })}
                                >
                                  STR
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.typeFilter === 'hash'}
                                  class:active={session.typeFilter === 'hash'}
                                  data-testid="ConnectionTree_redisTypeHash"
                                  on:click={() => onUpdateSession(session.id, { typeFilter: 'hash' })}
                                >
                                  HASH
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.typeFilter === 'list'}
                                  class:active={session.typeFilter === 'list'}
                                  data-testid="ConnectionTree_redisTypeList"
                                  on:click={() => onUpdateSession(session.id, { typeFilter: 'list' })}
                                >
                                  LIST
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.typeFilter === 'set'}
                                  class:active={session.typeFilter === 'set'}
                                  data-testid="ConnectionTree_redisTypeSet"
                                  on:click={() => onUpdateSession(session.id, { typeFilter: 'set' })}
                                >
                                  SET
                                </button>
                                <button
                                  type="button"
                                  role="tab"
                                  aria-selected={session.typeFilter === 'zset'}
                                  class:active={session.typeFilter === 'zset'}
                                  data-testid="ConnectionTree_redisTypeZset"
                                  on:click={() => onUpdateSession(session.id, { typeFilter: 'zset' })}
                                >
                                  ZSET
                                </button>
                              </div>

                              <p class="scan-notice" data-testid="ConnectionTree_redisScanNotice">
                                {t(lang, 'redis.scanNotice', {
                                  visible: visible.length,
                                  total: keys.length,
                                })}{#if session.hasMore}{t(lang, 'redis.scanNoticeMore')}{/if}
                              </p>

                              {@const redisListKey = `redis\0${session.id}\0${session.info.db}`}
                              {@const redisLimit = expandedLimits[redisListKey] || TREE_ITEM_PAGE}
                              {@const shownRedisKeys =
                                visible.length > redisLimit ? visible.slice(0, redisLimit) : visible}
                              <div class="node-list">
                                {#each shownRedisKeys as item (item.key)}
                                  {@const isKeySelected =
                                    activeTabKey === `redis\0${session.id}\0${session.info.db}\0${item.key}`}
                                  {@const ttlFull = formatTtl(item.ttlSeconds, lang)}
                                  <button
                                    type="button"
                                    class="key-row"
                                    class:selected={isKeySelected}
                                    disabled={session.busy === 'switch_database' ||
                                      session.busy === 'disconnect' ||
                                      session.sessionLost}
                                    data-testid="ConnectionTree_key"
                                    data-connection-id={session.id}
                                    data-key-type={item.keyType}
                                    title={`${item.key} (${item.keyType} · TTL: ${ttlFull})`}
                                    on:click={() => onOpenRedisKey(session.id, item.key)}
                                  >
                                    <span class={`type-pill ${redisTypeClass(item.keyType)}`}>
                                      {redisTypeBadge(item.keyType)}
                                    </span>
                                    <span class="item-name">{item.key}</span>
                                    <span class="ttl-pill" title={`TTL: ${ttlFull}`}>
                                      {formatTtlShort(item.ttlSeconds, lang)}
                                    </span>
                                  </button>
                                {:else}
                                  <p class="empty-list">{t(lang, 'redis.emptyKeys')}</p>
                                {/each}
                                {#if visible.length > redisLimit}
                                  <button
                                    type="button"
                                    class="show-more-items"
                                    on:click={() => showMoreItems(redisListKey, redisLimit)}
                                  >
                                    +{visible.length - redisLimit} …
                                  </button>
                                {/if}
                              </div>

                              {#if session.hasMore}
                                <button
                                  type="button"
                                  class="load-more"
                                  data-testid="ConnectionTree_redisLoadMore"
                                  disabled={Boolean(session.busy) || session.sessionLost}
                                  on:click={() => handleRedisLoadMore(session)}
                                >
                                  {session.busy === 'scan' ? t(lang, 'redis.loadingMore') : t(lang, 'redis.loadMore')}
                                </button>
                              {/if}
                            {/if}
                          </div>
                        {/if}
                      </div>
                    {:else}
                      {@const profile = entry.profile}
                      {@const appearance = loadAppearance(profile.id)}
                      {@const isConnecting = connectingProfileIds.has(profile.id)}
                      {@const isDeleting = deletingProfileIds.has(profile.id)}
                      {@const profileBusy = isConnecting || isDeleting}
                      {@const target = profileHostPort(profile)}
                      {@const displayName = profileDisplayName(profile)}
                      {@const savedErr = savedProfileErrors?.[profile.id] || null}
                      <div
                        class="tree-node saved-node"
                        class:show-actions={expandedActions === entry.key}
                        style:--accent={connectionColor({ ...appearance, engine: profile.engine })}
                        class:drop-before={isDropBefore}
                        class:drop-after={isDropAfter}
                        data-testid="ConnectionTree_savedNode"
                        data-profile-id={profile.id}
                        data-folder-id={folderId || undefined}
                        data-engine={profile.engine}
                        role="group"
                        on:dragover={e => handleEntryDragOver(folderId, entry, e)}
                        on:drop={e => handleEntryDrop(folderId, entry, e)}
                      >
                        <div
                          class="node-header saved-header"
                          on:contextmenu|preventDefault={() => toggleActions(entry.key)}
                          role="group"
                          draggable={!layoutBusy && !profileBusy}
                          on:dragstart={e => handleEntryDragStart(entry, e)}
                          on:dragend={clearDrag}
                        >
                          <div class="node-row-top">
                            <div class="saved-title-row" title={profileFullTooltip(profile)}>
                              <EngineIcon engine={profile.engine} />
                              {#if profile.sshTunnel}
                                <span class="ssh-mini" data-testid="ConnectionTree_savedSshBadge">SSH</span>
                              {/if}
                              <span class="node-target">{displayName}</span>
                            </div>
                            {#if appearance.production}<span class="prod">⚠ {t(lang, 'ux.production')}</span>{/if}
                            <button
                              type="button"
                              class="node-action more"
                              aria-expanded={expandedActions === entry.key}
                              data-testid="ConnectionTree_more"
                              title={t(lang, 'ux.details')}
                              aria-label={t(lang, 'ux.more') + ' · ' + displayName}
                              on:click={() => toggleActions(entry.key)}>•••</button
                            >
                            <span class="status-dot" class:busy={isConnecting} class:offline={!isConnecting}></span>
                          </div>

                          <div class="saved-meta-row">
                            <span class="saved-host-meta" title={profileFullTooltip(profile)}>
                              {target}{#if profile.engine === 'postgres' && profile.database}
                                /{profile.database}
                              {:else if profile.engine === 'redis' && profile.db !== undefined && profile.db !== null}
                                /db{profile.db}
                              {/if}
                            </span>
                            {#if profileHasKeychainSecrets(profile)}
                              <span
                                class="mini-badge keychain"
                                data-testid="ConnectionTree_savedKeychainBadge"
                                title={t(lang, 'tree.savedKeychainTitle')}
                              >
                                {t(lang, 'tree.savedKeychain')}
                              </span>
                            {/if}
                          </div>

                          <div class="saved-actions-row">
                            <button
                              type="button"
                              class="node-action saved-connect-btn"
                              data-testid="ConnectionTree_connectSaved"
                              title={t(lang, 'tree.savedConnectTitle', { target: displayName })}
                              disabled={profileBusy}
                              on:click={() => onConnectSaved(profile)}
                            >
                              {isConnecting ? t(lang, 'tree.savedConnecting') : t(lang, 'tree.savedConnect')}
                            </button>
                            <button
                              type="button"
                              class="node-action"
                              data-testid="ConnectionTree_editSaved"
                              title={t(lang, 'tree.savedEditTitle', { target: displayName })}
                              disabled={profileBusy}
                              on:click={() => onEditSaved(profile)}
                            >
                              {t(lang, 'tree.savedEdit')}
                            </button>
                            <button
                              type="button"
                              class="node-action danger"
                              data-testid="ConnectionTree_deleteSaved"
                              title={t(lang, 'tree.savedDeleteTitle', { target: displayName })}
                              disabled={profileBusy}
                              on:click={() => onDeleteSaved(profile.id)}
                            >
                              {isDeleting ? t(lang, 'tree.savedDeleting') : t(lang, 'tree.savedDelete')}
                            </button>
                          </div>

                          {#if isFolder || group.entries.length > 1 || folderGroups.length > 0}
                            <div class="order-row">
                              <button
                                type="button"
                                class="node-action icon-btn order-btn"
                                data-testid="ConnectionTree_moveUp"
                                aria-label={t(lang, 'tree.moveUpTitle', { target: displayName })}
                                title={t(lang, 'tree.moveUpTitle', { target: displayName })}
                                disabled={layoutBusy || profileBusy || entryIdx === 0}
                                on:click={() => onMoveEntry(entry, folderId, { delta: -1 })}
                              >
                                ↑
                              </button>
                              <button
                                type="button"
                                class="node-action icon-btn order-btn"
                                data-testid="ConnectionTree_moveDown"
                                aria-label={t(lang, 'tree.moveDownTitle', { target: displayName })}
                                title={t(lang, 'tree.moveDownTitle', { target: displayName })}
                                disabled={layoutBusy || profileBusy || entryIdx === group.entries.length - 1}
                                on:click={() => onMoveEntry(entry, folderId, { delta: 1 })}
                              >
                                ↓
                              </button>
                              {#if folderGroups.length > 0}
                                <select
                                  class="folder-move-select"
                                  data-testid="ConnectionTree_moveFolder"
                                  aria-label={t(lang, 'tree.moveFolderAria', { target: displayName })}
                                  title={t(lang, 'tree.moveFolderTitle', { target: displayName })}
                                  value={folderId || ''}
                                  disabled={layoutBusy || profileBusy}
                                  on:change={e => handleEntryFolderSelect(entry, e)}
                                >
                                  <option value="">{t(lang, 'tree.rootOption')}</option>
                                  {#each folderGroups as fg (fg.id)}
                                    <option value={fg.id}>{fg.folder.name}</option>
                                  {/each}
                                </select>
                              {/if}
                            </div>
                          {/if}

                          {#if savedErr}
                            <div
                              class="inline-error"
                              role="alert"
                              data-testid="ConnectionTree_savedError"
                              data-error-kind={savedErr.kind}
                              data-error-code={savedErr.code || undefined}
                            >
                              <div class="inline-error-head">
                                <span class="inline-error-kind">{errorLabel(savedErr.kind, lang)}</span>
                                {#if savedErr.code}
                                  <span class="inline-error-code">{formatErrorCode(savedErr, profile.engine)}</span>
                                {/if}
                                <button
                                  type="button"
                                  class="inline-error-dismiss"
                                  aria-label={t(lang, 'tree.dismissError')}
                                  on:click={() => onDismissSavedError(profile.id)}
                                >
                                  ×
                                </button>
                              </div>
                              <p class="inline-error-msg">{savedErr.message}</p>
                            </div>
                          {/if}
                        </div>
                      </div>
                    {/if}
                  {/each}
                {/if}
              </div>
            {/if}
          </div>
        {/if}
      {/each}
    {/if}
  </div>
</aside>

<style>
  .explorer {
    flex: none;
    width: 100%;
    height: 100%;
    min-width: 0;
    display: flex;
    flex-direction: column;
    min-height: 0;
    background: var(--canvas);
    border-right: 1px solid var(--line);
  }
  .explorer-header {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--gap);
    height: 33px;
    padding: 0 10px 0 12px;
    border-bottom: 1px solid #272d35;
    background: var(--panel);
  }
  .explorer-title-group {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .explorer-title {
    font-size: var(--small);
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--muted);
    white-space: nowrap;
  }
  .conn-count {
    font-size: 11px;
    font-weight: 700;
    padding: 1px 7px;
    border-radius: 999px;
    background: #232b34;
    color: #b7c4d1;
  }
  .header-folder-btn {
    flex: none;
    padding: 3px 8px;
    border-radius: var(--radius);
    border: 1px solid #35414f;
    background: #212832;
    color: #c8d7e6;
    font: inherit;
    font-size: 11px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }
  .header-folder-btn:enabled:hover {
    filter: brightness(1.16);
  }
  .header-folder-btn:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .new-folder-bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 7px 8px;
    background: #181e26;
    border-bottom: 1px solid var(--line);
  }
  .folder-form-btn {
    flex: none;
    padding: 4px 8px;
    font: inherit;
    font-size: var(--small);
    font-weight: 600;
    border-radius: var(--radius);
    border: 1px solid #3b4654;
    background: #252c35;
    color: var(--text);
    cursor: pointer;
  }
  .folder-form-btn:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .explorer-scroll {
    container-type: inline-size;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 8px;
    display: flex;
    flex-direction: column;
    gap: var(--gap);
  }
  .root-entries {
    display: contents;
  }
  .show-more-items {
    width: 100%;
    padding: 4px 8px;
    margin-top: 2px;
    border: 1px dashed #2e3844;
    border-radius: 4px;
    background: transparent;
    color: #8fb4d8;
    font: inherit;
    font-size: 11px;
    text-align: center;
    cursor: pointer;
  }
  .show-more-items:hover {
    background: #1c242e;
    color: #c2e0ff;
  }
  .empty-tree {
    flex: none;
    margin: 12px 4px;
    padding: 16px 14px;
    border-radius: 10px;
    background: #1a1f26;
    border: 1px dashed #343d48;
    text-align: center;
  }
  .empty-tree strong {
    display: block;
    font-size: 13px;
    color: #e4ebf2;
    margin-bottom: 6px;
  }
  .empty-tree p {
    margin: 0 0 12px;
    font-size: 12px;
    line-height: 1.5;
    color: #99a6b3;
  }
  .empty-cta {
    width: 100%;
    padding: 7px 12px;
    font-size: var(--ui);
  }
  .folder-card {
    flex: none;
    background: transparent;
    overflow: hidden;
  }
  .folder-card.drop-into,
  .root-section.drop-into {
    border-color: var(--accent-blue);
    box-shadow: inset 0 0 0 1px var(--accent-blue);
  }
  .folder-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 4px;
    padding: 6px 7px;
    background: #1d242e;
    border-bottom: 1px solid #29323e;
  }
  .folder-card[data-collapsed='true'] .folder-header {
    border-bottom: none;
  }
  .folder-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 5px;
    border: none;
    background: transparent;
    color: #e7eef6;
    font: inherit;
    font-size: 12px;
    font-weight: 700;
    padding: 2px 2px;
    text-align: left;
    cursor: pointer;
  }
  .folder-toggle:hover {
    color: #ffffff;
  }
  .folder-name {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .folder-count {
    flex: none;
    font-size: 10.5px;
    font-weight: 600;
    padding: 0 6px;
    border-radius: 999px;
    background: #26313e;
    color: #b4c4d4;
  }
  .folder-actions {
    flex: none;
    display: flex;
    align-items: center;
    gap: 3px;
  }
  .folder-rename-form {
    flex: 1;
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .folder-rename-input {
    padding: 3px 6px;
    font-size: var(--small);
  }
  .folder-mini-btn {
    flex: none;
    padding: 3px 6px;
    font: inherit;
    font-size: 11px;
    font-weight: 600;
    border-radius: var(--radius);
    border: 1px solid var(--control-line);
    background: var(--control);
    color: var(--text);
    cursor: pointer;
  }
  .folder-body {
    padding: 2px 2px 2px 6px;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .folder-empty,
  .root-drop-hint {
    margin: 2px 4px;
    font-size: var(--small);
    color: #82909e;
    text-align: center;
    padding: 6px 4px;
    border-radius: var(--radius);
    border: 1px dashed #2e3742;
  }
  .root-section {
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .root-section.has-folders {
    padding: 0;
  }
  .tree-node {
    flex: none;
    border-bottom: 1px solid var(--line);
    border-left: 2px solid transparent;
    background: transparent;
    overflow: hidden;
  }
  .tree-node.active-owner {
    border-left-color: var(--accent);
  }
  .tree-node.lost {
    border-color: #875924;
  }
  .drop-before {
    box-shadow: inset 0 2px 0 0 var(--accent-blue);
  }
  .drop-after {
    box-shadow: inset 0 -2px 0 0 var(--accent-blue);
  }
  .node-header {
    padding: 4px 5px;
    background: transparent;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .tree-node.active-owner .node-header {
    background: #202935;
  }
  .node-row-top {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .node-toggle {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 5px;
    padding: 2px 2px;
    border: none;
    background: transparent;
    color: var(--text);
    font: inherit;
    font-size: var(--ui);
    font-weight: 600;
    text-align: left;
    cursor: pointer;
  }
  .node-toggle:hover {
    color: #ffffff;
  }
  .chevron {
    flex: none;
    width: 12px;
    font-size: 11px;
    color: #8f9ca9;
    text-align: center;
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
  .node-target {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .status-dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 999px;
  }
  .status-dot.ok {
    background: #45c486;
  }
  .status-dot.busy {
    background: var(--accent-blue);
  }
  .status-dot.lost {
    background: #f5b95b;
  }
  .status-dot.offline {
    background: #5c6875;
  }
  .section-heading {
    margin: 1px 2px 0;
    font-size: 10.5px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: #8895a3;
  }
  .saved-node .node-target {
    color: var(--muted);
  }
  .saved-header:hover,
  .node-header:hover {
    background: var(--panel);
  }
  .saved-title-row {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 5px;
    font-size: var(--ui);
    font-weight: 600;
    color: #dce4ec;
  }
  .saved-meta-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    min-width: 0;
  }
  .saved-host-meta {
    min-width: 0;
    font-size: 11px;
    color: #8f9ca9;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .saved-actions-row {
    display: flex;
    align-items: center;
    gap: 5px;
    margin-top: 2px;
  }
  .saved-connect-btn {
    flex: 1;
    background: #1f354e;
    border-color: #3a6391;
    color: #b7ddff;
  }
  .order-row {
    display: flex;
    align-items: center;
    gap: 4px;
    padding-top: 2px;
    border-top: 1px solid #262e38;
  }
  .order-btn {
    padding: 1px 6px;
    font-size: 11px;
  }
  .folder-move-select {
    flex: 1;
    min-width: 0;
    padding: 2px 6px;
    font: inherit;
    font-size: 11px;
    color: #c5d1dd;
    background: var(--field);
    border: 1px solid #323c48;
    border-radius: var(--radius);
    cursor: pointer;
  }
  .folder-move-select:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .folder-move-select:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .mini-badge.keychain {
    flex: none;
    background: #23203b;
    border-color: #4b4280;
    color: #c7beff;
    font-weight: 600;
  }
  .node-row-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding-left: 16px;
  }
  .node-meta-pills {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .node-host-sub {
    min-width: 0;
    font-size: 10.5px;
    color: #8a97a4;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .node-db-pill {
    min-width: 0;
    font-size: 11px;
    font-weight: 600;
    color: #9cb2c9;
    background: #14191f;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    padding: 1px 6px;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .node-btn-group {
    flex: none;
    display: flex;
    align-items: center;
    gap: 4px;
  }
  .node-action {
    border: 1px solid var(--control-line);
    background: var(--control);
    color: var(--text);
    border-radius: var(--radius);
    font: inherit;
    font-size: 11px;
    font-weight: 600;
    padding: 2px 5px;
    cursor: pointer;
    line-height: 1.4;
  }
  .node-action:enabled:hover {
    filter: brightness(1.18);
  }
  .node-action:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .node-action.icon-btn {
    padding: 2px 6px;
    font-size: 12px;
  }
  .node-action.danger:enabled:hover {
    background: #4d2228;
    border-color: #843b45;
    color: #ffd7dc;
  }
  .node-body {
    padding: 8px;
    border-top: 1px solid #282f38;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .status-line {
    display: flex;
    flex-wrap: wrap;
    gap: 4px;
  }
  .mini-badge {
    font-size: 10.5px;
    padding: 1px 6px;
    border-radius: 999px;
    background: #232931;
    border: 1px solid #353e49;
    color: #b8c3ce;
    white-space: nowrap;
  }
  .mini-badge.tls {
    background: #163329;
    border-color: #2c6e56;
    color: #7ee3bd;
    font-weight: 600;
  }
  .mini-badge.cert {
    background: #1a2d3d;
    border-color: #366185;
    color: #9ad2ff;
    font-weight: 600;
  }
  .mini-badge.plain {
    background: #302414;
    border-color: #694c1f;
    color: #f3cc82;
    font-weight: 600;
  }
  .mini-badge.verified {
    background: #152b26;
    border-color: #2a5f4d;
    color: #9de8cb;
  }
  .mini-badge.warn {
    background: #302414;
    border-color: #694c1f;
    color: #f3cc82;
  }
  .db-select-row {
    display: flex;
    align-items: center;
    gap: 6px;
  }
  .db-label {
    flex: none;
    font-size: 11px;
    font-weight: 700;
    color: #8f9ba8;
  }
  .db-select {
    flex: 1;
    min-width: 0;
    padding: 3px 6px;
    font: inherit;
    font-size: 12px;
    color: #dfe7ef;
    background: var(--field);
    border: 1px solid var(--control-line);
    border-radius: var(--radius);
    cursor: pointer;
  }
  .db-select:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .db-select:disabled {
    opacity: 0.55;
    cursor: default;
  }
  .inline-reconnect {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--gap);
    padding: 6px 8px;
    border-radius: var(--radius);
    background: #2d2013;
    border: 1px solid #754e20;
    font-size: var(--small);
    color: #ffd791;
    font-weight: 600;
  }
  .primary {
    background: var(--accent-blue);
    color: #0b1929;
    border: none;
    border-radius: var(--radius);
    font: inherit;
    font-weight: 650;
    cursor: pointer;
  }
  .primary:enabled:hover {
    filter: brightness(1.12);
  }
  .primary:disabled {
    opacity: 0.55;
    cursor: default;
  }
  .reconnect-btn {
    padding: 3px 9px;
    font-size: var(--small);
  }
  .inline-error {
    flex: none;
    padding: 7px 8px;
    border-radius: var(--radius);
    background: #2b1619;
    border: 1px solid #6e2d35;
    font-size: var(--small);
  }
  .inline-error-head {
    display: flex;
    align-items: center;
    gap: 5px;
  }
  .inline-error-kind {
    font-weight: 700;
    color: #ffadb4;
  }
  .inline-error-code {
    font:
      10px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    padding: 0 5px;
    border-radius: 4px;
    background: #441e24;
    border: 1px solid #7d3640;
    color: #ffd7db;
  }
  .inline-error-dismiss {
    margin-left: auto;
    border: none;
    background: transparent;
    color: #d99fa5;
    font: inherit;
    font-size: 14px;
    line-height: 1;
    padding: 0 3px;
    cursor: pointer;
  }
  .inline-error-dismiss:hover {
    color: #ffffff;
  }
  .inline-error-msg {
    margin: 4px 0 0;
    color: #ffd5d9;
    line-height: 1.4;
    overflow-wrap: anywhere;
  }
  .tree-input {
    width: 100%;
    padding: 5px 8px;
    font: inherit;
    font-size: 12px;
    color: var(--text);
    background: var(--field);
    border: 1px solid var(--control-line);
    border-radius: var(--radius);
  }
  .tree-input:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .tree-input:disabled {
    opacity: 0.55;
  }
  .kind-tabs {
    display: grid;
    grid-template-columns: repeat(3, 1fr);
    gap: 3px;
    background: transparent;
    padding: 0;
  }
  .kind-tabs button {
    border: none;
    border-radius: var(--radius);
    background: transparent;
    color: var(--muted);
    padding: 4px 3px;
    font: inherit;
    font-size: 11px;
    font-weight: 600;
    cursor: pointer;
  }
  .kind-tabs button.active {
    background: var(--control);
    color: var(--text);
  }
  .scan-form {
    display: flex;
    gap: 5px;
  }
  .scan-form .tree-input {
    flex: 1;
    min-width: 0;
  }
  .scan-btn {
    flex: none;
    padding: 5px 9px;
    font: inherit;
    font-size: var(--small);
    font-weight: 600;
    color: var(--text);
    background: var(--control);
    border: 1px solid #3d4754;
    border-radius: var(--radius);
    cursor: pointer;
  }
  .scan-btn:enabled:hover {
    filter: brightness(1.16);
  }
  .scan-btn:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .type-tabs {
    display: grid;
    grid-template-columns: repeat(6, 1fr);
    gap: 2px;
    background: transparent;
    padding: 0;
  }
  .type-tabs button {
    border: none;
    border-radius: var(--radius);
    background: transparent;
    color: var(--muted);
    padding: 3px 1px;
    font: inherit;
    font-size: 10px;
    font-weight: 700;
    cursor: pointer;
  }
  .type-tabs button.active {
    background: var(--control);
    color: var(--text);
  }
  .scan-notice {
    margin: 0 2px;
    font-size: 11px;
    color: #8b98a6;
  }
  .node-list {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .schema-group {
    display: flex;
    flex-direction: column;
    gap: 1px;
  }
  .schema-group + .schema-group {
    margin-top: 4px;
  }
  .schema-toggle {
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    padding: 3px 4px;
    border: none;
    border-radius: 4px;
    background: transparent;
    color: #8f9dab;
    font: inherit;
    font-size: 10.5px;
    font-weight: 700;
    letter-spacing: 0.04em;
    text-align: left;
    cursor: pointer;
  }
  .schema-toggle:hover {
    background: #1f262f;
    color: #cdd8e4;
  }
  .schema-chevron {
    flex: none;
    width: 11px;
    font-size: 10px;
    text-align: center;
    color: #7d8b99;
  }
  .schema-name {
    min-width: 0;
    text-transform: uppercase;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .schema-count {
    flex: none;
    font-weight: 600;
    color: #72808e;
  }
  .relation-row,
  .key-row {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    text-align: left;
    border: none;
    border-radius: var(--radius);
    background: transparent;
    color: #dce4ec;
    font: inherit;
    font-size: var(--ui);
    padding: 5px 6px;
    cursor: pointer;
  }
  .relation-row:enabled:hover,
  .key-row:enabled:hover {
    background: var(--control);
  }
  .relation-row.selected,
  .key-row.selected {
    background: #263547;
    color: #ffffff;
  }
  .relation-row:disabled,
  .key-row:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .kind-pill {
    flex: none;
    min-width: 22px;
    text-align: center;
    font-size: 9.5px;
    font-weight: 700;
    padding: 1px 4px;
    border-radius: 4px;
    background: #22354a;
    color: #82c2ff;
  }
  .kind-pill.view {
    background: #36294a;
    color: #c8a2ff;
  }
  .type-pill {
    flex: none;
    min-width: 32px;
    text-align: center;
    font-size: 9.5px;
    font-weight: 700;
    padding: 1px 4px;
    border-radius: 4px;
  }
  .type-pill.t-string {
    background: #1b3629;
    color: #7ee3bd;
  }
  .type-pill.t-hash {
    background: #21344d;
    color: #82c2ff;
  }
  .type-pill.t-list {
    background: #382a4c;
    color: #c8a2ff;
  }
  .type-pill.t-set {
    background: #3d2c1b;
    color: #f3c47d;
  }
  .type-pill.t-zset {
    background: #3f2232;
    color: #ff9ec7;
  }
  .type-pill.t-other {
    background: var(--line);
    color: #c2ccd6;
  }
  .item-name {
    flex: 1;
    min-width: 0;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .ttl-pill {
    flex: none;
    font:
      10.5px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    color: #8b98a6;
  }
  .empty-list {
    margin: 6px 4px;
    font-size: 12px;
    color: #8895a3;
  }
  .load-more {
    width: 100%;
    padding: 5px 8px;
    font: inherit;
    font-size: var(--small);
    font-weight: 600;
    color: var(--text);
    background: var(--control);
    border: 1px solid var(--control-line);
    border-radius: var(--radius);
    cursor: pointer;
  }
  .load-more:enabled:hover {
    filter: brightness(1.16);
  }
  .load-more:disabled {
    opacity: 0.5;
    cursor: default;
  }
  .search {
    padding: 6px 9px 3px;
  }
  .search input {
    width: 100%;
    padding: 5px 8px;
    font-size: 12px;
  }
  .explorer-scroll {
    padding: 3px 5px 12px;
    gap: 4px;
  }
  .node-target {
    color: var(--accent);
  }
  .node-body {
    padding: 4px 5px 6px 14px;
    border-top: none;
    gap: 5px;
  }
  .prod {
    color: #ffa6a6;
    font-size: 11px;
    white-space: nowrap;
  }
  .more {
    background: transparent;
    color: #aebdcc;
    border: 0;
    letter-spacing: 1px;
  }
  .tree-node:not(.show-actions) .status-line,
  .tree-node:not(.show-actions) .order-row {
    display: none;
  }
  .tree-node:not(.show-actions) .node-header {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    column-gap: 5px;
  }
  .tree-node:not(.show-actions) .node-meta-pills,
  .tree-node:not(.show-actions) .saved-meta-row,
  .tree-node:not(.show-actions) .node-btn-group .icon-btn,
  .tree-node:not(.show-actions) .saved-actions-row .node-action:not(.saved-connect-btn) {
    display: none;
  }
  .node-header .inline-error {
    grid-column: 1 / -1;
  }
  .tree-node:not(.show-actions) .node-row-actions {
    padding: 0;
  }
  .tree-node:not(.show-actions) .saved-actions-row {
    margin: 0;
  }
  .tree-node:not(.show-actions) .saved-connect-btn,
  .node-action.new-tab {
    border: none;
    background: transparent;
    color: var(--accent);
    padding: 4px;
    font-size: var(--small);
    white-space: nowrap;
  }
  @container (max-width: 258px) {
    .node-row-top,
    .node-toggle,
    .saved-title-row {
      gap: 3px;
    }
    .node-action.new-tab {
      font-size: 0;
      width: 23px;
      height: 23px;
      padding: 0;
    }
    .node-action.new-tab::before {
      content: '+';
      font-size: 16px;
    }
    .more {
      padding-inline: 3px;
    }
  }
  .node-action.new-tab:hover,
  .saved-connect-btn:hover,
  .more:hover {
    background: var(--control);
  }
  .node-db-pill {
    border: 0;
    background: transparent;
    padding: 0;
    font-size: 11px;
  }
  .node-host-sub {
    font-size: 11px;
  }
  .folder-card,
  .saved-node {
    border-radius: 3px;
  }
  .node-row-actions {
    padding-left: 5px;
  }
  .mini-badge {
    border-radius: 4px;
  }
</style>
