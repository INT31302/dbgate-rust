<script>
  import { onDestroy } from 'svelte';
  import ExecutionTarget from './ExecutionTarget.svelte';
  import {
    detachedRedisDraftEntries,
    initialRedisValues,
    preservedRedisDraftEntries,
    redisChanges,
    switchInlineRedisEdit,
  } from './workspaceChanges.js';
  import { loadAce } from './aceLoader.js';
  import { locale, t } from './i18n.js';
  import { errorLabel, formatErrorCode, formatTtl, invokeTauri, isMacPlatform, normalizeError } from './ipc.js';
  import {
    buildExportFilename,
    copyTextToClipboard,
    formatCsv,
    formatJson,
    formatMarkdown,
    formatTsv,
  } from './exportFormat.js';
  import { formatCellDisplay } from './pgTypeEditor.js';

  export let session;
  export let tab;
  export let editorFontSize = 15;
  export let dataFontSize = 13;
  export let modalOpen = false;
  export let connectionBusy = false;
  export let onUpdateTab;
  export let onUpdateTabSilent = null;
  export let onExecuteCommand;
  export let onRefreshKeyPreview;
  export let onMutateKey;
  export let onReconnect;

  const isMac = isMacPlatform();
  const tabId = tab.id;
  const MIN_COL_WIDTH = 64;
  const MAX_COL_WIDTH = 1200;
  let editor = null;
  let editorContainer = null;

  // Column width resizing & virtual scrolling state
  let resizingCol = null; // { colIndex } | null
  let activeResizeCleanup = null;
  const VIRTUAL_ROW_THRESHOLD = 60;
  const VIRTUAL_OVERSCAN = 12;
  let tableScrollTop = 0;
  let tableViewportHeight = 640;
  let tableScrollRaf = null;
  $: virtualRowHeight = Math.max(28, Math.round(dataFontSize * 1.45 + 15));

  function handleTableScroll(event) {
    const el = event.currentTarget;
    if (tableScrollRaf !== null) return;
    tableScrollRaf = requestAnimationFrame(() => {
      tableScrollRaf = null;
      if (el) tableScrollTop = el.scrollTop;
    });
  }

  function observeTableViewport(node) {
    tableScrollTop = node.scrollTop || 0;
    if (node.clientHeight > 0) tableViewportHeight = node.clientHeight;
    let observer = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        if (node.clientHeight > 0) tableViewportHeight = node.clientHeight;
      });
      observer.observe(node);
    }
    return {
      destroy() {
        observer?.disconnect();
      },
    };
  }

  function buildTableColWidthStyle(widths) {
    let css = '';
    for (const key in widths) {
      if (Object.prototype.hasOwnProperty.call(widths, key)) {
        const w = widths[key];
        if (typeof w === 'number' && w > 0) {
          css += `--cw-${key}:${w}px;`;
        }
      }
    }
    return css;
  }

  function colVarStyle(colIndex) {
    return `width:var(--cw-${colIndex},auto);min-width:var(--cw-${colIndex},0);max-width:var(--cw-${colIndex},340px);`;
  }

  function headerVarStyle(colIndex) {
    return `width:var(--cw-${colIndex},auto);min-width:var(--cw-${colIndex},0);max-width:var(--cw-${colIndex},none);`;
  }

  function shallowEqualDraft(a, b) {
    if (a === b) return true;
    if (!a || !b || typeof a !== 'object' || typeof b !== 'object') return false;
    if (Array.isArray(a) || Array.isArray(b)) {
      if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
      for (let i = 0; i < a.length; i += 1) {
        if (!shallowEqualDraft(a[i], b[i])) return false;
      }
      return true;
    }
    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    if (keysA.length !== keysB.length) return false;
    for (let i = 0; i < keysA.length; i += 1) {
      const k = keysA[i];
      if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
      const valA = a[k];
      const valB = b[k];
      if (valA === valB) continue;
      if (Array.isArray(valA) && Array.isArray(valB)) {
        if (!shallowEqualDraft(valA, valB)) return false;
        continue;
      }
      return false;
    }
    return true;
  }

  function hydrateRedisValues(preview, draft) {
    const next = { ...initialRedisValues(preview), ...draft };
    next.detachedEdits = Array.isArray(draft?.detachedEdits)
      ? draft.detachedEdits.map(item => (item && typeof item === 'object' ? { ...item } : item))
      : [];
    return next;
  }

  $: if (editor) {
    editor.setFontSize(editorFontSize);
    editor.resize();
  }

  // Key-editor drafts
  let syncedPreviewRef = null;
  let syncedDraftRef = tab.redisDraft ?? null;
  let values = hydrateRedisValues(tab.keyPreview ?? null, tab.redisDraft);
  let ttlOpen = tab.redisDraft?.ttlDraft !== undefined;

  // Copy & export menu state
  let openExportMenu = null; // 'copy' | 'export' | null
  let exportMenuHostEl = null;
  let exportNotice = null; // { message: string, error?: boolean }
  let exportNoticeTimer = null;

  $: lang = $locale;

  function clampColWidth(w) {
    const n = Math.round(Number(w));
    if (!Number.isFinite(n)) return MIN_COL_WIDTH;
    return Math.max(MIN_COL_WIDTH, Math.min(MAX_COL_WIDTH, n));
  }

  function colWidthStyle(w) {
    return `width:${w}px;min-width:${w}px;max-width:${w}px;`;
  }

  function cellInnerWidthStyle(w) {
    const inner = Math.max(24, w - 24);
    return `width:${inner}px;min-width:0;max-width:${inner}px;`;
  }

  function headerInnerWidthStyle(w) {
    const inner = Math.max(24, w - 24);
    return `max-width:${inner}px;`;
  }

  function cleanupColumnResize() {
    if (activeResizeCleanup) {
      activeResizeCleanup();
      activeResizeCleanup = null;
    }
    resizingCol = null;
  }

  function startColumnResize(colIndex, event) {
    if (event.button !== undefined && event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    cleanupColumnResize();

    const thEl = event.currentTarget?.closest?.('th');
    const targetTableEl = thEl?.closest?.('table');
    const measured = Math.round(thEl?.getBoundingClientRect?.().width || 160);
    const startWidth =
      typeof persistedColumnWidths[colIndex] === 'number'
        ? persistedColumnWidths[colIndex]
        : clampColWidth(measured);

    const dragState = {
      colIndex,
      startX: event.clientX,
      startWidth,
      currentWidth: startWidth,
      moved: false,
    };
    resizingCol = { colIndex };
    const cssVarName = `--cw-${colIndex}`;
    let resizeRaf = null;
    if (targetTableEl) {
      targetTableEl.style.setProperty(cssVarName, `${startWidth}px`);
    }

    const prevCursor = typeof document !== 'undefined' ? document.body.style.cursor : '';
    const prevUserSelect = typeof document !== 'undefined' ? document.body.style.userSelect : '';
    if (typeof document !== 'undefined') {
      document.body.style.cursor = 'col-resize';
      document.body.style.userSelect = 'none';
    }

    const onMove = moveEvent => {
      const delta = moveEvent.clientX - dragState.startX;
      const nextWidth = clampColWidth(dragState.startWidth + delta);
      dragState.currentWidth = nextWidth;
      dragState.moved = dragState.moved || Math.abs(delta) > 1;
      if (targetTableEl && resizeRaf === null && typeof requestAnimationFrame === 'function') {
        resizeRaf = requestAnimationFrame(() => {
          resizeRaf = null;
          targetTableEl.style.setProperty(cssVarName, `${dragState.currentWidth}px`);
        });
      } else if (targetTableEl && typeof requestAnimationFrame !== 'function') {
        targetTableEl.style.setProperty(cssVarName, `${nextWidth}px`);
      }
    };

    const finalize = commit => {
      if (resizeRaf !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(resizeRaf);
        resizeRaf = null;
      }
      cleanupColumnResize();
      if (commit && (dragState.moved || dragState.currentWidth !== dragState.startWidth)) {
        const nextWidths = { ...persistedColumnWidths, [dragState.colIndex]: dragState.currentWidth };
        onUpdateTab(tabId, { columnWidths: nextWidths, columnSignature });
      } else if (targetTableEl) {
        if (typeof persistedColumnWidths[colIndex] === 'number') {
          targetTableEl.style.setProperty(cssVarName, `${persistedColumnWidths[colIndex]}px`);
        } else {
          targetTableEl.style.removeProperty(cssVarName);
        }
      }
    };

    const onUp = () => finalize(true);
    const onCancel = () => finalize(false);

    if (typeof window !== 'undefined') {
      window.addEventListener('pointermove', onMove);
      window.addEventListener('pointerup', onUp);
      window.addEventListener('pointercancel', onCancel);
    }

    activeResizeCleanup = () => {
      if (resizeRaf !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(resizeRaf);
        resizeRaf = null;
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('pointermove', onMove);
        window.removeEventListener('pointerup', onUp);
        window.removeEventListener('pointercancel', onCancel);
      }
      if (typeof document !== 'undefined') {
        document.body.style.cursor = prevCursor;
        document.body.style.userSelect = prevUserSelect;
      }
    };
  }

  function resetColumnWidth(colIndex, event) {
    event?.preventDefault?.();
    event?.stopPropagation?.();
    cleanupColumnResize();
    if (!Object.prototype.hasOwnProperty.call(persistedColumnWidths, colIndex)) return;
    const nextWidths = { ...persistedColumnWidths };
    delete nextWidths[colIndex];
    onUpdateTab(tabId, { columnWidths: nextWidths, columnSignature });
  }

  function handleResizerKeydown(colIndex, event) {
    if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      event.preventDefault();
      event.stopPropagation();
      const thEl = event.currentTarget?.closest?.('th');
      const cur =
        typeof persistedColumnWidths[colIndex] === 'number'
          ? persistedColumnWidths[colIndex]
          : clampColWidth(Math.round(thEl?.getBoundingClientRect?.().width || 160));
      const next = clampColWidth(cur + (event.key === 'ArrowLeft' ? -16 : 16));
      onUpdateTab(tabId, { columnWidths: { ...persistedColumnWidths, [colIndex]: next }, columnSignature });
    } else if (event.key === 'Backspace' || event.key === 'Delete' || event.key === '0') {
      resetColumnWidth(colIndex, event);
    }
  }

  onDestroy(() => {
    cleanupColumnResize();
    if (tableScrollRaf !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(tableScrollRaf);
      tableScrollRaf = null;
    }
    if (exportNoticeTimer) {
      clearTimeout(exportNoticeTimer);
      exportNoticeTimer = null;
    }
  });

  function showExportNotice(message, isError = false) {
    exportNotice = { message, error: isError };
    if (exportNoticeTimer) clearTimeout(exportNoticeTimer);
    exportNoticeTimer = setTimeout(() => {
      exportNotice = null;
      exportNoticeTimer = null;
    }, 3600);
  }

  function dismissExportNotice() {
    exportNotice = null;
    if (exportNoticeTimer) {
      clearTimeout(exportNoticeTimer);
      exportNoticeTimer = null;
    }
  }

  function toggleExportMenu(kind) {
    openExportMenu = openExportMenu === kind ? null : kind;
  }

  function handleWindowPointerdown(event) {
    if (!openExportMenu) return;
    if (exportMenuHostEl && exportMenuHostEl.contains(event.target)) return;
    openExportMenu = null;
  }

  function getTabularExportDataset() {
    if (isKeyTab) {
      if (!keyPreview?.exists || !Array.isArray(keyPreview.columns) || keyPreview.columns.length === 0) {
        return null;
      }
      return {
        columns: keyPreview.columns,
        rows: keyPreview.rows || [],
        truncated: Boolean(keyPreview.truncated),
        baseName: tab.key || 'redis_key',
      };
    }
    if (!commandResult || !Array.isArray(commandResult.columns) || commandResult.columns.length === 0) {
      return null;
    }
    return {
      columns: commandResult.columns,
      rows: commandResult.rows || [],
      truncated: Boolean(commandResult.truncated),
      baseName: 'redis_result',
    };
  }

  function serializeDataset(dataset, format) {
    if (format === 'csv') return { text: formatCsv(dataset.columns, dataset.rows), label: 'CSV', ext: 'csv' };
    if (format === 'tsv') return { text: formatTsv(dataset.columns, dataset.rows), label: 'TSV', ext: 'tsv' };
    if (format === 'json') return { text: formatJson(dataset.columns, dataset.rows), label: 'JSON', ext: 'json' };
    return { text: formatMarkdown(dataset.columns, dataset.rows), label: 'Markdown', ext: 'md' };
  }

  async function copyDatasetAs(format) {
    openExportMenu = null;
    const dataset = getTabularExportDataset();
    if (!dataset) return;
    const { text, label } = serializeDataset(dataset, format);
    const ok = await copyTextToClipboard(text);
    if (!ok) {
      showExportNotice(t(lang, 'export.copyFailed'), true);
      return;
    }
    const key = dataset.truncated ? 'export.copiedRowsTruncated' : 'export.copiedRows';
    showExportNotice(t(lang, key, { format: label, rows: dataset.rows.length }));
  }

  async function exportDatasetAs(format) {
    openExportMenu = null;
    const dataset = getTabularExportDataset();
    if (!dataset) return;
    const { text, label, ext } = serializeDataset(dataset, format);
    const defaultName = buildExportFilename(dataset.baseName, ext);
    try {
      const savedPath = await invokeTauri('save_text_file', {
        content: text,
        defaultName,
        extension: ext,
        title: t(lang, 'export.saveDialogTitle', { format: label }),
      });
      if (!savedPath) return;
      const filename = String(savedPath).split(/[\\/]/).pop() || defaultName;
      const key = dataset.truncated ? 'export.savedRowsTruncated' : 'export.savedRows';
      showExportNotice(t(lang, key, { filename, rows: dataset.rows.length }));
    } catch (e) {
      const err = normalizeError(e, 'save_text_file', 'redis', lang);
      showExportNotice(t(lang, 'export.saveFailed', { message: err.message }), true);
    }
  }

  const TYPE_BADGES = {
    string: 'STR',
    hash: 'HASH',
    list: 'LIST',
    set: 'SET',
    zset: 'ZSET',
    stream: 'STRM',
  };

  function typeBadge(keyType) {
    const normalized = String(keyType || '').toLowerCase();
    return TYPE_BADGES[normalized] || (normalized ? normalized.slice(0, 4).toUpperCase() : 'KEY');
  }

  function typeClass(keyType) {
    const normalized = String(keyType || '').toLowerCase();
    if (normalized === 'string') return 't-string';
    if (normalized === 'hash') return 't-hash';
    if (normalized === 'list') return 't-list';
    if (normalized === 'set') return 't-set';
    if (normalized === 'zset') return 't-zset';
    return 't-other';
  }

  function formatSource(currentTab, currentLang) {
    const sourceMeta = currentTab.sourceMeta;
    if (sourceMeta?.type === 'selection') return t(currentLang, 'redis.sourceSelection');
    if (sourceMeta?.type === 'command') return t(currentLang, 'redis.sourceCommand');
    return t(currentLang, 'redis.sourceDefault');
  }

  function formatPreviewStats(preview, ms, currentLang) {
    if (!preview.exists) return t(currentLang, 'redis.statsNotFound', { ms });
    if (preview.columns.length) {
      if (preview.truncated) {
        return preview.totalLength > preview.rows.length
          ? t(currentLang, 'redis.statsItemsOf', { shown: preview.rows.length, total: preview.totalLength, ms })
          : t(currentLang, 'redis.statsItemsPlus', { shown: preview.rows.length, ms });
      }
      if (currentLang === 'en' && preview.totalLength === 1) {
        return t(currentLang, 'redis.statsItemsOne', { ms });
      }
      return t(currentLang, 'redis.statsItems', { count: preview.totalLength, ms });
    }
    return t(currentLang, preview.truncated ? 'redis.statsBytesTruncated' : 'redis.statsBytes', {
      bytes: preview.totalLength,
      ms,
    });
  }

  function formatCommandStats(cmdRes, ms, currentLang) {
    if (cmdRes.columns.length) {
      if (cmdRes.truncated) {
        return cmdRes.count > cmdRes.rows.length
          ? t(currentLang, 'redis.statsItemsOf', { shown: cmdRes.rows.length, total: cmdRes.count, ms })
          : t(currentLang, 'redis.statsItemsPlus', { shown: cmdRes.rows.length, ms });
      }
      const itemCount = Math.max(cmdRes.count, cmdRes.rows.length);
      if (currentLang === 'en' && itemCount === 1) {
        return t(currentLang, 'redis.statsItemsOne', { ms });
      }
      return t(currentLang, 'redis.statsItems', { count: itemCount, ms });
    }
    return t(currentLang, 'redis.statsKind', { kind: cmdRes.kind, ms });
  }

  $: isKeyTab = tab.type === 'redis-key';
  $: sessionLost = Boolean(session.sessionLost);
  $: tabBusy = tab.busy || '';
  $: sessionBusy = session.busy || '';
  $: activeBusy = tabBusy || (sessionBusy === 'switch_database' || sessionBusy === 'disconnect' ? sessionBusy : '');
  $: error = tab.error || null;
  $: keyPreview = tab.keyPreview || null;
  $: saveMessage = tab.saveMessage || null;
  $: commandResult = tab.commandResult || null;
  $: elapsed = tab.elapsed || 0;
  $: sourceLabel = formatSource(tab, lang);
  $: keyTypeLower = String(keyPreview?.keyType || '').toLowerCase();
  $: isStringReadOnly = keyTypeLower === 'string' && Boolean(keyPreview?.truncated || keyPreview?.isBinary);
  $: isStringDirty =
    keyTypeLower === 'string' && !isStringReadOnly && values.stringDraft !== (keyPreview?.stringValue ?? '');
  $: preservedDraftEntries = !keyPreview && tab.redisDraft ? preservedRedisDraftEntries(tab.redisDraft) : [];
  $: hasPreservedDraft = preservedDraftEntries.length > 0;
  $: detachedDraftEntries = keyPreview?.exists ? detachedRedisDraftEntries(values) : [];
  $: hasDetachedDraft = detachedDraftEntries.length > 0;
  $: isStaleDbTab =
    isKeyTab &&
    tab.db !== undefined &&
    tab.db !== null &&
    session?.info?.db !== undefined &&
    session?.info?.db !== null &&
    tab.db !== session.info.db;
  $: keyMutateDisabled = Boolean(activeBusy) || sessionLost || isStaleDbTab;
  $: canExportKey = Boolean(keyPreview?.exists && keyPreview?.columns?.length > 0 && !activeBusy);
  $: canExportCommand = Boolean(!error && commandResult?.columns?.length > 0 && !activeBusy);
  $: activeColumnNames = isKeyTab
    ? (keyPreview?.columns || []).map(c => String(c))
    : (commandResult?.columns || []).map(c => String(c));
  $: columnSignature = activeColumnNames.length > 0 ? JSON.stringify(activeColumnNames) : '';
  $: columnSigMatches = !tab.columnSignature || !columnSignature || tab.columnSignature === columnSignature;
  $: if (columnSignature && tab.columnSignature && tab.columnSignature !== columnSignature) {
    cleanupColumnResize();
    onUpdateTab(tabId, { columnWidths: {}, columnSignature });
  }
  $: persistedColumnWidths = columnSigMatches && tab.columnWidths ? tab.columnWidths : {};
  $: tableColWidthCss = buildTableColWidthStyle(persistedColumnWidths);

  // Guard display caches by reference equality to avoid re-running formatCellDisplay on keystrokes.
  let keyRowDisplayCache = [];
  $: if (keyPreview !== syncedPreviewRef) {
    syncedPreviewRef = keyPreview;
    syncedDraftRef = tab.redisDraft ?? null;
    values = hydrateRedisValues(keyPreview, tab.redisDraft);
    keyRowDisplayCache = new Array((keyPreview?.rows || []).length);
    tableScrollTop = 0;
  }

  $: if (keyPreview === syncedPreviewRef && (tab.redisDraft ?? null) !== syncedDraftRef) {
    syncedDraftRef = tab.redisDraft ?? null;
    values = hydrateRedisValues(keyPreview, tab.redisDraft);
  }

  let prevCmdResultRef = null;
  let cmdRowDisplayCache = [];
  $: if (commandResult !== prevCmdResultRef) {
    prevCmdResultRef = commandResult;
    cmdRowDisplayCache = new Array((commandResult?.rows || []).length);
    tableScrollTop = 0;
  }

  function getCachedDisplay(cache, rowIdx, rawRow) {
    let cached = cache[rowIdx];
    if (cached) return cached;
    const arr = Array.isArray(rawRow) ? rawRow : [];
    cached = new Array(arr.length);
    for (let i = 0; i < arr.length; i += 1) {
      cached[i] = arr[i] === null || arr[i] === undefined ? null : formatCellDisplay(arr[i]);
    }
    cache[rowIdx] = cached;
    return cached;
  }

  $: activeRows = isKeyTab ? keyPreview?.rows || [] : commandResult?.rows || [];
  $: totalTableRows = activeRows.length;
  $: tableVirtualized = totalTableRows > VIRTUAL_ROW_THRESHOLD;
  $: visibleRowStart = tableVirtualized
    ? Math.max(0, Math.floor(tableScrollTop / virtualRowHeight) - VIRTUAL_OVERSCAN)
    : 0;
  $: visibleRowEnd = tableVirtualized
    ? Math.min(totalTableRows, Math.ceil((tableScrollTop + tableViewportHeight) / virtualRowHeight) + VIRTUAL_OVERSCAN)
    : totalTableRows;
  $: visibleTableRows = (() => {
    const start = visibleRowStart;
    const end = visibleRowEnd;
    const out = new Array(Math.max(0, end - start));
    for (let i = start; i < end; i += 1) {
      out[i - start] = { row: activeRows[i], rowIndex: i };
    }
    return out;
  })();
  $: tableTopPad = tableVirtualized ? visibleRowStart * virtualRowHeight : 0;
  $: tableBottomPad = tableVirtualized ? Math.max(0, (totalTableRows - visibleRowEnd) * virtualRowHeight) : 0;

  $: if (keyPreview && isKeyTab) persistDraft(values, keyPreview);

  function persistDraft(current, preview) {
    const next = redisChanges(current, preview);
    const prev = tab.redisDraft ?? null;
    if (shallowEqualDraft(next, prev)) {
      syncedDraftRef = prev;
      return;
    }
    syncedDraftRef = next;
    // Only trigger reactive workTabs update when the dirty badge transitions clean <-> dirty;
    // keep intermediate keystrokes (including 256 KiB strings) silent in O(1).
    if (Boolean(next) === Boolean(prev) && onUpdateTabSilent) {
      onUpdateTabSilent(tabId, { redisDraft: next });
    } else {
      onUpdateTab(tabId, { redisDraft: next });
    }
  }

  function mountEditor(node) {
    editorContainer = node;
    let destroyed = false;
    let instance = null;
    let resizeObserver = null;
    let resizeRaf = null;

    loadAce(null).then(ace => {
      if (destroyed) return;
      instance = ace.edit(node, {
        theme: 'ace/theme/tomorrow_night',
        mode: 'ace/mode/text',
        fontSize: editorFontSize,
        showPrintMargin: false,
        useWorker: false,
        value: tab.commandText || '',
      });
      editor = instance;
      instance.renderer.setScrollMargin(14, 14);
      if (tab.editorSelection) {
        try {
          instance.selection.setRange(tab.editorSelection);
        } catch {
          // Ignore invalid restored range.
        }
      }
      instance.session.on('change', () => {
        (onUpdateTabSilent || onUpdateTab)(tabId, { commandText: instance.getValue() });
      });
      instance.commands.addCommand({
        name: 'runRedis',
        bindKey: { win: 'Ctrl-Enter', mac: 'Command-Enter' },
        exec: () => runCommand(),
      });
      if (isMac) {
        instance.commands.bindKey('Ctrl-Left|Ctrl-Right|Ctrl-Up|Ctrl-Down', null);
      }
      if (!modalOpen) {
        instance.focus();
      }

      if (typeof ResizeObserver !== 'undefined') {
        resizeObserver = new ResizeObserver(() => {
          if (destroyed || resizeRaf !== null) return;
          resizeRaf = requestAnimationFrame(() => {
            resizeRaf = null;
            if (!destroyed && instance) instance.resize();
          });
        });
        resizeObserver.observe(node);
      }
    });

    return {
      destroy: () => {
        destroyed = true;
        if (resizeRaf !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(resizeRaf);
          resizeRaf = null;
        }
        resizeObserver?.disconnect();
        if (instance) {
          const latestCmd = instance.getValue();
          const latestSelection = instance.selection.getRange();
          (onUpdateTabSilent || onUpdateTab)(tabId, { commandText: latestCmd, editorSelection: latestSelection });
          if (editor === instance) {
            editor = null;
            editorContainer = null;
          }
          instance.destroy();
        } else if (editorContainer === node) {
          editorContainer = null;
        }
      },
    };
  }

  function handleWindowKeydown(event) {
    if (
      isMac &&
      event.ctrlKey &&
      (event.key === 'ArrowLeft' || event.key === 'ArrowRight' || event.key === 'ArrowUp' || event.key === 'ArrowDown')
    ) {
      return;
    }
    if (modalOpen) return;
    if (openExportMenu && event.key === 'Escape') {
      event.preventDefault();
      openExportMenu = null;
      return;
    }
    if (isKeyTab || activeBusy || sessionLost) return;
    const isRunShortcut = isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
    if (isRunShortcut && event.key === 'Enter') {
      if (editorContainer && event.target && editorContainer.contains(event.target)) {
        return;
      }
      event.preventDefault();
      runCommand();
    }
  }

  function runCommand() {
    if (modalOpen || isKeyTab || activeBusy || sessionLost) return;
    openExportMenu = null;
    const selectedCmd = editor ? editor.getSelectedText().trim() : '';
    const fullCmd = editor ? editor.getValue().trim() : (tab.commandText || '').trim();
    const command = selectedCmd || fullCmd;
    if (!command) {
      onUpdateTab(tabId, {
        error: {
          kind: 'validation',
          code: null,
          messageKey: 'redis.emptyCommandError',
          message: t(lang, 'redis.emptyCommandError'),
          disconnected: false,
        },
      });
      return;
    }
    const nextSourceMeta = selectedCmd ? { type: 'selection' } : { type: 'command' };
    onExecuteCommand(tabId, command, nextSourceMeta, session.info?.db);
  }

  function handleReconnect() {
    if (!isKeyTab && editor) {
      const latestCmd = editor.getValue();
      onUpdateTab(tabId, { commandText: latestCmd });
      onReconnect(session.id, latestCmd);
      return;
    }
    onReconnect(session.id);
  }

  function setValidationError(messageKey) {
    onUpdateTab(tabId, {
      error: {
        kind: 'validation',
        code: null,
        messageKey,
        message: t(lang, messageKey),
        disconnected: false,
      },
    });
  }

  function clearPositionalEdits() {
    values.editingListIndex = null;
    values.editingListOriginalValue = null;
    values.listEditValue = '';
    values.editingHashField = null;
    values.hashEditField = '';
    values.hashEditValue = '';
    values.editingZsetMember = null;
    values.zsetEditScore = '';
  }

  function discardDetachedEdits() {
    values = { ...values, detachedEdits: [] };
  }

  function resetDraft() {
    values = initialRedisValues(keyPreview);
    if (!keyPreview) {
      ttlOpen = false;
      syncedDraftRef = null;
      onUpdateTab(tabId, { redisDraft: null });
    }
  }

  // Redis key mutations
  async function saveTtl() {
    if (!keyPreview?.exists || keyMutateDisabled) return;
    const trimmed = String(values.ttlDraft ?? '').trim();
    const parsed = Number(trimmed);
    if (!trimmed || !Number.isInteger(parsed) || parsed < 1) {
      setValidationError('redis.ttlInvalidError');
      return;
    }
    if (await onMutateKey(tabId, { op: 'set_ttl', key: keyPreview.key, ttlSeconds: parsed })) {
      ttlOpen = false;
      if (!keyPreview) {
        values.ttlDraft = '';
        clearPositionalEdits();
      }
    }
  }

  async function persistTtl() {
    if (!keyPreview?.exists || keyMutateDisabled) return;
    if (await onMutateKey(tabId, { op: 'set_ttl', key: keyPreview.key, ttlSeconds: -1 })) {
      ttlOpen = false;
      if (!keyPreview) {
        values.ttlDraft = '';
        clearPositionalEdits();
      }
    }
  }

  async function saveStringValue() {
    if (!keyPreview?.exists || isStringReadOnly || keyMutateDisabled) return;
    const ok = await onMutateKey(tabId, { op: 'string_set', key: keyPreview.key, value: values.stringDraft });
    if (ok && !keyPreview) {
      values.stringDraft = '';
      clearPositionalEdits();
    }
  }

  async function addHashField() {
    if (!keyPreview?.exists || keyMutateDisabled || !values.hashNewField) return;
    const ok = await onMutateKey(tabId, {
      op: 'hash_set',
      key: keyPreview.key,
      field: values.hashNewField,
      value: values.hashNewValue,
    });
    if (ok) {
      values.hashNewField = '';
      values.hashNewValue = '';
      if (!keyPreview) clearPositionalEdits();
    }
  }

  function startEditHashRow(field, value) {
    values = switchInlineRedisEdit(values, keyPreview, { kind: 'hash', field, value });
  }

  async function saveEditHashRow() {
    if (!keyPreview?.exists || keyMutateDisabled || values.editingHashField === null || !values.hashEditField) return;
    const ok = await onMutateKey(tabId, {
      op: 'hash_set',
      key: keyPreview.key,
      editing: true,
      field: values.hashEditField,
      value: values.hashEditValue,
      ...(values.hashEditField !== values.editingHashField ? { originalField: values.editingHashField } : {}),
    });
    if (ok) {
      values.editingHashField = null;
      values.hashEditField = '';
      values.hashEditValue = '';
      if (!keyPreview) clearPositionalEdits();
    }
  }

  async function deleteHashField(field) {
    if (!keyPreview?.exists || keyMutateDisabled) return;
    const ok = await onMutateKey(tabId, { op: 'hash_delete', key: keyPreview.key, field });
    if (ok) {
      if (values.editingHashField === field) {
        values.editingHashField = null;
        values.hashEditField = '';
        values.hashEditValue = '';
      }
      if (!keyPreview) clearPositionalEdits();
    }
  }

  async function pushListValue() {
    if (!keyPreview?.exists || keyMutateDisabled) return;
    const ok = await onMutateKey(tabId, {
      op: 'list_push',
      key: keyPreview.key,
      value: values.listNewValue,
      position: values.listPushPosition,
    });
    if (ok) {
      values.listNewValue = '';
      values.editingListIndex = null;
      values.editingListOriginalValue = null;
      values.listEditValue = '';
      if (!keyPreview) clearPositionalEdits();
    }
  }

  function startEditListRow(index, value) {
    values = switchInlineRedisEdit(values, keyPreview, { kind: 'list', index, value });
  }

  function cancelEditListRow() {
    values.editingListIndex = null;
    values.editingListOriginalValue = null;
    values.listEditValue = '';
  }

  async function saveEditListRow() {
    if (!keyPreview?.exists || keyMutateDisabled || values.editingListIndex === null) return;
    const expectedValue =
      values.editingListOriginalValue !== null && values.editingListOriginalValue !== undefined
        ? values.editingListOriginalValue
        : undefined;
    const ok = await onMutateKey(tabId, {
      op: 'list_set',
      key: keyPreview.key,
      index: values.editingListIndex,
      value: values.listEditValue,
      ...(expectedValue !== undefined ? { expectedValue } : {}),
    });
    if (ok) {
      values.editingListIndex = null;
      values.editingListOriginalValue = null;
      values.listEditValue = '';
      if (!keyPreview) clearPositionalEdits();
    } else if (
      tab?.redisDraft?.editingListIndex === null ||
      tab?.redisDraft?.editingListIndex === undefined
    ) {
      values.editingListIndex = null;
      values.editingListOriginalValue = null;
      values.listEditValue = '';
      values.detachedEdits = Array.isArray(tab?.redisDraft?.detachedEdits)
        ? tab.redisDraft.detachedEdits.map(item => (item && typeof item === 'object' ? { ...item } : item))
        : [];
    }
  }

  async function addSetMember() {
    if (!keyPreview?.exists || keyMutateDisabled || !values.setNewMember) return;
    const ok = await onMutateKey(tabId, {
      op: 'set_add',
      key: keyPreview.key,
      member: values.setNewMember,
    });
    if (ok) {
      values.setNewMember = '';
      if (!keyPreview) clearPositionalEdits();
    }
  }

  async function removeSetMember(member) {
    if (!keyPreview?.exists || keyMutateDisabled) return;
    const ok = await onMutateKey(tabId, { op: 'set_remove', key: keyPreview.key, member });
    if (ok && !keyPreview) clearPositionalEdits();
  }

  async function addZsetMember() {
    if (!keyPreview?.exists || keyMutateDisabled || !values.zsetNewMember) return;
    const trimmed = String(values.zsetNewScore ?? '').trim();
    const score = Number(trimmed);
    if (!trimmed || !Number.isFinite(score)) {
      setValidationError('redis.zsetInvalidScoreError');
      return;
    }
    const ok = await onMutateKey(tabId, {
      op: 'zset_add',
      key: keyPreview.key,
      member: values.zsetNewMember,
      score,
    });
    if (ok) {
      values.zsetNewMember = '';
      values.zsetNewScore = '';
      if (!keyPreview) clearPositionalEdits();
    }
  }

  function startEditZsetRow(member, score) {
    values = switchInlineRedisEdit(values, keyPreview, { kind: 'zset', member, score });
  }

  async function saveEditZsetRow() {
    if (!keyPreview?.exists || keyMutateDisabled || values.editingZsetMember === null) return;
    const trimmed = String(values.zsetEditScore ?? '').trim();
    const score = Number(trimmed);
    if (!trimmed || !Number.isFinite(score)) {
      setValidationError('redis.zsetInvalidScoreError');
      return;
    }
    const ok = await onMutateKey(tabId, {
      op: 'zset_add',
      key: keyPreview.key,
      editing: true,
      member: values.editingZsetMember,
      score,
    });
    if (ok) {
      values.editingZsetMember = null;
      values.zsetEditScore = '';
      if (!keyPreview) clearPositionalEdits();
    }
  }

  async function removeZsetMember(member) {
    if (!keyPreview?.exists || keyMutateDisabled) return;
    const ok = await onMutateKey(tabId, { op: 'zset_remove', key: keyPreview.key, member });
    if (ok) {
      if (values.editingZsetMember === member) {
        values.editingZsetMember = null;
        values.zsetEditScore = '';
      }
      if (!keyPreview) clearPositionalEdits();
    }
  }
</script>

<svelte:window on:keydown={handleWindowKeydown} on:pointerdown={handleWindowPointerdown} />

<section
  class:session-lost={sessionLost}
  style:--data-font-size={`${dataFontSize}px`}
  data-testid="RedisWorkbench_root"
  data-tab-type={tab.type}
>
  {#if sessionLost}
    <div class="reconnect-banner" role="alert" data-testid="RedisWorkbench_reconnectBanner">
      <div class="reconnect-copy">
        <strong>{t(lang, 'redis.sessionLostTitle')}</strong>
        <span>{t(lang, 'redis.sessionLostBody')}</span>
      </div>
      <button
        type="button"
        class="primary"
        data-testid="RedisWorkbench_reconnect"
        disabled={connectionBusy}
        on:click={handleReconnect}
      >
        {t(lang, 'redis.reconnect')}
      </button>
    </div>
  {/if}

  {#if isKeyTab}
    <article class="preview-article">
      <div class="bar preview-bar">
        <div class="key-heading" data-testid="RedisWorkbench_keyMeta">
          {#if keyPreview?.exists}
            <span class={`type-pill ${typeClass(keyPreview.keyType)}`}>{typeBadge(keyPreview.keyType)}</span>
          {/if}
          <strong data-testid="RedisWorkbench_source" title={tab.key}>{tab.key}</strong>
          {#if keyPreview?.isBinary}
            <span class="binary">{t(lang, 'redis.metaBinary')}</span>
          {/if}
        </div>
        {#if keyPreview?.exists}
          <button
            type="button"
            class="ttl-toggle"
            data-testid="RedisWorkbench_ttlBadge"
            aria-expanded={ttlOpen}
            aria-controls={`ttl-${tabId}`}
            title={t(lang, 'redis.editTtl')}
            on:click={() => (ttlOpen = !ttlOpen)}
          >
            TTL {formatTtl(keyPreview.ttlSeconds, lang)}
            {#if tab.redisDraft?.ttlDraft !== undefined}<span class="pending" aria-label={t(lang, 'ux.dirty')}>●</span
              >{/if}
            <svg width="10" height="10" viewBox="0 0 10 10" stroke="currentColor" fill="none" aria-hidden="true"
              ><path d="M1 3l4 4 4-4" /></svg
            >
          </button>
        {/if}
        <span class="stats-text" data-testid="RedisWorkbench_stats">
          {#if activeBusy}
            {activeBusy === 'preview'
              ? t(lang, 'redis.busyPreview')
              : activeBusy === 'mutate'
                ? t(lang, 'redis.busyMutate')
                : activeBusy === 'switch_database'
                  ? t(lang, 'redis.busySwitchDb')
                  : t(lang, 'redis.busyWorking')}
          {:else if keyPreview}
            {formatPreviewStats(keyPreview, elapsed, lang)}
          {/if}
        </span>
        {#if (tab.redisDraft || hasDetachedDraft) && (!isStringDirty || hasDetachedDraft)}
          <button
            type="button"
            disabled={Boolean(activeBusy)}
            data-testid="RedisWorkbench_resetDraft"
            on:click={resetDraft}>{t(lang, 'pg.discardChanges')}</button
          >
        {/if}
        {#if canExportKey}
          <div class="export-menu-group" bind:this={exportMenuHostEl}>
            <div class="dropdown-wrap">
              <button
                type="button"
                class="compact-btn dropdown-btn"
                data-testid="RedisWorkbench_copyMenu"
                aria-haspopup="menu"
                aria-expanded={openExportMenu === 'copy'}
                aria-label={t(lang, 'export.copyMenuAria')}
                on:click={() => toggleExportMenu('copy')}
              >
                {t(lang, 'export.copyBtn')} ▾
              </button>
              {#if openExportMenu === 'copy'}
                <div class="dropdown-menu" role="menu" data-testid="RedisWorkbench_copyDropdown">
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_copyCsv"
                    on:click={() => copyDatasetAs('csv')}
                  >
                    {t(lang, 'export.copyCsv')}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_copyTsv"
                    on:click={() => copyDatasetAs('tsv')}
                  >
                    {t(lang, 'export.copyTsv')}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_copyJson"
                    on:click={() => copyDatasetAs('json')}
                  >
                    {t(lang, 'export.copyJson')}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_copyMd"
                    on:click={() => copyDatasetAs('md')}
                  >
                    {t(lang, 'export.copyMd')}
                  </button>
                </div>
              {/if}
            </div>
            <div class="dropdown-wrap">
              <button
                type="button"
                class="compact-btn dropdown-btn"
                data-testid="RedisWorkbench_exportMenu"
                aria-haspopup="menu"
                aria-expanded={openExportMenu === 'export'}
                aria-label={t(lang, 'export.exportMenuAria')}
                on:click={() => toggleExportMenu('export')}
              >
                {t(lang, 'export.exportBtn')} ▾
              </button>
              {#if openExportMenu === 'export'}
                <div class="dropdown-menu" role="menu" data-testid="RedisWorkbench_exportDropdown">
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_exportCsv"
                    on:click={() => exportDatasetAs('csv')}
                  >
                    {t(lang, 'export.fmtCsv')}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_exportTsv"
                    on:click={() => exportDatasetAs('tsv')}
                  >
                    {t(lang, 'export.fmtTsv')}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_exportJson"
                    on:click={() => exportDatasetAs('json')}
                  >
                    {t(lang, 'export.fmtJson')}
                  </button>
                  <button
                    type="button"
                    role="menuitem"
                    data-testid="RedisWorkbench_exportMd"
                    on:click={() => exportDatasetAs('md')}
                  >
                    {t(lang, 'export.fmtMd')}
                  </button>
                </div>
              {/if}
            </div>
          </div>
        {/if}
        <button
          type="button"
          data-testid="RedisWorkbench_previewRefresh"
          title={tab.redisDraft
            ? t(lang, 'ux.unsavedRefresh')
            : t(lang, 'redis.refresh') + (isMac ? ' (⌘ R)' : ' (Ctrl R)')}
          disabled={keyMutateDisabled || Boolean(tab.redisDraft)}
          on:click={() => onRefreshKeyPreview(tabId)}
        >
          {activeBusy === 'preview' ? t(lang, 'redis.refreshing') : t(lang, 'redis.refresh')}
        </button>
      </div>

      <div class="results-pane" data-testid="RedisWorkbench_results">
        {#if exportNotice}
          <div
            class="export-notice"
            class:error={exportNotice.error}
            role="status"
            data-testid="RedisWorkbench_exportNotice"
          >
            <span>{exportNotice.message}</span>
            <button
              type="button"
              class="banner-dismiss"
              aria-label={t(lang, 'tree.dismissError')}
              on:click={dismissExportNotice}
            >
              ×
            </button>
          </div>
        {/if}
        {#if isStaleDbTab}
          <div class="stale-db-banner" role="alert" data-testid="RedisWorkbench_staleDbBanner">
            <strong>
              {lang === 'ko'
                ? `이전 데이터베이스(db${tab.db})의 키 탭입니다.`
                : `Key tab belongs to previous database (db${tab.db}).`}
            </strong>
            <span>
              {lang === 'ko'
                ? `현재 연결은 db${session.info.db}(으)로 전환되었습니다. 새 DB의 키를 덮어쓰지 않도록 저장 및 새로고침이 잠겼습니다.`
                : `Active session DB is now db${session.info.db}. Saving and refreshing are disabled to prevent overwriting keys in the new DB.`}
            </span>
          </div>
        {/if}
        {#if error}
          <div
            class="error-box result-error"
            class:inline-banner-error={Boolean(keyPreview || hasPreservedDraft)}
            role="alert"
            data-testid="RedisWorkbench_error"
            data-error-kind={error.kind}
            data-error-code={error.code || undefined}
          >
            <div class="error-header">
              <span class="error-kind" data-testid="RedisWorkbench_errorKind">{errorLabel(error.kind, lang)}</span>
              {#if error.code}
                <span class="error-code" data-testid="RedisWorkbench_errorCode">
                  {formatErrorCode(error, 'redis')}
                </span>
              {/if}
              {#if keyPreview}
                <button
                  type="button"
                  class="banner-dismiss"
                  aria-label={t(lang, 'tree.dismissError')}
                  on:click={() => onUpdateTab(tabId, { error: null })}
                >
                  ×
                </button>
              {/if}
            </div>
            <p class="error-message" data-testid="RedisWorkbench_errorMessage">
              {error.messageKey ? t(lang, error.messageKey) : error.message}
            </p>
          </div>
        {/if}

        {#if keyPreview}
          {#if saveMessage}
            <div class="success-banner" role="status" data-testid="RedisWorkbench_saveSuccess">
              <span>{t(lang, 'redis.saveSuccess')}</span>
              <button
                type="button"
                class="banner-dismiss"
                aria-label={t(lang, 'tree.dismissError')}
                on:click={() => onUpdateTab(tabId, { saveMessage: null })}
              >
                ×
              </button>
            </div>
          {/if}

          {#if !keyPreview.exists}
            <p class="notice">{t(lang, 'redis.keyNotFound')}</p>
          {:else}
            <form
              hidden={!ttlOpen}
              id={`ttl-${tabId}`}
              class="ttl-bar"
              data-testid="RedisWorkbench_ttlForm"
              on:submit|preventDefault={saveTtl}
            >
              <input
                type="number"
                min="1"
                step="1"
                class="inline-input ttl-input"
                data-testid="RedisWorkbench_ttlInput"
                aria-label={t(lang, 'redis.ttlInputAria')}
                placeholder={t(lang, 'redis.ttlInputPlaceholder')}
                bind:value={values.ttlDraft}
                disabled={keyMutateDisabled}
              />
              <button
                type="submit"
                class="compact-btn"
                data-testid="RedisWorkbench_ttlSave"
                disabled={keyMutateDisabled}
              >
                {t(lang, 'redis.ttlSave')}
              </button>
              <button
                type="button"
                class="compact-btn"
                data-testid="RedisWorkbench_ttlPersist"
                disabled={keyMutateDisabled ||
                  keyPreview.ttlSeconds === null ||
                  keyPreview.ttlSeconds === undefined ||
                  keyPreview.ttlSeconds < 0}
                on:click={persistTtl}
              >
                {t(lang, 'redis.ttlPersist')}
              </button>
            </form>

            {#if keyPreview.truncated}
              {@const limitText = t(
                lang,
                keyPreview.truncationReason === 'bytes' ? 'redis.limitBytes' : 'redis.limitItems'
              )}
              <div
                class="truncated-banner"
                role="status"
                data-testid="RedisWorkbench_truncatedNotice"
                data-truncation-reason={keyPreview.truncationReason || undefined}
              >
                {#if keyPreview.columns.length}
                  <strong>
                    {keyPreview.totalLength > keyPreview.rows.length
                      ? t(lang, 'redis.previewTruncatedOf', {
                          shown: keyPreview.rows.length,
                          total: keyPreview.totalLength,
                          limit: limitText,
                        })
                      : t(lang, 'redis.previewTruncatedPlus', { shown: keyPreview.rows.length, limit: limitText })}
                  </strong>
                  <span>{t(lang, 'redis.previewTruncatedDetail')}</span>
                {:else}
                  <strong>{t(lang, 'redis.stringTruncatedHeading', { total: keyPreview.totalLength })}</strong>
                  <span>{t(lang, 'redis.stringTruncatedDetail')}</span>
                {/if}
              </div>
            {/if}

            {#if hasDetachedDraft}
              <div class="detached-draft-panel" role="status" data-testid="RedisWorkbench_detachedDraftPanel">
                <div class="detached-draft-notice" data-testid="RedisWorkbench_detachedDraftNotice">
                  <span>{t(lang, 'redis.detachedDraftNotice')}</span>
                  <button
                    type="button"
                    class="compact-btn"
                    data-testid="RedisWorkbench_discardDetachedEdits"
                    disabled={Boolean(activeBusy)}
                    on:click={discardDetachedEdits}
                  >
                    {t(lang, 'redis.discardDetachedEdits')}
                  </button>
                </div>
                <div class="detached-draft-fields">
                  {#each detachedDraftEntries as entry (entry.key)}
                    {@const baseLabel = entry.labelKey ? t(lang, entry.labelKey) : entry.key}
                    {@const fieldLabel = entry.labelSuffix ? `${baseLabel} ${entry.labelSuffix}` : baseLabel}
                    <div
                      class="detached-draft-field"
                      data-testid={`RedisWorkbench_detachedDraftField_${entry.key}`}
                    >
                      <label class="preserved-draft-label" for={`detached-${tabId}-${entry.key}`}>
                        {fieldLabel}
                      </label>
                      {#if entry.multiline}
                        <textarea
                          id={`detached-${tabId}-${entry.key}`}
                          class="string-textarea detached-draft-textarea"
                          data-testid={`RedisWorkbench_detachedDraft_${entry.key}`}
                          aria-label={fieldLabel}
                          placeholder={entry.value === '' ? '""' : undefined}
                          readonly
                          spellcheck="false"
                          rows="3"
                          value={entry.value}
                        ></textarea>
                      {:else}
                        <input
                          id={`detached-${tabId}-${entry.key}`}
                          type="text"
                          class="inline-input preserved-draft-input"
                          data-testid={`RedisWorkbench_detachedDraft_${entry.key}`}
                          aria-label={fieldLabel}
                          placeholder={entry.value === '' ? '""' : undefined}
                          readonly
                          spellcheck="false"
                          value={entry.value}
                        />
                      {/if}
                    </div>
                  {/each}
                </div>
              </div>
            {/if}

            {#if keyTypeLower === 'string'}
              {#if isStringReadOnly}
                <div class="info-banner" role="status" data-testid="RedisWorkbench_stringReadOnlyNotice">
                  <span>{t(lang, 'redis.stringReadOnlyNotice')}</span>
                </div>
                <div class="value-scroll">
                  <pre class="value-pre" data-testid="RedisWorkbench_stringValue">{keyPreview.stringValue ??
                      '(nil)'}</pre>
                </div>
              {:else}
                <div class="string-editor-pane">
                  <textarea
                    class="string-textarea"
                    data-testid="RedisWorkbench_stringValue"
                    aria-label={t(lang, 'redis.stringAria')}
                    spellcheck="false"
                    bind:value={values.stringDraft}
                    disabled={keyMutateDisabled}
                  ></textarea>
                  <div class="string-actions">
                    {#if isStringDirty}
                      <span class="dirty-pill">{t(lang, 'redis.stringDirty')}</span>
                      <button
                        type="button"
                        class="compact-btn"
                        data-testid="RedisWorkbench_stringReset"
                        disabled={Boolean(activeBusy)}
                        on:click={() => (values.stringDraft = keyPreview.stringValue ?? '')}
                      >
                        {t(lang, 'redis.stringReset')}
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="primary compact-btn"
                      data-testid="RedisWorkbench_stringSave"
                      disabled={keyMutateDisabled || !isStringDirty}
                      on:click={saveStringValue}
                    >
                      {t(lang, 'redis.stringSave')}
                    </button>
                  </div>
                </div>
              {/if}
            {:else if keyTypeLower === 'hash'}
              <form class="mutate-add-bar" on:submit|preventDefault={addHashField}>
                <input
                  type="text"
                  class="inline-input"
                  data-testid="RedisWorkbench_hashNewField"
                  required
                  placeholder={t(lang, 'redis.hashNewFieldPlaceholder')}
                  bind:value={values.hashNewField}
                  disabled={keyMutateDisabled}
                />
                <input
                  type="text"
                  class="inline-input wide"
                  data-testid="RedisWorkbench_hashNewValue"
                  placeholder={t(lang, 'redis.hashNewValuePlaceholder')}
                  bind:value={values.hashNewValue}
                  disabled={keyMutateDisabled}
                />
                <button
                  type="submit"
                  class="primary compact-btn"
                  data-testid="RedisWorkbench_hashAdd"
                  disabled={keyMutateDisabled || !values.hashNewField}
                >
                  {t(lang, 'redis.addBtn')}
                </button>
              </form>
              <div class="table-scroll" use:observeTableViewport on:scroll={handleTableScroll}>
                <table style={tableColWidthCss}>
                  <thead>
                    <tr>
                      {#each keyPreview.columns as col, colIndex (colIndex)}
                        <th class="resizable-th" style={headerVarStyle(colIndex)}>
                          <span class="redis-col-label" title={col}>{col}</span>
                          <button
                            type="button"
                            class="col-resizer"
                            class:resizing={resizingCol?.colIndex === colIndex}
                            data-testid="RedisWorkbench_colResizer"
                            data-col-index={colIndex}
                            aria-label={t(lang, 'pg.resizeColAria', { col })}
                            title={t(lang, 'pg.resizeColTitle')}
                            on:pointerdown|stopPropagation={e => startColumnResize(colIndex, e)}
                            on:mousedown|stopPropagation
                            on:click|stopPropagation
                            on:dblclick|stopPropagation={e => resetColumnWidth(colIndex, e)}
                            on:keydown={e => handleResizerKeydown(colIndex, e)}
                          ></button>
                        </th>
                      {/each}
                      <th class="actions-th">{t(lang, 'redis.actionsCol')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#if tableTopPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableTopPad}px`}></td>
                      </tr>
                    {/if}
                    {#each visibleTableRows as item (item.rowIndex)}
                      {@const row = item.row}
                      {@const field = row[0] ?? ''}
                      {@const val = row[1] ?? ''}
                      {@const isEditing = values.editingHashField === field}
                      {@const cachedDisp = getCachedDisplay(keyRowDisplayCache, item.rowIndex, row)}
                      <tr>
                        {#if isEditing}
                          <td>
                            <input
                              type="text"
                              class="inline-input cell-edit-input"
                              data-testid="RedisWorkbench_hashEditField"
                              bind:value={values.hashEditField}
                              disabled={keyMutateDisabled}
                            />
                          </td>
                          <td>
                            <input
                              type="text"
                              class="inline-input cell-edit-input wide"
                              data-testid="RedisWorkbench_hashEditValue"
                              bind:value={values.hashEditValue}
                              disabled={keyMutateDisabled}
                            />
                          </td>
                          <td class="actions-td">
                            <div class="row-actions-group">
                              <button
                                type="button"
                                class="primary row-btn"
                                data-testid="RedisWorkbench_hashEditSave"
                                disabled={keyMutateDisabled || !values.hashEditField}
                                on:click={saveEditHashRow}
                              >
                                {t(lang, 'redis.saveBtn')}
                              </button>
                              <button
                                type="button"
                                class="row-btn"
                                data-testid="RedisWorkbench_hashEditCancel"
                                disabled={keyMutateDisabled}
                                on:click={() => (values.editingHashField = null)}
                              >
                                {t(lang, 'redis.cancelBtn')}
                              </button>
                            </div>
                          </td>
                        {:else}
                          {@const fieldDisp = cachedDisp[0] || formatCellDisplay(field)}
                          {@const valDisp = cachedDisp[1]}
                          <td style={colVarStyle(0)}>
                            <span class="cell-inner">
                              <span class="cell-text">{fieldDisp.text}</span>
                              {#if fieldDisp.truncated}
                                <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{fieldDisp.sizeLabel}</span>
                              {/if}
                            </span>
                          </td>
                          <td style={colVarStyle(1)}>
                            {#if valDisp === null}
                              <em class="null-cell">(nil)</em>
                            {:else}
                              <span class="cell-inner">
                                <span class="cell-text">{valDisp.text}</span>
                                {#if valDisp.truncated}
                                  <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{valDisp.sizeLabel}</span>
                                {/if}
                              </span>
                            {/if}
                          </td>
                          <td class="actions-td">
                            <div class="row-actions-group">
                              <button
                                type="button"
                                class="row-btn"
                                data-testid="RedisWorkbench_hashEdit"
                                disabled={keyMutateDisabled}
                                on:click={() => startEditHashRow(field, val)}
                              >
                                {t(lang, 'redis.editBtn')}
                              </button>
                              <button
                                type="button"
                                class="row-btn danger"
                                data-testid="RedisWorkbench_hashDelete"
                                disabled={keyMutateDisabled}
                                on:click={() => deleteHashField(field)}
                              >
                                {t(lang, 'redis.deleteBtn')}
                              </button>
                            </div>
                          </td>
                        {/if}
                      </tr>
                    {/each}
                    {#if tableBottomPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableBottomPad}px`}></td>
                      </tr>
                    {/if}
                  </tbody>
                </table>
                {#if keyPreview.rows.length === 0 && !keyPreview.truncated}
                  <p class="notice" data-testid="RedisWorkbench_emptyRows">{t(lang, 'redis.emptyPreviewItems')}</p>
                {/if}
              </div>
            {:else if keyTypeLower === 'list'}
              <form class="mutate-add-bar" on:submit|preventDefault={pushListValue}>
                <input
                  type="text"
                  class="inline-input wide"
                  data-testid="RedisWorkbench_listNewValue"
                  placeholder={t(lang, 'redis.listNewValuePlaceholder')}
                  bind:value={values.listNewValue}
                  disabled={keyMutateDisabled}
                />
                <select
                  class="inline-select"
                  data-testid="RedisWorkbench_listPushPosition"
                  aria-label={t(lang, 'redis.listPushPosAria')}
                  bind:value={values.listPushPosition}
                  disabled={keyMutateDisabled}
                >
                  <option value="tail">{t(lang, 'redis.listPushTail')}</option>
                  <option value="head">{t(lang, 'redis.listPushHead')}</option>
                </select>
                <button
                  type="submit"
                  class="primary compact-btn"
                  data-testid="RedisWorkbench_listPush"
                  disabled={keyMutateDisabled}
                >
                  {t(lang, 'redis.addBtn')}
                </button>
              </form>
              <div class="table-scroll" use:observeTableViewport on:scroll={handleTableScroll}>
                <table style={tableColWidthCss}>
                  <thead>
                    <tr>
                      {#each keyPreview.columns as col, colIndex (colIndex)}
                        <th class="resizable-th" style={headerVarStyle(colIndex)}>
                          <span class="redis-col-label" title={col}>{col}</span>
                          <button
                            type="button"
                            class="col-resizer"
                            class:resizing={resizingCol?.colIndex === colIndex}
                            data-testid="RedisWorkbench_colResizer"
                            data-col-index={colIndex}
                            aria-label={t(lang, 'pg.resizeColAria', { col })}
                            title={t(lang, 'pg.resizeColTitle')}
                            on:pointerdown|stopPropagation={e => startColumnResize(colIndex, e)}
                            on:mousedown|stopPropagation
                            on:click|stopPropagation
                            on:dblclick|stopPropagation={e => resetColumnWidth(colIndex, e)}
                            on:keydown={e => handleResizerKeydown(colIndex, e)}
                          ></button>
                        </th>
                      {/each}
                      <th class="actions-th">{t(lang, 'redis.actionsCol')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#if tableTopPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableTopPad}px`}></td>
                      </tr>
                    {/if}
                    {#each visibleTableRows as item (item.rowIndex)}
                      {@const row = item.row}
                      {@const idx = Number(row[0])}
                      {@const val = row[1] ?? ''}
                      {@const isEditing = values.editingListIndex === idx}
                      {@const cachedDisp = getCachedDisplay(keyRowDisplayCache, item.rowIndex, row)}
                      <tr>
                        <td style={colVarStyle(0)}>{row[0]}</td>
                        {#if isEditing}
                          <td>
                            <input
                              type="text"
                              class="inline-input cell-edit-input wide"
                              data-testid="RedisWorkbench_listEditValue"
                              bind:value={values.listEditValue}
                              disabled={keyMutateDisabled}
                            />
                          </td>
                          <td class="actions-td">
                            <div class="row-actions-group">
                              <button
                                type="button"
                                class="primary row-btn"
                                data-testid="RedisWorkbench_listEditSave"
                                disabled={keyMutateDisabled}
                                on:click={saveEditListRow}
                              >
                                {t(lang, 'redis.saveBtn')}
                              </button>
                              <button
                                type="button"
                                class="row-btn"
                                data-testid="RedisWorkbench_listEditCancel"
                                disabled={keyMutateDisabled}
                                on:click={cancelEditListRow}
                              >
                                {t(lang, 'redis.cancelBtn')}
                              </button>
                            </div>
                          </td>
                        {:else}
                          {@const valDisp = cachedDisp[1]}
                          <td style={colVarStyle(1)}>
                            {#if valDisp === null}
                              <em class="null-cell">(nil)</em>
                            {:else}
                              <span class="cell-inner">
                                <span class="cell-text">{valDisp.text}</span>
                                {#if valDisp.truncated}
                                  <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{valDisp.sizeLabel}</span>
                                {/if}
                              </span>
                            {/if}
                          </td>
                          <td class="actions-td">
                            <div class="row-actions-group">
                              <button
                                type="button"
                                class="row-btn"
                                data-testid="RedisWorkbench_listEdit"
                                disabled={keyMutateDisabled || !Number.isInteger(idx) || idx < 0}
                                on:click={() => startEditListRow(idx, val)}
                              >
                                {t(lang, 'redis.editBtn')}
                              </button>
                            </div>
                          </td>
                        {/if}
                      </tr>
                    {/each}
                    {#if tableBottomPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableBottomPad}px`}></td>
                      </tr>
                    {/if}
                  </tbody>
                </table>
                {#if keyPreview.rows.length === 0 && !keyPreview.truncated}
                  <p class="notice" data-testid="RedisWorkbench_emptyRows">{t(lang, 'redis.emptyPreviewItems')}</p>
                {/if}
              </div>
            {:else if keyTypeLower === 'set'}
              <form class="mutate-add-bar" on:submit|preventDefault={addSetMember}>
                <input
                  type="text"
                  class="inline-input wide"
                  data-testid="RedisWorkbench_setNewMember"
                  required
                  placeholder={t(lang, 'redis.setNewMemberPlaceholder')}
                  bind:value={values.setNewMember}
                  disabled={keyMutateDisabled}
                />
                <button
                  type="submit"
                  class="primary compact-btn"
                  data-testid="RedisWorkbench_setAdd"
                  disabled={keyMutateDisabled || !values.setNewMember}
                >
                  {t(lang, 'redis.addBtn')}
                </button>
              </form>
              <div class="table-scroll" use:observeTableViewport on:scroll={handleTableScroll}>
                <table style={tableColWidthCss}>
                  <thead>
                    <tr>
                      {#each keyPreview.columns as col, colIndex (colIndex)}
                        <th class="resizable-th" style={headerVarStyle(colIndex)}>
                          <span class="redis-col-label" title={col}>{col}</span>
                          <button
                            type="button"
                            class="col-resizer"
                            class:resizing={resizingCol?.colIndex === colIndex}
                            data-testid="RedisWorkbench_colResizer"
                            data-col-index={colIndex}
                            aria-label={t(lang, 'pg.resizeColAria', { col })}
                            title={t(lang, 'pg.resizeColTitle')}
                            on:pointerdown|stopPropagation={e => startColumnResize(colIndex, e)}
                            on:mousedown|stopPropagation
                            on:click|stopPropagation
                            on:dblclick|stopPropagation={e => resetColumnWidth(colIndex, e)}
                            on:keydown={e => handleResizerKeydown(colIndex, e)}
                          ></button>
                        </th>
                      {/each}
                      <th class="actions-th">{t(lang, 'redis.actionsCol')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#if tableTopPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableTopPad}px`}></td>
                      </tr>
                    {/if}
                    {#each visibleTableRows as item (item.rowIndex)}
                      {@const row = item.row}
                      {@const member = row[0] ?? ''}
                      {@const cachedDisp = getCachedDisplay(keyRowDisplayCache, item.rowIndex, row)}
                      {@const memberDisp = cachedDisp[0] || formatCellDisplay(member)}
                      <tr>
                        <td style={colVarStyle(0)}>
                          <span class="cell-inner">
                            <span class="cell-text">{memberDisp.text}</span>
                            {#if memberDisp.truncated}
                              <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{memberDisp.sizeLabel}</span>
                            {/if}
                          </span>
                        </td>
                        <td class="actions-td">
                          <div class="row-actions-group">
                            <button
                              type="button"
                              class="row-btn danger"
                              data-testid="RedisWorkbench_setRemove"
                              disabled={keyMutateDisabled}
                              on:click={() => removeSetMember(member)}
                            >
                              {t(lang, 'redis.deleteBtn')}
                            </button>
                          </div>
                        </td>
                      </tr>
                    {/each}
                    {#if tableBottomPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableBottomPad}px`}></td>
                      </tr>
                    {/if}
                  </tbody>
                </table>
                {#if keyPreview.rows.length === 0 && !keyPreview.truncated}
                  <p class="notice" data-testid="RedisWorkbench_emptyRows">{t(lang, 'redis.emptyPreviewItems')}</p>
                {/if}
              </div>
            {:else if keyTypeLower === 'zset'}
              <form class="mutate-add-bar" on:submit|preventDefault={addZsetMember}>
                <input
                  type="text"
                  class="inline-input wide"
                  data-testid="RedisWorkbench_zsetNewMember"
                  required
                  placeholder={t(lang, 'redis.zsetNewMemberPlaceholder')}
                  bind:value={values.zsetNewMember}
                  disabled={keyMutateDisabled}
                />
                <input
                  type="number"
                  step="any"
                  class="inline-input score-input"
                  data-testid="RedisWorkbench_zsetNewScore"
                  required
                  placeholder={t(lang, 'redis.zsetNewScorePlaceholder')}
                  bind:value={values.zsetNewScore}
                  disabled={keyMutateDisabled}
                />
                <button
                  type="submit"
                  class="primary compact-btn"
                  data-testid="RedisWorkbench_zsetAdd"
                  disabled={keyMutateDisabled || !values.zsetNewMember}
                >
                  {t(lang, 'redis.addBtn')}
                </button>
              </form>
              <div class="table-scroll" use:observeTableViewport on:scroll={handleTableScroll}>
                <table style={tableColWidthCss}>
                  <thead>
                    <tr>
                      {#each keyPreview.columns as col, colIndex (colIndex)}
                        <th class="resizable-th" style={headerVarStyle(colIndex)}>
                          <span class="redis-col-label" title={col}>{col}</span>
                          <button
                            type="button"
                            class="col-resizer"
                            class:resizing={resizingCol?.colIndex === colIndex}
                            data-testid="RedisWorkbench_colResizer"
                            data-col-index={colIndex}
                            aria-label={t(lang, 'pg.resizeColAria', { col })}
                            title={t(lang, 'pg.resizeColTitle')}
                            on:pointerdown|stopPropagation={e => startColumnResize(colIndex, e)}
                            on:mousedown|stopPropagation
                            on:click|stopPropagation
                            on:dblclick|stopPropagation={e => resetColumnWidth(colIndex, e)}
                            on:keydown={e => handleResizerKeydown(colIndex, e)}
                          ></button>
                        </th>
                      {/each}
                      <th class="actions-th">{t(lang, 'redis.actionsCol')}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#if tableTopPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableTopPad}px`}></td>
                      </tr>
                    {/if}
                    {#each visibleTableRows as item (item.rowIndex)}
                      {@const row = item.row}
                      {@const member = row[0] ?? ''}
                      {@const cachedDisp = getCachedDisplay(keyRowDisplayCache, item.rowIndex, row)}
                      {@const memberDisp = cachedDisp[0] || formatCellDisplay(member)}
                      {@const score = row[1] ?? ''}
                      {@const isEditing = values.editingZsetMember === member}
                      <tr>
                        <td style={colVarStyle(0)}>
                          <span class="cell-inner">
                            <span class="cell-text">{memberDisp.text}</span>
                            {#if memberDisp.truncated}
                              <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{memberDisp.sizeLabel}</span>
                            {/if}
                          </span>
                        </td>
                        {#if isEditing}
                          <td>
                            <input
                              type="number"
                              step="any"
                              class="inline-input cell-edit-input score-input"
                              data-testid="RedisWorkbench_zsetEditScore"
                              bind:value={values.zsetEditScore}
                              disabled={keyMutateDisabled}
                            />
                          </td>
                          <td class="actions-td">
                            <div class="row-actions-group">
                              <button
                                type="button"
                                class="primary row-btn"
                                data-testid="RedisWorkbench_zsetEditSave"
                                disabled={keyMutateDisabled}
                                on:click={saveEditZsetRow}
                              >
                                {t(lang, 'redis.saveBtn')}
                              </button>
                              <button
                                type="button"
                                class="row-btn"
                                data-testid="RedisWorkbench_zsetEditCancel"
                                disabled={keyMutateDisabled}
                                on:click={() => (values.editingZsetMember = null)}
                              >
                                {t(lang, 'redis.cancelBtn')}
                              </button>
                            </div>
                          </td>
                        {:else}
                          <td style={colVarStyle(1)}>{score}</td>
                          <td class="actions-td">
                            <div class="row-actions-group">
                              <button
                                type="button"
                                class="row-btn"
                                data-testid="RedisWorkbench_zsetEdit"
                                disabled={keyMutateDisabled}
                                on:click={() => startEditZsetRow(member, score)}
                              >
                                {t(lang, 'redis.editBtn')}
                              </button>
                              <button
                                type="button"
                                class="row-btn danger"
                                data-testid="RedisWorkbench_zsetRemove"
                                disabled={keyMutateDisabled}
                                on:click={() => removeZsetMember(member)}
                              >
                                {t(lang, 'redis.deleteBtn')}
                              </button>
                            </div>
                          </td>
                        {/if}
                      </tr>
                    {/each}
                    {#if tableBottomPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length + 1} style:height={`${tableBottomPad}px`}></td>
                      </tr>
                    {/if}
                  </tbody>
                </table>
                {#if keyPreview.rows.length === 0 && !keyPreview.truncated}
                  <p class="notice" data-testid="RedisWorkbench_emptyRows">{t(lang, 'redis.emptyPreviewItems')}</p>
                {/if}
              </div>
            {:else if keyPreview.columns.length}
              <div class="table-scroll" use:observeTableViewport on:scroll={handleTableScroll}>
                <table style={tableColWidthCss}>
                  <thead>
                    <tr>
                      {#each keyPreview.columns as col, colIndex (colIndex)}
                        <th class="resizable-th" style={headerVarStyle(colIndex)}>
                          <span class="redis-col-label" title={col}>{col}</span>
                          <button
                            type="button"
                            class="col-resizer"
                            class:resizing={resizingCol?.colIndex === colIndex}
                            data-testid="RedisWorkbench_colResizer"
                            data-col-index={colIndex}
                            aria-label={t(lang, 'pg.resizeColAria', { col })}
                            title={t(lang, 'pg.resizeColTitle')}
                            on:pointerdown|stopPropagation={e => startColumnResize(colIndex, e)}
                            on:mousedown|stopPropagation
                            on:click|stopPropagation
                            on:dblclick|stopPropagation={e => resetColumnWidth(colIndex, e)}
                            on:keydown={e => handleResizerKeydown(colIndex, e)}
                          ></button>
                        </th>
                      {/each}
                    </tr>
                  </thead>
                  <tbody>
                    {#if tableTopPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length} style:height={`${tableTopPad}px`}></td>
                      </tr>
                    {/if}
                    {#each visibleTableRows as item (item.rowIndex)}
                      {@const cachedDisp = getCachedDisplay(keyRowDisplayCache, item.rowIndex, item.row)}
                      <tr>
                        {#each cachedDisp as disp, colIndex (colIndex)}
                          <td style={colVarStyle(colIndex)}>
                            {#if disp === null}
                              <em class="null-cell">(nil)</em>
                            {:else}
                              <span class="cell-inner">
                                <span class="cell-text">{disp.text}</span>
                                {#if disp.truncated}
                                  <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{disp.sizeLabel}</span>
                                {/if}
                              </span>
                            {/if}
                          </td>
                        {/each}
                      </tr>
                    {/each}
                    {#if tableBottomPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={keyPreview.columns.length} style:height={`${tableBottomPad}px`}></td>
                      </tr>
                    {/if}
                  </tbody>
                </table>
                {#if keyPreview.rows.length === 0 && !keyPreview.truncated}
                  <p class="notice" data-testid="RedisWorkbench_emptyRows">{t(lang, 'redis.emptyPreviewItems')}</p>
                {/if}
              </div>
            {:else}
              <div class="value-scroll">
                <pre class="value-pre" data-testid="RedisWorkbench_stringValue">{keyPreview.stringValue ??
                    '(nil)'}</pre>
              </div>
            {/if}
          {/if}
        {:else if hasPreservedDraft}
          <div class="info-banner" role="status" data-testid="RedisWorkbench_preservedDraftNotice">
            <span>{t(lang, 'redis.preservedDraftNotice')}</span>
          </div>
          <div class="preserved-draft-pane" data-testid="RedisWorkbench_preservedDraftPane">
            {#each preservedDraftEntries as entry (entry.key)}
              {@const baseLabel = entry.labelKey ? t(lang, entry.labelKey) : entry.key}
              {@const fieldLabel = entry.labelSuffix ? `${baseLabel} ${entry.labelSuffix}` : baseLabel}
              {@const displayValue =
                entry.key === 'listPushPosition'
                  ? entry.value === 'head'
                    ? t(lang, 'redis.listPushHead')
                    : entry.value === 'tail'
                      ? t(lang, 'redis.listPushTail')
                      : entry.value
                  : entry.value}
              <div
                class="preserved-draft-field"
                class:preserved-draft-field-grow={entry.multiline}
                data-testid={`RedisWorkbench_preservedDraftField_${entry.key}`}
              >
                <label class="preserved-draft-label" for={`preserved-${tabId}-${entry.key}`}>
                  {fieldLabel}
                </label>
                {#if entry.multiline}
                  <textarea
                    id={`preserved-${tabId}-${entry.key}`}
                    class="string-textarea preserved-draft-textarea"
                    data-testid={entry.key === 'stringDraft'
                      ? 'RedisWorkbench_preservedStringDraft'
                      : `RedisWorkbench_preservedDraft_${entry.key}`}
                    aria-label={fieldLabel}
                    placeholder={displayValue === '' ? '""' : undefined}
                    readonly
                    spellcheck="false"
                    value={displayValue}
                  ></textarea>
                {:else}
                  <input
                    id={`preserved-${tabId}-${entry.key}`}
                    type="text"
                    class="inline-input preserved-draft-input"
                    data-testid={`RedisWorkbench_preservedDraft_${entry.key}`}
                    aria-label={fieldLabel}
                    placeholder={displayValue === '' ? '""' : undefined}
                    readonly
                    spellcheck="false"
                    value={displayValue}
                  />
                {/if}
              </div>
            {/each}
          </div>
        {:else if !activeBusy && !error}
          <p class="notice" data-testid="RedisWorkbench_previewIdle">{t(lang, 'redis.previewIdleNotice')}</p>
        {/if}
      </div>
    </article>
  {:else}
    <article class="console-article">
      <div class="bar">
        <span>{t(lang, 'redis.consoleTitle')}</span>
        <small class="shortcut">{t(lang, 'redis.consoleHint')}</small>
        <ExecutionTarget {session} />
        <button
          type="button"
          class="primary"
          data-testid="RedisWorkbench_run"
          disabled={Boolean(activeBusy) || sessionLost}
          on:mousedown|preventDefault
          on:click={runCommand}
        >
          {activeBusy === 'execute' ? t(lang, 'redis.running') : t(lang, 'redis.run')}
        </button>
      </div>
      <div class="editor-host" data-testid="RedisWorkbench_editor" use:mountEditor></div>
      <div class="bar results-bar">
        <strong data-testid="RedisWorkbench_source">{sourceLabel}</strong>
        <div class="results-bar-right">
          <span data-testid="RedisWorkbench_stats">
            {#if activeBusy}
              {activeBusy === 'execute'
                ? t(lang, 'redis.busyExecute')
                : activeBusy === 'switch_database'
                  ? t(lang, 'redis.busySwitchDb')
                  : t(lang, 'redis.busyWorking')}
            {:else if !error && commandResult}
              {formatCommandStats(commandResult, elapsed, lang)}
            {/if}
          </span>
          {#if canExportCommand}
            <div class="export-menu-group" bind:this={exportMenuHostEl}>
              <div class="dropdown-wrap">
                <button
                  type="button"
                  class="compact-btn dropdown-btn"
                  data-testid="RedisWorkbench_copyMenu"
                  aria-haspopup="menu"
                  aria-expanded={openExportMenu === 'copy'}
                  aria-label={t(lang, 'export.copyMenuAria')}
                  on:click={() => toggleExportMenu('copy')}
                >
                  {t(lang, 'export.copyBtn')} ▾
                </button>
                {#if openExportMenu === 'copy'}
                  <div class="dropdown-menu" role="menu" data-testid="RedisWorkbench_copyDropdown">
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_copyCsv"
                      on:click={() => copyDatasetAs('csv')}
                    >
                      {t(lang, 'export.copyCsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_copyTsv"
                      on:click={() => copyDatasetAs('tsv')}
                    >
                      {t(lang, 'export.copyTsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_copyJson"
                      on:click={() => copyDatasetAs('json')}
                    >
                      {t(lang, 'export.copyJson')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_copyMd"
                      on:click={() => copyDatasetAs('md')}
                    >
                      {t(lang, 'export.copyMd')}
                    </button>
                  </div>
                {/if}
              </div>
              <div class="dropdown-wrap">
                <button
                  type="button"
                  class="compact-btn dropdown-btn"
                  data-testid="RedisWorkbench_exportMenu"
                  aria-haspopup="menu"
                  aria-expanded={openExportMenu === 'export'}
                  aria-label={t(lang, 'export.exportMenuAria')}
                  on:click={() => toggleExportMenu('export')}
                >
                  {t(lang, 'export.exportBtn')} ▾
                </button>
                {#if openExportMenu === 'export'}
                  <div class="dropdown-menu" role="menu" data-testid="RedisWorkbench_exportDropdown">
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_exportCsv"
                      on:click={() => exportDatasetAs('csv')}
                    >
                      {t(lang, 'export.fmtCsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_exportTsv"
                      on:click={() => exportDatasetAs('tsv')}
                    >
                      {t(lang, 'export.fmtTsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_exportJson"
                      on:click={() => exportDatasetAs('json')}
                    >
                      {t(lang, 'export.fmtJson')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="RedisWorkbench_exportMd"
                      on:click={() => exportDatasetAs('md')}
                    >
                      {t(lang, 'export.fmtMd')}
                    </button>
                  </div>
                {/if}
              </div>
            </div>
          {/if}
        </div>
      </div>

      <div class="results-pane" data-testid="RedisWorkbench_results">
        {#if exportNotice}
          <div
            class="export-notice"
            class:error={exportNotice.error}
            role="status"
            data-testid="RedisWorkbench_exportNotice"
          >
            <span>{exportNotice.message}</span>
            <button
              type="button"
              class="banner-dismiss"
              aria-label={t(lang, 'tree.dismissError')}
              on:click={dismissExportNotice}
            >
              ×
            </button>
          </div>
        {/if}
        {#if error}
          <div
            class="error-box result-error"
            role="alert"
            data-testid="RedisWorkbench_error"
            data-error-kind={error.kind}
            data-error-code={error.code || undefined}
          >
            <div class="error-header">
              <span class="error-kind" data-testid="RedisWorkbench_errorKind">{errorLabel(error.kind, lang)}</span>
              {#if error.code}
                <span class="error-code" data-testid="RedisWorkbench_errorCode">
                  {formatErrorCode(error, 'redis')}
                </span>
              {/if}
            </div>
            <p class="error-message" data-testid="RedisWorkbench_errorMessage">
              {error.messageKey ? t(lang, error.messageKey) : error.message}
            </p>
          </div>
        {:else if commandResult}
          {#if commandResult.truncated}
            {@const limitText = t(
              lang,
              commandResult.truncationReason === 'bytes' ? 'redis.limitBytes' : 'redis.limitItems'
            )}
            <div
              class="truncated-banner"
              role="status"
              data-testid="RedisWorkbench_truncatedNotice"
              data-truncation-reason={commandResult.truncationReason || undefined}
            >
              {#if commandResult.columns.length}
                <strong>
                  {commandResult.count > commandResult.rows.length
                    ? t(lang, 'redis.cmdTruncatedOf', {
                        shown: commandResult.rows.length,
                        total: commandResult.count,
                        limit: limitText,
                      })
                    : t(lang, 'redis.cmdTruncatedPlus', { shown: commandResult.rows.length, limit: limitText })}
                </strong>
                <span>{t(lang, 'redis.cmdTruncatedDetail')}</span>
              {:else}
                <strong>{t(lang, 'redis.cmdScalarTruncatedHeading')}</strong>
                <span>{t(lang, 'redis.cmdScalarTruncatedDetail')}</span>
              {/if}
            </div>
          {/if}

          {#if commandResult.columns.length}
            <div class="table-scroll" use:observeTableViewport on:scroll={handleTableScroll}>
              <table style={tableColWidthCss}>
                <thead>
                  <tr>
                    {#each commandResult.columns as col, colIndex (colIndex)}
                      <th class="resizable-th" style={headerVarStyle(colIndex)}>
                        <span class="redis-col-label" title={col}>{col}</span>
                        <button
                          type="button"
                          class="col-resizer"
                          class:resizing={resizingCol?.colIndex === colIndex}
                          data-testid="RedisWorkbench_colResizer"
                          data-col-index={colIndex}
                          aria-label={t(lang, 'pg.resizeColAria', { col })}
                          title={t(lang, 'pg.resizeColTitle')}
                          on:pointerdown|stopPropagation={e => startColumnResize(colIndex, e)}
                          on:mousedown|stopPropagation
                          on:click|stopPropagation
                          on:dblclick|stopPropagation={e => resetColumnWidth(colIndex, e)}
                          on:keydown={e => handleResizerKeydown(colIndex, e)}
                        ></button>
                      </th>
                    {/each}
                  </tr>
                </thead>
                <tbody>
                  {#if tableTopPad > 0}
                    <tr class="virtual-spacer" aria-hidden="true">
                      <td colspan={commandResult.columns.length} style:height={`${tableTopPad}px`}></td>
                    </tr>
                  {/if}
                  {#each visibleTableRows as item (item.rowIndex)}
                    {@const cachedDisp = getCachedDisplay(cmdRowDisplayCache, item.rowIndex, item.row)}
                    <tr>
                      {#each cachedDisp as disp, colIndex (colIndex)}
                        <td style={colVarStyle(colIndex)}>
                          {#if disp === null}
                            <em class="null-cell">(nil)</em>
                          {:else}
                            <span class="cell-inner">
                              <span class="cell-text">{disp.text}</span>
                              {#if disp.truncated}
                                <span class="cell-size-pill" data-testid="RedisWorkbench_cellSize">{disp.sizeLabel}</span>
                              {/if}
                            </span>
                          {/if}
                        </td>
                      {/each}
                    </tr>
                  {/each}
                  {#if tableBottomPad > 0}
                    <tr class="virtual-spacer" aria-hidden="true">
                      <td colspan={commandResult.columns.length} style:height={`${tableBottomPad}px`}></td>
                    </tr>
                  {/if}
                </tbody>
              </table>
              {#if commandResult.rows.length === 0 && !commandResult.truncated}
                <p class="notice" data-testid="RedisWorkbench_emptyRows">{t(lang, 'redis.emptyCommandItems')}</p>
              {/if}
            </div>
          {:else}
            <div class="value-scroll">
              <pre class="value-pre" data-testid="RedisWorkbench_commandOutput">{commandResult.formatted}</pre>
            </div>
          {/if}
        {:else if !activeBusy}
          <p class="notice">
            {t(lang, 'redis.idleNoticePrefix')} <code>PING</code>, <code>GET key</code>, <code>HGETALL key</code>{t(
              lang,
              'redis.idleNoticeSuffix'
            )}
          </p>
        {/if}
      </div>
    </article>
  {/if}
</section>

<style>
  section {
    container-type: inline-size;
    display: grid;
    grid-template-rows: minmax(0, 1fr);
    grid-template-columns: minmax(0, 1fr);
    height: 100%;
    min-height: 0;
  }
  section.session-lost {
    grid-template-rows: auto minmax(0, 1fr);
  }
  .bar {
    display: flex;
    align-items: center;
    gap: var(--gap);
  }
  p,
  small,
  span,
  em {
    color: var(--muted);
    font-weight: 400;
    line-height: 1.5;
  }
  code {
    font:
      12px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    background: var(--field);
    padding: 1px 4px;
    border-radius: 4px;
    color: #d6e2ee;
  }
  .bar strong {
    white-space: nowrap;
    text-overflow: ellipsis;
    overflow: hidden;
  }
  .reconnect-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 9px 14px;
    background: #2d2013;
    border-bottom: 1px solid #754e20;
  }
  .reconnect-copy {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 6px;
    font-size: var(--ui);
  }
  .reconnect-copy strong {
    color: #ffd791;
    font-weight: 700;
  }
  .stale-db-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 6px;
    margin: 10px 14px 0;
    padding: 9px 12px;
    border-radius: 6px;
    background: #2d2013;
    border: 1px solid #754e20;
    font-size: var(--ui);
  }
  .stale-db-banner strong {
    color: #ffd791;
    font-weight: 700;
  }
  .reconnect-copy span {
    color: #f0d7ac;
  }
  button {
    font: inherit;
    color: inherit;
    border-radius: var(--radius);
    border: 1px solid var(--control-line);
    padding: 5px 11px;
    background: var(--control);
    cursor: pointer;
    font-size: var(--ui);
  }
  button:enabled:hover {
    filter: brightness(1.18);
  }
  button:disabled {
    opacity: 0.55;
    cursor: default;
  }
  .primary {
    background: var(--accent-blue);
    color: #0b1929;
    border: none;
    font-weight: 650;
  }
  .console-article {
    display: grid;
    grid-template-rows: 40px minmax(0, 2fr) 38px minmax(0, 3fr);
    grid-template-columns: minmax(0, 1fr);
    min-height: 0;
    min-width: 0;
  }
  .preview-article {
    display: grid;
    grid-template-rows: auto minmax(0, 1fr);
    grid-template-columns: minmax(0, 1fr);
    min-height: 0;
    min-width: 0;
  }
  .bar {
    justify-content: space-between;
    padding: 0 14px;
    background: var(--toolbar);
    border-bottom: 1px solid var(--line);
    font-weight: 600;
    min-width: 0;
  }
  .results-bar {
    border-top: 1px solid var(--line);
  }
  .bar > span:first-child {
    color: var(--text);
    font-weight: 600;
    font-size: 13px;
  }
  .bar small {
    margin-left: auto;
    font-size: 12px;
  }
  .preview-bar {
    flex-wrap: wrap;
    min-height: 39px;
    gap: var(--gap);
    padding: 5px 10px;
  }
  .key-heading {
    flex: 1 1 105px;
    display: flex;
    align-items: center;
    min-width: 0;
    gap: var(--gap);
    margin-right: auto;
  }
  .key-heading strong {
    color: var(--text);
    font:
      600 13px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
  }
  .binary,
  .pending {
    color: #ffd18a;
    font-size: var(--small);
  }
  .ttl-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    font-size: var(--small);
    color: #b7c9db;
    background: transparent;
    border-color: transparent;
    padding: 4px 6px;
  }
  .ttl-toggle:hover,
  .ttl-toggle[aria-expanded='true'] {
    background: var(--control-line);
  }
  .ttl-toggle[aria-expanded='true'] svg {
    transform: rotate(180deg);
  }
  .ttl-bar[hidden] {
    display: none;
  }
  .ttl-bar {
    flex-wrap: wrap;
  }
  .stats-text {
    flex: none;
    font-size: 12px;
  }
  .editor-host {
    min-height: 0;
    min-width: 0;
  }
  .results-pane {
    display: flex;
    flex-direction: column;
    min-height: 0;
    overflow: hidden;
  }
  .info-banner,
  .success-banner {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 7px 14px;
    font-size: 12px;
    border-bottom: 1px solid #2e3844;
    background: #19222c;
  }
  .info-banner span {
    color: #b7c8da;
  }
  .success-banner {
    background: #142a22;
    border-bottom-color: #295f4a;
  }
  .success-banner span {
    color: #9be8c7;
    font-weight: 600;
  }
  .banner-dismiss {
    margin-left: auto;
    border: none;
    background: transparent;
    color: #c5cfd9;
    padding: 0 5px;
    font-size: 15px;
    line-height: 1;
  }
  .ttl-bar,
  .mutate-add-bar {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--gap);
    padding: 7px 14px;
    background: var(--panel);
    border-bottom: 1px solid var(--line);
  }
  .inline-input,
  .inline-select {
    font: inherit;
    font-size: var(--ui);
    color: var(--text);
    background: var(--field);
    border: 1px solid var(--control-line);
    border-radius: var(--radius);
    padding: 4px 8px;
    min-width: 0;
  }
  .inline-input:focus,
  .inline-select:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .inline-input.wide {
    flex: 1;
  }
  .ttl-input,
  .score-input {
    width: 130px;
  }
  .cell-edit-input {
    width: 100%;
    min-width: 120px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: var(--data-font-size, 13px);
  }
  .compact-btn {
    flex: none;
    padding: 4px 10px;
    font-size: 12px;
  }
  .string-editor-pane {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    padding: 12px 14px;
    gap: 10px;
  }
  .preserved-draft-pane {
    flex: 1;
    min-height: 0;
    overflow: auto;
    display: flex;
    flex-direction: column;
    padding: 12px 14px;
    gap: 12px;
  }
  .preserved-draft-field {
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .preserved-draft-field-grow {
    flex: 1;
    min-height: 160px;
  }
  .preserved-draft-label {
    font-size: 12px;
    font-weight: 600;
    color: var(--muted);
  }
  .preserved-draft-input {
    width: 100%;
    box-sizing: border-box;
    padding: 7px 10px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: var(--data-font-size, 13px);
  }
  .preserved-draft-textarea {
    box-sizing: border-box;
  }
  .detached-draft-panel {
    flex: none;
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 8px 14px 10px;
    background: #19222c;
    border-bottom: 1px solid #2e3844;
    max-height: 220px;
    overflow: auto;
  }
  .detached-draft-notice {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }
  .detached-draft-notice span {
    font-size: 12px;
    color: #ffd791;
  }
  .detached-draft-fields {
    display: flex;
    flex-wrap: wrap;
    gap: 10px;
  }
  .detached-draft-field {
    flex: 1 1 220px;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }
  .detached-draft-textarea {
    flex: none;
    min-height: 68px;
    box-sizing: border-box;
    padding: 7px 10px;
  }
  .string-textarea {
    flex: 1;
    min-height: 120px;
    width: 100%;
    resize: none;
    padding: 12px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: var(--data-font-size, 13px);
    line-height: 1.55;
    color: var(--text);
    background: var(--field);
    border: 1px solid var(--control-line);
    border-radius: 7px;
  }
  .string-textarea:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .string-actions {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--gap);
  }
  .dirty-pill {
    margin-right: auto;
    font-size: 11px;
    font-weight: 700;
    padding: 2px 8px;
    border-radius: 999px;
    background: #332713;
    border: 1px solid #7d5b20;
    color: #ffd98f;
  }
  .type-pill {
    flex: none;
    min-width: 34px;
    text-align: center;
    font-size: 10px;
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
  .notice {
    padding: 16px;
    margin: 0;
  }
  .error-box {
    padding: 11px 13px;
    border-radius: 8px;
    background: #2b1619;
    border: 1px solid #6e2d35;
  }
  .result-error {
    margin: 14px;
    overflow: auto;
    min-height: 0;
  }
  .result-error.inline-banner-error {
    flex: none;
    margin: 0;
    border-radius: 0;
    border-width: 0 0 1px 0;
    max-height: 140px;
  }
  .error-header {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--gap);
  }
  .error-kind {
    font-size: 12px;
    font-weight: 700;
    color: #ffadb4;
  }
  .error-code {
    font:
      11px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 4px;
    background: #441e24;
    border: 1px solid #7d3640;
    color: #ffd7db;
  }
  .error-message {
    margin: 6px 0 0;
    color: #ffd5d9;
    font-size: 13px;
    overflow-wrap: anywhere;
  }
  .truncated-banner {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 6px;
    padding: 9px 14px;
    background: #2b2314;
    border-bottom: 1px solid #664c1f;
    font-size: var(--ui);
  }
  .truncated-banner strong {
    color: #ffd791;
    font-weight: 700;
  }
  .truncated-banner span {
    color: #efd4a5;
  }
  .table-scroll,
  .value-scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
    contain: layout style;
  }
  .value-pre {
    margin: 0;
    padding: 14px 16px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: var(--data-font-size, 13px);
    line-height: 1.55;
    color: var(--text);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  table {
    border-spacing: 0;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: var(--data-font-size, 13px);
    width: auto;
    min-width: 100%;
  }
  th,
  td {
    box-sizing: border-box;
    border: solid var(--line);
    border-width: 0 1px 1px 0;
    text-align: left;
    padding: 7px 11px;
    font-size: var(--data-font-size, 13px);
    white-space: nowrap;
    vertical-align: middle;
  }
  td {
    max-width: 340px;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  tr.virtual-spacer td {
    padding: 0;
    border: 0;
    max-width: none;
    pointer-events: none;
  }
  .cell-inner {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    max-width: 100%;
    min-width: 0;
    overflow: hidden;
  }
  .cell-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .cell-size-pill {
    flex: none;
    font-size: 10px;
    font-weight: 600;
    padding: 0 5px;
    border-radius: 999px;
    background: #1f2b38;
    border: 1px solid #35475a;
    color: #8fb4d8;
    line-height: 1.4;
  }
  th {
    position: sticky;
    top: 0;
    background: #252b31;
    z-index: 1;
  }
  th.resizable-th {
    padding-right: 16px;
    overflow: hidden;
  }
  .redis-col-label {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .col-resizer {
    position: absolute;
    top: 0;
    right: 0;
    width: 7px;
    height: 100%;
    padding: 0;
    margin: 0;
    border: none;
    border-radius: 0;
    background: transparent;
    cursor: col-resize;
    z-index: 3;
    touch-action: none;
    user-select: none;
  }
  .col-resizer:enabled:hover {
    filter: none;
  }
  .col-resizer:focus-visible {
    outline: none;
  }
  .col-resizer::after {
    content: '';
    position: absolute;
    top: 4px;
    bottom: 4px;
    right: 1px;
    width: 2px;
    border-radius: 1px;
    background: transparent;
    transition: background 120ms ease;
  }
  .col-resizer:focus-visible::after,
  .col-resizer:hover::after,
  .col-resizer.resizing::after {
    background: var(--accent-blue, #4da3ff);
  }
  .actions-th,
  .actions-td {
    width: 1%;
    max-width: none;
    overflow: visible;
    white-space: nowrap;
  }
  .row-actions-group {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .row-btn {
    padding: 2px 8px;
    font-size: var(--small);
  }
  .row-btn.danger:enabled:hover {
    background: #4d2228;
    border-color: #843b45;
    color: #ffd7dc;
  }
  .null-cell {
    color: #8b98a6;
    font-style: italic;
  }
  .results-bar-right,
  .export-menu-group {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex: none;
  }
  .dropdown-wrap {
    position: relative;
  }
  .dropdown-btn {
    white-space: nowrap;
  }
  .dropdown-menu {
    position: absolute;
    right: 0;
    top: calc(100% + 4px);
    z-index: 30;
    min-width: 158px;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 4px;
    border-radius: 7px;
    background: #1b222a;
    border: 1px solid #3f5062;
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.55);
  }
  .dropdown-menu button {
    width: 100%;
    text-align: left;
    border: none;
    border-radius: 5px;
    background: transparent;
    color: var(--text);
    padding: 6px 9px;
    font-size: 12px;
    white-space: nowrap;
  }
  .dropdown-menu button:enabled:hover {
    background: #27374a;
    filter: none;
  }
  .export-notice {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 6px 14px;
    font-size: 12px;
    background: #142a22;
    border-bottom: 1px solid #295f4a;
  }
  .export-notice span {
    color: #9be8c7;
    font-weight: 600;
  }
  .export-notice.error {
    background: #2b1619;
    border-bottom-color: #6e2d35;
  }
  .export-notice.error span {
    color: #ffb8bf;
  }
  @container (max-width: 740px) {
    .shortcut {
      display: none;
    }
    .preview-bar {
      flex-wrap: wrap;
      padding: 7px 10px;
      gap: 6px;
    }
    .preview-article {
      grid-template-rows: auto minmax(0, 1fr);
    }
  }
</style>
