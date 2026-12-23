<script>
  import ExecutionTarget from './ExecutionTarget.svelte';
  import { onDestroy, tick } from 'svelte';
  import { loadAce } from './aceLoader.js';
  import { locale, t } from './i18n.js';
  import {
    buildPgTableChangesInput,
    countPgDirtyChanges,
    errorLabel,
    formatErrorCode,
    invokeTauri,
    isMacPlatform,
    normalizeError,
    resolveFkNavigationTargets,
  } from './ipc.js';
  import {
    buildExportFilename,
    copyTextToClipboard,
    formatCsv,
    formatJson,
    formatMarkdown,
    formatRowJson,
    formatRowTsv,
    formatSqlInsert,
    formatTsv,
  } from './exportFormat.js';
  import {
    applyPickerValueToPgString,
    detectPgEditorKind,
    formatByteSize,
    formatCellDisplay,
    formatNowForPgKind,
    getUtf8ByteLength,
    isLongOrMultilineText,
    isPgTemporalKind,
    isPgTextColumnType,
    isPgTimeWithTz,
    normalizePgBoolean,
    parsePgDateTimeForPicker,
    validateAndFormatJson,
  } from './pgTypeEditor.js';

  export let session;
  export let tab;
  export let editorFontSize = 15;
  export let ddlFontSize = 14;
  export let dataFontSize = 13;
  export let modalOpen = false;
  export let connectionBusy = false;
  export let onUpdateTab;
  export let onUpdateTabSilent = null;
  export let onExecuteQuery;
  export let onRefreshPreview;
  export let onQueryTableData;
  export let onLoadDdl;
  export let onApplyTableChanges;
  export let onNavigateRelation;
  export let onOpenPreviewInSqlTab;
  export let onOpenDdlInSqlTab;
  export let onReconnect;
  export let onEditorOverlayChange = null;

  const FILTER_OPS = [
    'contains',
    'equals',
    'not_equals',
    'starts_with',
    'ends_with',
    'gt',
    'gte',
    'lt',
    'lte',
    'is_null',
    'is_not_null',
  ];

  const isMac = isMacPlatform();
  const tabId = tab.id;
  const MIN_COL_WIDTH = 64;
  const MAX_COL_WIDTH = 1200;
  let editor = null;
  let ddlEditor = null;
  let jsonAceEditor = null;
  let usePlainJsonEditor = false;
  let editorContainer = null;
  let tableScrollEl = null;
  let dataTableEl = null;
  let queryScrollEl = null;
  let queryTableEl = null;
  let fkNavListEl = null;
  let textModalTextareaEl = null;

  // Virtual scrolling state for Data Viewer & Query Result tables (keeps DOM ~45 rows even at 5,000 rows).
  const VIRTUAL_ROW_THRESHOLD = 60;
  const VIRTUAL_OVERSCAN = 12;
  let dataScrollTop = 0;
  let dataViewportHeight = 640;
  let dataScrollRaf = null;
  let queryScrollTop = 0;
  let queryViewportHeight = 640;
  let queryScrollRaf = null;
  $: virtualRowHeight = Math.max(28, Math.round(dataFontSize * 1.45 + 15));

  function handleDataScroll(event) {
    const el = event.currentTarget;
    if (dataScrollRaf !== null) return;
    dataScrollRaf = requestAnimationFrame(() => {
      dataScrollRaf = null;
      if (el) dataScrollTop = el.scrollTop;
    });
  }

  function handleQueryScroll(event) {
    const el = event.currentTarget;
    if (queryScrollRaf !== null) return;
    queryScrollRaf = requestAnimationFrame(() => {
      queryScrollRaf = null;
      if (el) queryScrollTop = el.scrollTop;
    });
  }

  function observeDataViewport(node) {
    tableScrollEl = node;
    if (node.clientHeight > 0) dataViewportHeight = node.clientHeight;
    let observer = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        if (node.clientHeight > 0) dataViewportHeight = node.clientHeight;
      });
      observer.observe(node);
    }
    return {
      destroy() {
        observer?.disconnect();
        if (tableScrollEl === node) tableScrollEl = null;
      },
    };
  }

  function observeQueryViewport(node) {
    queryScrollEl = node;
    if (node.clientHeight > 0) queryViewportHeight = node.clientHeight;
    let observer = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        if (node.clientHeight > 0) queryViewportHeight = node.clientHeight;
      });
      observer.observe(node);
    }
    return {
      destroy() {
        observer?.disconnect();
        if (queryScrollEl === node) queryScrollEl = null;
      },
    };
  }

  $: if (editor) {
    editor.setFontSize(editorFontSize);
    editor.resize();
  }
  $: if (ddlEditor) {
    ddlEditor.setFontSize(ddlFontSize);
    ddlEditor.resize();
  }
  $: if (jsonAceEditor) {
    jsonAceEditor.setFontSize(editorFontSize);
    jsonAceEditor.resize();
  }

  // Spreadsheet selection & editing state
  let selectedCell = null; // { kind: 'existing', rowId, colIndex } | { kind: 'insert', tempId, colIndex }
  let editingCell = null;
  let moreOpen = false;
  let editingText = '';
  let insertCounter = 0;
  let filterCounter = 0;
  let lastAutoFocusTableRef = null;
  let lastAppliedFocusNonce = 0;

  // Smart editor state (temporal popover & JSON modal)
  let temporalPickerVal = '';
  let temporalAnchorRaw = '';
  let temporalPos = { left: 24, top: 80 };
  let jsonDraftText = '';
  let jsonInitialPretty = '';
  let jsonInitialRaw = '';
  let jsonInitialSpecial = null;
  let jsonModalSpecial = null; // null | 'null' | 'default'
  let textModalDraft = '';
  let textModalSpecial = null; // null | 'null' | 'default'

  // Export & copy dropdown menus + feedback toast
  let openExportMenu = null; // 'copy' | 'export' | null
  let exportMenuHostEl = null;
  let exportNotice = null; // { message: string, error?: boolean }
  let exportNoticeTimer = null;

  // Data viewer query toolbar drafts (synced from tab)
  let limitDraft = String(tab.limit ?? 100);
  let syncedLimit = tab.limit ?? 100;
  let quickFilterDraft = tab.quickFilter ?? '';
  let syncedQuickFilter = tab.quickFilter ?? '';
  let filterOpen = false;
  let filterCol = '';
  let filterOp = 'contains';
  let filterVal = '';

  // PK/FK navigation hint & chooser popover
  let fkHint = null; // messageKey
  let fkNavChoices = null; // Array<resolvedLink> | null
  let fkNavFilter = '';
  let fkNavIndex = 0;

  // DDL copy state
  let ddlCopied = false;
  let ddlCopyTimer = null;

  // Column width resizing & pointer-event column reordering state
  const COL_REORDER_THRESHOLD = 6;
  let resizingCol = null; // { colIndex, startX, startWidth, currentWidth, moved } | null
  let justResized = false;
  let justResizedTimer = null;
  let draggingColIndex = null;
  let dropTargetCol = null; // { colIndex, position: 'before' | 'after' } | null
  let colDragGhost = null; // { label, x, y } | null
  let justReordered = false;
  let justReorderedTimer = null;
  let activeResizeCleanup = null;
  let activeReorderCleanup = null;

  $: lang = $locale;
  $: refreshTitle = t(lang, 'pg.refresh') + (isMac ? ' (⌘ R)' : ' (Ctrl R)');
  $: cellSelectHint = t(lang, 'pg.cellSelectHint');
  $: cellSelectReadOnlyHint = t(lang, 'pg.cellSelectReadOnlyHint');
  $: emptyStringLabel = t(lang, 'pg.emptyStringLabel');
  $: defaultValueLabel = t(lang, 'pg.defaultValueLabel');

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

  function markJustResized() {
    justResized = true;
    if (justResizedTimer) clearTimeout(justResizedTimer);
    justResizedTimer = setTimeout(() => {
      justResized = false;
      justResizedTimer = null;
    }, 300);
  }

  function markJustReordered() {
    justReordered = true;
    if (justReorderedTimer) clearTimeout(justReorderedTimer);
    justReorderedTimer = setTimeout(() => {
      justReordered = false;
      justReorderedTimer = null;
    }, 300);
  }

  function cleanupColumnResize() {
    if (activeResizeCleanup) {
      activeResizeCleanup();
      activeResizeCleanup = null;
    }
    resizingCol = null;
  }

  function cleanupColumnReorder() {
    if (activeReorderCleanup) {
      activeReorderCleanup();
      activeReorderCleanup = null;
    }
    draggingColIndex = null;
    dropTargetCol = null;
    colDragGhost = null;
  }

  function resolveDisplayColIndices(colCount, storedOrder, sigMatches) {
    if (colCount <= 0) return [];
    if (sigMatches && Array.isArray(storedOrder) && storedOrder.length === colCount) {
      const seen = new Set();
      let valid = true;
      for (const idx of storedOrder) {
        if (!Number.isInteger(idx) || idx < 0 || idx >= colCount || seen.has(idx)) {
          valid = false;
          break;
        }
        seen.add(idx);
      }
      if (valid) return storedOrder;
    }
    return Array.from({ length: colCount }, (_, i) => i);
  }

  onDestroy(() => {
    cleanupColumnResize();
    cleanupColumnReorder();
    if (dataScrollRaf !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(dataScrollRaf);
      dataScrollRaf = null;
    }
    if (queryScrollRaf !== null && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(queryScrollRaf);
      queryScrollRaf = null;
    }
    if (justResizedTimer) {
      clearTimeout(justResizedTimer);
      justResizedTimer = null;
    }
    if (justReorderedTimer) {
      clearTimeout(justReorderedTimer);
      justReorderedTimer = null;
    }
    if (ddlCopyTimer) {
      clearTimeout(ddlCopyTimer);
      ddlCopyTimer = null;
    }
    if (exportNoticeTimer) {
      clearTimeout(exportNoticeTimer);
      exportNoticeTimer = null;
    }
    onEditorOverlayChange?.(false);
  });

  const isViewKind = kind => kind === 'view' || kind === 'materialized_view';
  const kindBadge = kind => {
    if (kind === 'view') return 'V';
    if (kind === 'materialized_view') return 'MV';
    if (kind === 'foreign_table') return 'FT';
    return 'T';
  };

  function kindLabel(kind, currentLang) {
    if (kind === 'view') return t(currentLang, 'pg.kind.view');
    if (kind === 'materialized_view') return t(currentLang, 'pg.kind.materialized_view');
    if (kind === 'foreign_table') return t(currentLang, 'pg.kind.foreign_table');
    return t(currentLang, 'pg.kind.table');
  }

  function formatSource(currentTab, currentLang) {
    if (currentTab.type === 'pg-preview') {
      return t(currentLang, 'pg.sourceRelation', {
        schema: currentTab.schema,
        name: currentTab.name,
        kind: kindLabel(currentTab.kind, currentLang),
      });
    }
    const sourceMeta = currentTab.sourceMeta;
    if (sourceMeta?.type === 'selection') return t(currentLang, 'pg.sourceSelection');
    return t(currentLang, 'pg.sourceQuery');
  }

  function formatRowsStats(res, ms, currentLang) {
    if (res.columns.length) {
      if (res.truncated) {
        return res.count > res.rows.length
          ? t(currentLang, 'pg.statsTruncatedOf', { shown: res.rows.length, total: res.count, ms })
          : t(currentLang, 'pg.statsTruncatedPlus', { shown: res.rows.length, ms });
      }
      const rowCount = Math.max(res.count, res.rows.length);
      if (currentLang === 'en' && rowCount === 1) {
        return t(currentLang, 'pg.statsRowsOne', { ms });
      }
      return t(currentLang, 'pg.statsRows', { count: rowCount, ms });
    }
    if (currentLang === 'en' && res.count === 1) {
      return t(currentLang, 'pg.statsAffectedOne', { ms });
    }
    return t(currentLang, 'pg.statsAffected', { count: res.count, ms });
  }

  function formatTableDataStats(data, ms, currentLang) {
    if (!data) return '';
    const shown = (data.rows || []).length;
    if (data.truncated) {
      return t(currentLang, 'pg.statsTruncatedPlus', { shown, ms });
    }
    if (currentLang === 'en' && shown === 1) {
      return t(currentLang, 'pg.statsRowsOne', { ms });
    }
    return t(currentLang, 'pg.statsRows', { count: shown, ms });
  }

  $: isPreview = tab.type === 'pg-preview';
  $: viewMode = isPreview && tab.viewMode === 'ddl' ? 'ddl' : 'data';
  $: sessionLost = Boolean(session.sessionLost);
  $: tabBusy = tab.busy || '';
  $: sessionBusy = session.busy || '';
  $: activeBusy = tabBusy || (sessionBusy === 'switch_database' || sessionBusy === 'disconnect' ? sessionBusy : '');
  $: error = tab.error || null;
  $: result = tab.result || null;
  $: elapsed = tab.elapsed || 0;
  $: tableData = tab.tableData || null;
  $: effectiveLimit = tableData?.limit ?? tab.limit ?? 100;
  $: activeFilters = tab.filters || [];
  $: activeSort = tab.sort || [];
  $: dataElapsed = tab.dataElapsed || 0;
  $: dataError = tab.dataError || null;
  $: ddlData = tab.ddlData || null;
  $: ddlElapsed = tab.ddlElapsed || 0;
  $: ddlError = tab.ddlError || null;
  $: stagedUpdates = tab.stagedUpdates || {};
  $: stagedDeletes = tab.stagedDeletes || [];
  $: stagedInserts = tab.stagedInserts || [];
  $: deletedSet = new Set(stagedDeletes);
  $: dirtyCount = isPreview ? countPgDirtyChanges(tableData, stagedUpdates, stagedDeletes, stagedInserts) : 0;
  $: queryControlsDisabled = Boolean(activeBusy) || sessionLost || dirtyCount > 0;
  $: saveMessage = tab.saveMessage || null;
  $: sourceLabel = formatSource(tab, lang);
  $: filterOpNeedsValue = filterOp !== 'is_null' && filterOp !== 'is_not_null';
  $: availableSortColumns = (tableData?.columns || []).filter(c => !activeSort.some(s => s.column === c.name));
  $: canExportPreview = Boolean(isPreview && viewMode === 'data' && tableData?.columns?.length > 0 && !activeBusy);
  $: canExportQuery = Boolean(!isPreview && !error && result?.columns?.length > 0 && !activeBusy);
  $: activeColumnNames = isPreview
    ? (tableData?.columns || []).map(c => c.name)
    : (result?.columns || []).map(c => String(c));
  $: columnSignature = activeColumnNames.length > 0 ? JSON.stringify(activeColumnNames) : '';
  $: columnSigMatches = !tab.columnSignature || !columnSignature || tab.columnSignature === columnSignature;
  $: if (columnSignature && tab.columnSignature && tab.columnSignature !== columnSignature) {
    cleanupColumnResize();
    cleanupColumnReorder();
    onUpdateTab(tabId, { columnWidths: {}, columnOrder: null, columnSignature });
  }
  $: if (isPreview && viewMode !== 'data') {
    if (activeResizeCleanup || resizingCol) cleanupColumnResize();
    if (activeReorderCleanup || draggingColIndex !== null || dropTargetCol !== null || colDragGhost !== null) {
      cleanupColumnReorder();
    }
  }
  $: persistedColumnWidths = columnSigMatches && tab.columnWidths ? tab.columnWidths : {};
  $: tableColWidthCss = buildTableColWidthStyle(persistedColumnWidths);
  $: displayColIndices = resolveDisplayColIndices(activeColumnNames.length, tab.columnOrder, columnSigMatches);
  $: hasCustomColumnOrder = displayColIndices.some((origIdx, visIdx) => origIdx !== visIdx);
  $: hasCustomColumnWidths = Object.keys(persistedColumnWidths).length > 0 || Boolean(resizingCol);
  $: hasCustomColumns = hasCustomColumnOrder || hasCustomColumnWidths;
  $: isJsonModalOpen = Boolean(editingCell && editingCell.editorKind === 'json');
  $: isLongTextModalOpen = Boolean(editingCell && editingCell.editorKind === 'longtext');
  $: isTemporalPopoverOpen = Boolean(editingCell && isPgTemporalKind(editingCell.editorKind));
  $: hasEditorOverlay = isJsonModalOpen || isLongTextModalOpen || isTemporalPopoverOpen;
  $: onEditorOverlayChange?.(hasEditorOverlay);

  // Guard heavy derived structures by reference equality to bypass Svelte 4 `safe_not_equal`
  // recomputation whenever unrelated tab properties change.
  let prevTableDataRef = null;
  let colEditorKinds = [];
  let rowById = new Map();
  let rowIndexById = new Map();
  let dataRowDisplayCache = [];
  $: if (tableData !== prevTableDataRef) {
    prevTableDataRef = tableData;
    const cols = tableData?.columns || [];
    const rows = tableData?.rows || [];
    colEditorKinds = cols.map(c => detectPgEditorKind(c.typeName));
    const nextById = new Map();
    const nextIdxById = new Map();
    for (let i = 0; i < rows.length; i += 1) {
      nextById.set(rows[i].rowId, rows[i]);
      nextIdxById.set(rows[i].rowId, i);
    }
    rowById = nextById;
    rowIndexById = nextIdxById;
    dataRowDisplayCache = new Array(rows.length);
    if (tableScrollEl && rows.length === 0) {
      dataScrollTop = 0;
    }
  }

  let prevResultRef = null;
  let queryRowDisplayCache = [];
  $: if (result !== prevResultRef) {
    prevResultRef = result;
    const rows = result?.rows || [];
    queryRowDisplayCache = new Array(rows.length);
    if (queryScrollEl) {
      queryScrollEl.scrollTop = 0;
      queryScrollTop = 0;
    }
  }

  function getDataRowDisplay(rowIndex, row) {
    let cached = dataRowDisplayCache[rowIndex];
    if (cached) return cached;
    const cols = tableData?.columns || [];
    const kinds = colEditorKinds;
    const len = cols.length;
    cached = new Array(len);
    for (let colIdx = 0; colIdx < len; colIdx += 1) {
      const raw = row.cells[colIdx];
      if (raw === null || raw === undefined) {
        cached[colIdx] = { kind: 'null', text: '', truncated: false, sizeLabel: '', boolNorm: null, empty: false };
      } else {
        const str = typeof raw === 'string' ? raw : String(raw);
        if (str === '') {
          cached[colIdx] = { kind: 'value', text: '', truncated: false, sizeLabel: '', boolNorm: null, empty: true };
        } else if (kinds[colIdx] === 'boolean') {
          cached[colIdx] = {
            kind: 'value',
            text: str,
            truncated: false,
            sizeLabel: '',
            boolNorm: normalizePgBoolean(str),
            empty: false,
          };
        } else {
          const disp = formatCellDisplay(str);
          cached[colIdx] = { kind: 'value', ...disp, boolNorm: null, empty: false };
        }
      }
    }
    dataRowDisplayCache[rowIndex] = cached;
    return cached;
  }

  function getQueryRowDisplay(rowIndex, rawRow) {
    let cached = queryRowDisplayCache[rowIndex];
    if (cached) return cached;
    const arr = Array.isArray(rawRow) ? rawRow : [];
    const len = arr.length;
    cached = new Array(len);
    for (let i = 0; i < len; i += 1) {
      const cell = arr[i];
      cached[i] = cell === null || cell === undefined ? null : formatCellDisplay(cell);
    }
    queryRowDisplayCache[rowIndex] = cached;
    return cached;
  }

  // Row virtualization window for Data Viewer
  $: totalDataRows = (tableData?.rows || []).length;
  $: dataVirtualized = totalDataRows > VIRTUAL_ROW_THRESHOLD;
  $: visibleDataStart = dataVirtualized
    ? Math.max(0, Math.floor(Math.max(0, dataScrollTop - stagedInserts.length * virtualRowHeight) / virtualRowHeight) - VIRTUAL_OVERSCAN)
    : 0;
  $: visibleDataEnd = dataVirtualized
    ? Math.min(
        totalDataRows,
        Math.ceil((Math.max(0, dataScrollTop - stagedInserts.length * virtualRowHeight) + dataViewportHeight) / virtualRowHeight) +
          VIRTUAL_OVERSCAN
      )
    : totalDataRows;
  $: visibleDataRows = (() => {
    const rows = tableData?.rows || [];
    const start = visibleDataStart;
    const end = visibleDataEnd;
    const out = new Array(Math.max(0, end - start));
    for (let i = start; i < end; i += 1) {
      out[i - start] = { row: rows[i], rowIndex: i };
    }
    return out;
  })();
  $: dataTopPad = dataVirtualized ? visibleDataStart * virtualRowHeight : 0;
  $: dataBottomPad = dataVirtualized ? Math.max(0, (totalDataRows - visibleDataEnd) * virtualRowHeight) : 0;
  $: dataColSpan = displayColIndices.length + (tableData?.editable ? 1 : 0);

  // Row virtualization window for SQL Query Result table
  $: totalQueryRows = (result?.rows || []).length;
  $: queryVirtualized = totalQueryRows > VIRTUAL_ROW_THRESHOLD;
  $: visibleQueryStart = queryVirtualized
    ? Math.max(0, Math.floor(queryScrollTop / virtualRowHeight) - VIRTUAL_OVERSCAN)
    : 0;
  $: visibleQueryEnd = queryVirtualized
    ? Math.min(totalQueryRows, Math.ceil((queryScrollTop + queryViewportHeight) / virtualRowHeight) + VIRTUAL_OVERSCAN)
    : totalQueryRows;
  $: visibleQueryRows = (() => {
    const rows = result?.rows || [];
    const start = visibleQueryStart;
    const end = visibleQueryEnd;
    const out = new Array(Math.max(0, end - start));
    for (let i = start; i < end; i += 1) {
      out[i - start] = { rawRow: rows[i], rowIndex: i };
    }
    return out;
  })();
  $: queryTopPad = queryVirtualized ? visibleQueryStart * virtualRowHeight : 0;
  $: queryBottomPad = queryVirtualized ? Math.max(0, (totalQueryRows - visibleQueryEnd) * virtualRowHeight) : 0;

  $: jsonValidation =
    isJsonModalOpen && jsonModalSpecial === null ? validateAndFormatJson(jsonDraftText) : null;
  $: jsonCanApply = isJsonModalOpen && (jsonModalSpecial !== null || Boolean(jsonValidation?.valid));
  $: editingCurrentCell = (() => {
    if (!editingCell || !tableData) return null;
    if (editingCell.kind === 'insert') {
      const ins = stagedInserts.find(item => item.tempId === editingCell.tempId);
      return ins?.values?.[editingCell.colName] || { kind: 'null' };
    }
    const row = rowById.get(editingCell.rowId);
    if (!row) return null;
    return effectiveExistingCell(row, editingCell.colName, editingCell.colIndex, stagedUpdates);
  })();

  $: if ((tab.limit ?? 100) !== syncedLimit) {
    syncedLimit = tab.limit ?? 100;
    limitDraft = String(syncedLimit);
  }
  $: if ((tab.quickFilter ?? '') !== syncedQuickFilter) {
    syncedQuickFilter = tab.quickFilter ?? '';
    quickFilterDraft = syncedQuickFilter;
  }
  $: if (tableData?.columns?.length && !tableData.columns.some(c => c.name === filterCol)) {
    filterCol = tableData.columns[0].name;
  }
  $: if (selectedCell && tableData) {
    const colCount = (tableData.columns || []).length;
    const validCol = selectedCell.colIndex >= 0 && selectedCell.colIndex < colCount;
    const validRow =
      selectedCell.kind === 'insert'
        ? stagedInserts.some(ins => ins.tempId === selectedCell.tempId)
        : rowById.has(selectedCell.rowId);
    if (!validCol || !validRow) {
      selectedCell = null;
    }
  }
  $: if (
    isPreview &&
    viewMode === 'data' &&
    !modalOpen &&
    !activeBusy &&
    tableData &&
    (tableData.rows || []).length > 0 &&
    (tableData !== lastAutoFocusTableRef || (tab.focusNonce || 0) !== lastAppliedFocusNonce)
  ) {
    const isNewJump = (tab.focusNonce || 0) !== lastAppliedFocusNonce;
    lastAutoFocusTableRef = tableData;
    lastAppliedFocusNonce = tab.focusNonce || 0;
    if (isNewJump || !selectedCell) {
      const preferredCol = tab.focusColumn || tab.filters?.[0]?.column || null;
      const preferredIdx = preferredCol ? (tableData.columns || []).findIndex(c => c.name === preferredCol) : -1;
      const colIndex = preferredIdx >= 0 ? preferredIdx : 0;
      selectedCell = { kind: 'existing', rowId: tableData.rows[0].rowId, colIndex };
      focusSelectedCell(true);
    }
  }
  $: filteredFkNavChoices = (() => {
    if (!fkNavChoices) return [];
    const q = fkNavFilter.trim().toLowerCase();
    if (!q) return fkNavChoices;
    return fkNavChoices.filter(link => {
      const hay = [
        `${link.targetSchema}.${link.targetTable}`,
        link.constraintName || '',
        ...(link.localColumns || []),
        ...(link.targetColumns || []),
      ]
        .join(' ')
        .toLowerCase();
      return hay.includes(q);
    });
  })();
  $: if (fkNavChoices) {
    if (filteredFkNavChoices.length === 0) {
      fkNavIndex = 0;
    } else if (fkNavIndex >= filteredFkNavChoices.length) {
      fkNavIndex = 0;
    }
  }

  function mountEditor(node) {
    editorContainer = node;
    let destroyed = false;
    let instance = null;
    let resizeObserver = null;
    let resizeRaf = null;

    loadAce('pgsql').then(ace => {
      if (destroyed) return;
      instance = ace.edit(node, {
        theme: 'ace/theme/tomorrow_night',
        mode: 'ace/mode/pgsql',
        fontSize: editorFontSize,
        showPrintMargin: false,
        useWorker: false,
        value: tab.editorSql || '',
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
      // Silent draft sync: zero Svelte reactivity cascade across WorkbenchShell / grids per keystroke.
      instance.session.on('change', () => {
        (onUpdateTabSilent || onUpdateTab)(tabId, { editorSql: instance.getValue() });
      });
      instance.commands.addCommand({
        name: 'runSql',
        bindKey: { win: 'Ctrl-Enter', mac: 'Command-Enter' },
        exec: () => runQuery(),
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
          const latestSql = instance.getValue();
          const latestSelection = instance.selection.getRange();
          (onUpdateTabSilent || onUpdateTab)(tabId, { editorSql: latestSql, editorSelection: latestSelection });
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

  function mountDdlEditor(node, initialValue) {
    let destroyed = false;
    let instance = null;
    let pendingText = typeof initialValue === 'string' ? initialValue : '';
    let rafId = null;
    let resizeObserver = null;
    let resizeRaf = null;

    const applyText = nextText => {
      if (!instance) return;
      const text = typeof nextText === 'string' ? nextText : '';
      instance.session.setValue(text);
      instance.clearSelection();
      instance.moveCursorTo(0, 0);
      instance.resize(true);
      instance.renderer.updateFull(true);
    };

    loadAce('pgsql').then(ace => {
      if (destroyed) return;
      instance = ace.edit(node, {
        theme: 'ace/theme/tomorrow_night',
        mode: 'ace/mode/pgsql',
        fontSize: ddlFontSize,
        showPrintMargin: false,
        useWorker: false,
      });
      ddlEditor = instance;
      instance.renderer.setScrollMargin(14, 14);
      applyText(pendingText);
      instance.setReadOnly(true);
      instance.setHighlightActiveLine(false);
      instance.setOption('highlightGutterLine', false);
      if (isMac) {
        instance.commands.bindKey('Ctrl-Left|Ctrl-Right|Ctrl-Up|Ctrl-Down', null);
      }
      if (typeof requestAnimationFrame === 'function') {
        rafId = requestAnimationFrame(() => {
          rafId = null;
          if (!destroyed && instance) {
            instance.resize(true);
            instance.renderer.updateFull(true);
          }
        });
      }
      if (typeof ResizeObserver !== 'undefined') {
        resizeObserver = new ResizeObserver(() => {
          if (destroyed || resizeRaf !== null) return;
          resizeRaf = requestAnimationFrame(() => {
            resizeRaf = null;
            if (!destroyed && instance) instance.resize(true);
          });
        });
        resizeObserver.observe(node);
      }
    });

    return {
      update: nextValue => {
        const text = typeof nextValue === 'string' ? nextValue : '';
        pendingText = text;
        if (instance && instance.getValue() !== text) {
          applyText(text);
        }
      },
      destroy: () => {
        destroyed = true;
        if (rafId !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(rafId);
        }
        if (resizeRaf !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(resizeRaf);
        }
        resizeObserver?.disconnect();
        if (instance) {
          if (ddlEditor === instance) {
            ddlEditor = null;
          }
          instance.destroy();
        }
      },
    };
  }

  function focusOnMount(node) {
    node.focus();
    if (typeof node.select === 'function') {
      node.select();
    }
    return {};
  }

  function mountJsonEditor(node) {
    let destroyed = false;
    let instance = null;
    let resizeObserver = null;
    let resizeRaf = null;

    loadAce('json').then(ace => {
      if (destroyed) return;
      instance = ace.edit(node, {
        theme: 'ace/theme/tomorrow_night',
        mode: 'ace/mode/json',
        fontSize: editorFontSize,
        tabSize: 2,
        useSoftTabs: true,
        showPrintMargin: false,
        useWorker: false,
        value: jsonDraftText || '',
      });
      instance.renderer.setScrollMargin(10, 10);
      instance.session.on('change', () => {
        const next = instance.getValue();
        if (next !== jsonDraftText) {
          jsonDraftText = next;
          if (jsonModalSpecial !== null && next !== '') {
            jsonModalSpecial = null;
          }
        }
      });
      instance.commands.addCommand({
        name: 'applyJsonCell',
        bindKey: { win: 'Ctrl-Enter', mac: 'Command-Enter' },
        exec: () => applyJsonModal(),
      });
      if (isMac) {
        instance.commands.bindKey('Ctrl-Left|Ctrl-Right|Ctrl-Up|Ctrl-Down', null);
      }
      instance.focus();
      instance.moveCursorTo(0, 0);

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
      jsonAceEditor = instance;
    }).catch(error => {
      if (destroyed) return;
      console.warn('Unable to initialize Ace JSON editor', error);
      usePlainJsonEditor = true;
    });

    return {
      destroy: () => {
        destroyed = true;
        if (resizeRaf !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(resizeRaf);
        }
        resizeObserver?.disconnect();
        if (instance) {
          if (jsonAceEditor === instance) {
            jsonAceEditor = null;
          }
          instance.destroy();
        }
      },
    };
  }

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

  function getExportDataset() {
    if (isPreview) {
      if (!tableData?.columns?.length) return null;
      const cols = tableData.columns;
      const order = displayColIndices.length === cols.length ? displayColIndices : cols.map((_, i) => i);
      const columnNames = order.map(idx => cols[idx].name);
      const columnTypes = order.map(idx => cols[idx].typeName);
      const rows = [];
      for (const ins of stagedInserts) {
        rows.push(
          order.map(idx => {
            const col = cols[idx];
            if (!col.editable) return null;
            const c = ins.values?.[col.name] || { kind: 'null' };
            return c.kind === 'value' ? c.value : null;
          })
        );
      }
      for (const row of tableData.rows || []) {
        if (deletedSet.has(row.rowId)) continue;
        rows.push(
          order.map(idx => {
            const col = cols[idx];
            const c = effectiveExistingCell(row, col.name, idx, stagedUpdates);
            return c.kind === 'null' ? null : c.value;
          })
        );
      }
      const baseName = tab.schema && tab.schema !== 'public' ? `${tab.schema}_${tab.name}` : tab.name || 'table';
      return {
        columns: columnNames,
        rows,
        truncated: Boolean(tableData.truncated),
        sqlOptions: { schema: tab.schema, table: tab.name, columnTypes },
        baseName,
      };
    }
    if (!result?.columns?.length) return null;
    const order =
      displayColIndices.length === result.columns.length ? displayColIndices : result.columns.map((_, i) => i);
    return {
      columns: order.map(idx => result.columns[idx]),
      rows: (result.rows || []).map(row => order.map(idx => (Array.isArray(row) ? row[idx] : null))),
      truncated: Boolean(result.truncated),
      sqlOptions: { table: 'query_result' },
      baseName: 'query_result',
    };
  }

  function getSelectedCellAndRow() {
    if (!isPreview || !selectedCell || !tableData?.columns?.length) return null;
    const cols = tableData.columns;
    const col = cols[selectedCell.colIndex];
    if (!col) return null;
    const order = displayColIndices.length === cols.length ? displayColIndices : cols.map((_, i) => i);

    if (selectedCell.kind === 'insert') {
      const ins = stagedInserts.find(item => item.tempId === selectedCell.tempId);
      if (!ins) return null;
      const targetCell = col.editable ? ins.values?.[col.name] || { kind: 'null' } : { kind: 'default' };
      const cellText =
        targetCell.kind === 'null' ? 'NULL' : targetCell.kind === 'default' ? 'DEFAULT' : targetCell.value;
      const rowValues = order.map(idx => {
        const c = cols[idx];
        if (!c.editable) return null;
        const entry = ins.values?.[c.name] || { kind: 'null' };
        return entry.kind === 'value' ? entry.value : null;
      });
      return { cellText, columns: order.map(idx => cols[idx].name), rowValues };
    }

    const row = rowById.get(selectedCell.rowId);
    if (!row) return null;
    const targetCell = effectiveExistingCell(row, col.name, selectedCell.colIndex, stagedUpdates);
    const cellText = targetCell.kind === 'null' ? 'NULL' : targetCell.value;
    const rowValues = order.map(idx => {
      const c = cols[idx];
      const entry = effectiveExistingCell(row, c.name, idx, stagedUpdates);
      return entry.kind === 'null' ? null : entry.value;
    });
    return { cellText, columns: order.map(idx => cols[idx].name), rowValues };
  }

  function serializeDataset(dataset, format) {
    if (format === 'csv') return { text: formatCsv(dataset.columns, dataset.rows), label: 'CSV', ext: 'csv' };
    if (format === 'tsv') return { text: formatTsv(dataset.columns, dataset.rows), label: 'TSV', ext: 'tsv' };
    if (format === 'json') return { text: formatJson(dataset.columns, dataset.rows), label: 'JSON', ext: 'json' };
    if (format === 'sql') {
      return {
        text: formatSqlInsert(dataset.columns, dataset.rows, dataset.sqlOptions),
        label: 'SQL INSERT',
        ext: 'sql',
      };
    }
    return { text: formatMarkdown(dataset.columns, dataset.rows), label: 'Markdown', ext: 'md' };
  }

  async function copySelectedCell() {
    openExportMenu = null;
    const selected = getSelectedCellAndRow();
    if (!selected) return;
    const ok = await copyTextToClipboard(selected.cellText);
    if (!ok) {
      showExportNotice(t(lang, 'export.copyFailed'), true);
      return;
    }
    showExportNotice(t(lang, 'export.copiedCell'));
  }

  async function copySelectedRowAs(format) {
    openExportMenu = null;
    const selected = getSelectedCellAndRow();
    if (!selected) return;
    const text =
      format === 'tsv' ? formatRowTsv(selected.rowValues) : formatRowJson(selected.columns, selected.rowValues);
    const label = format === 'tsv' ? 'TSV' : 'JSON';
    const ok = await copyTextToClipboard(text);
    if (!ok) {
      showExportNotice(t(lang, 'export.copyFailed'), true);
      return;
    }
    showExportNotice(t(lang, 'export.copiedRow', { format: label }));
  }

  async function copyDatasetAs(format) {
    openExportMenu = null;
    const dataset = getExportDataset();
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
    const dataset = getExportDataset();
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
      const err = normalizeError(e, 'save_text_file', 'postgres', lang);
      showExportNotice(t(lang, 'export.saveFailed', { message: err.message }), true);
    }
  }

  function isEditableFieldTarget(target) {
    if (!target || typeof target.tagName !== 'string') return false;
    const tag = target.tagName.toLowerCase();
    return tag === 'input' || tag === 'textarea' || tag === 'select' || Boolean(target.isContentEditable);
  }

  function getVisibleRowEntries() {
    const rows = [];
    for (const ins of stagedInserts) {
      rows.push({ kind: 'insert', tempId: ins.tempId, data: ins });
    }
    for (const row of tableData?.rows || []) {
      rows.push({ kind: 'existing', rowId: row.rowId, data: row });
    }
    return rows;
  }

  async function focusSelectedCell(useRaf = false) {
    if (tableScrollEl && selectedCell && dataVirtualized && selectedCell.kind === 'existing') {
      const idx = rowIndexById.get(selectedCell.rowId);
      if (idx !== undefined && (idx < visibleDataStart || idx >= visibleDataEnd)) {
        const targetTop = Math.max(0, (stagedInserts.length + idx) * virtualRowHeight - Math.floor(dataViewportHeight / 3));
        tableScrollEl.scrollTop = targetTop;
        dataScrollTop = targetTop;
      }
    }
    await tick();
    const doFocus = () => {
      if (!tableScrollEl || !selectedCell || modalOpen || viewMode !== 'data') return;
      const cellEl = tableScrollEl.querySelector('[data-testid="PostgresWorkbench_cell"][data-selected="true"]');
      if (cellEl && typeof cellEl.focus === 'function') {
        cellEl.focus({ preventScroll: false });
        if (typeof cellEl.scrollIntoView === 'function') {
          cellEl.scrollIntoView({ block: 'nearest', inline: 'nearest' });
        }
      }
    };
    doFocus();
    if (useRaf && typeof requestAnimationFrame === 'function') {
      requestAnimationFrame(doFocus);
    }
  }

  async function scrollActiveFkChoiceIntoView() {
    await tick();
    if (!fkNavListEl) return;
    const activeEl = fkNavListEl.querySelector('[data-testid="PostgresWorkbench_fkNavChoice"][data-selected="true"]');
    if (activeEl && typeof activeEl.scrollIntoView === 'function') {
      activeEl.scrollIntoView({ block: 'nearest' });
    }
  }

  function closeFkNavPopover(restoreCellFocus = true) {
    fkNavChoices = null;
    fkNavFilter = '';
    fkNavIndex = 0;
    if (restoreCellFocus) {
      focusSelectedCell(true);
    }
  }

  function isPrimaryMod(event) {
    return isMac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey;
  }

  function moveSelection(dRow, dCol) {
    if (!selectedCell || !tableData?.columns?.length) return;
    const insertCount = stagedInserts.length;
    const existingRows = tableData.rows || [];
    const totalRows = insertCount + existingRows.length;
    if (totalRows === 0) return;

    let curRowIdx = -1;
    if (selectedCell.kind === 'insert') {
      curRowIdx = stagedInserts.findIndex(ins => ins.tempId === selectedCell.tempId);
    } else {
      const existingIdx = rowIndexById.get(selectedCell.rowId);
      if (existingIdx !== undefined) curRowIdx = insertCount + existingIdx;
    }
    if (curRowIdx < 0) return;

    const nextRowIdx = Math.max(0, Math.min(totalRows - 1, curRowIdx + dRow));
    const visualOrder =
      displayColIndices.length === tableData.columns.length
        ? displayColIndices
        : tableData.columns.map((_, i) => i);
    const curVisColIdx = visualOrder.indexOf(selectedCell.colIndex);
    const safeVisColIdx = curVisColIdx >= 0 ? curVisColIdx : 0;
    const nextVisColIdx = Math.max(0, Math.min(visualOrder.length - 1, safeVisColIdx + dCol));
    const nextColIdx = visualOrder[nextVisColIdx];
    fkHint = null;
    if (nextRowIdx < insertCount) {
      selectedCell = { kind: 'insert', tempId: stagedInserts[nextRowIdx].tempId, colIndex: nextColIdx };
    } else {
      selectedCell = {
        kind: 'existing',
        rowId: existingRows[nextRowIdx - insertCount].rowId,
        colIndex: nextColIdx,
      };
    }
    focusSelectedCell();
  }

  function enterEditForSelectedCell() {
    if (!selectedCell || !tableData?.editable) return;
    const col = tableData.columns[selectedCell.colIndex];
    if (!col || !col.editable) return;
    if (selectedCell.kind === 'insert') {
      const ins = stagedInserts.find(item => item.tempId === selectedCell.tempId);
      if (ins) startEditInsertCell(ins, col, selectedCell.colIndex);
    } else {
      const row = rowById.get(selectedCell.rowId);
      if (row && !deletedSet.has(row.rowId)) {
        startEditExistingCell(row, col, selectedCell.colIndex);
      }
    }
  }

  function triggerFkNavigation() {
    if (!selectedCell || !tableData) return;
    const col = tableData.columns[selectedCell.colIndex];
    if (!col) return;
    const row =
      selectedCell.kind === 'insert'
        ? stagedInserts.find(item => item.tempId === selectedCell.tempId)
        : rowById.get(selectedCell.rowId);
    if (!row) return;

    const resolved = resolveFkNavigationTargets(
      tableData,
      row,
      col.name,
      selectedCell.kind === 'existing' ? stagedUpdates : null
    );
    if (resolved.status === 'null_value') {
      fkHint = 'pg.fkNullHint';
      fkNavChoices = null;
      return;
    }
    if (resolved.status === 'no_links' || resolved.links.length === 0) {
      fkHint = 'pg.fkNoLinksHint';
      fkNavChoices = null;
      return;
    }
    fkHint = null;
    if (resolved.links.length === 1) {
      executeFkJump(resolved.links[0]);
      return;
    }
    fkNavChoices = resolved.links;
    fkNavFilter = '';
    fkNavIndex = 0;
  }

  function executeFkJump(link) {
    fkNavChoices = null;
    fkNavFilter = '';
    fkNavIndex = 0;
    fkHint = null;
    if (!link) return;
    onNavigateRelation(session.id, link.targetSchema, link.targetTable, link.filters);
  }

  function handleWindowKeydown(event) {
    if (
      isMac &&
      event.ctrlKey &&
      (event.key === 'ArrowLeft' || event.key === 'ArrowRight' || event.key === 'ArrowUp' || event.key === 'ArrowDown')
    ) {
      return;
    }
    if (modalOpen || sessionLost) return;
    if (openExportMenu && event.key === 'Escape') {
      event.preventDefault();
      openExportMenu = null;
      return;
    }
    if (moreOpen && event.key === 'Escape') {
      moreOpen = false;
      return;
    }

    // Isolate background shortcuts completely while JSON modal or temporal popover is open
    const insideJsonModal = Boolean(event.target?.closest?.('[data-testid="PostgresWorkbench_jsonEditorModal"]'));
    if (isJsonModalOpen || insideJsonModal) {
      if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Tab') {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      if (isJsonModalOpen && event.key === 'Escape') {
        event.preventDefault();
        cancelJsonModal();
        return;
      }
      if (isJsonModalOpen && isPrimaryMod(event) && event.key === 'Enter') {
        event.preventDefault();
        applyJsonModal();
        return;
      }
      return;
    }

    const insideTextModal = Boolean(event.target?.closest?.('[data-testid="PostgresWorkbench_textEditorModal"]'));
    if (isLongTextModalOpen || insideTextModal) {
      if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Tab') {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      if (isLongTextModalOpen && event.key === 'Escape') {
        event.preventDefault();
        cancelLongTextModal();
        return;
      }
      if (isLongTextModalOpen && isPrimaryMod(event) && event.key === 'Enter') {
        event.preventDefault();
        applyLongTextModal();
        return;
      }
      return;
    }

    const insideTemporalPopover = Boolean(event.target?.closest?.('[data-testid="PostgresWorkbench_temporalPopover"]'));
    if (isTemporalPopoverOpen || insideTemporalPopover) {
      if (event.ctrlKey && !event.metaKey && !event.altKey && event.key === 'Tab') {
        event.preventDefault();
        event.stopPropagation();
        return;
      }
      if (isTemporalPopoverOpen && event.key === 'Escape') {
        event.preventDefault();
        cancelCellEdit();
        return;
      }
      if (isTemporalPopoverOpen && isPrimaryMod(event) && event.key === 'Enter') {
        event.preventDefault();
        commitCellEdit();
        return;
      }
      return;
    }

    if (editingCell?.editorKind === 'boolean') {
      if (isPrimaryMod(event) && event.key === 'Enter') {
        event.preventDefault();
        commitCellEdit();
        if (tableData?.editable && dirtyCount > 0 && !activeBusy) {
          saveChanges();
        }
        return;
      }
      handleBooleanKeydown(event);
      return;
    }

    if (event.target?.closest?.('button, [role="tab"]') && !event.target.closest('td')) return;

    // SQL query tab shortcut
    if (!isPreview) {
      if (activeBusy) return;
      if (isPrimaryMod(event) && event.key === 'Enter') {
        if (editorContainer && event.target && editorContainer.contains(event.target)) {
          return;
        }
        event.preventDefault();
        runQuery();
      }
      return;
    }

    // Data Viewer (pg-preview, data mode) shortcuts
    if (viewMode !== 'data') return;

    // 1. FK chooser popover keyboard navigation (works even while typing in PostgresWorkbench_fkNavFilter)
    if (fkNavChoices && fkNavChoices.length > 0) {
      if (event.key === 'ArrowDown') {
        event.preventDefault();
        if (filteredFkNavChoices.length > 0) {
          fkNavIndex = (fkNavIndex + 1) % filteredFkNavChoices.length;
          scrollActiveFkChoiceIntoView();
        }
      } else if (event.key === 'ArrowUp') {
        event.preventDefault();
        if (filteredFkNavChoices.length > 0) {
          fkNavIndex = (fkNavIndex - 1 + filteredFkNavChoices.length) % filteredFkNavChoices.length;
          scrollActiveFkChoiceIntoView();
        }
      } else if (event.key === 'Enter') {
        event.preventDefault();
        if (filteredFkNavChoices.length > 0) {
          executeFkJump(filteredFkNavChoices[fkNavIndex]);
        }
      } else if (event.key === 'Escape') {
        event.preventDefault();
        closeFkNavPopover(true);
      }
      return;
    }

    // 2. While inside a non-cell-editor input/select (filter/limit controls), never hijack keys
    const isCellInput = Boolean(event.target?.dataset?.testid === 'PostgresWorkbench_cellInput');
    if (isEditableFieldTarget(event.target) && !isCellInput) {
      return;
    }

    // 3. ⌘/Ctrl + Enter: commit inline cell edit if active, then save staged changes
    if (isPrimaryMod(event) && event.key === 'Enter') {
      const hadEditingCell = Boolean(editingCell);
      if (hadEditingCell) {
        event.preventDefault();
        commitCellEdit();
      }
      if (tableData?.editable && dirtyCount > 0 && !activeBusy) {
        event.preventDefault();
        saveChanges();
      }
      return;
    }

    // If actively typing inside inline cell editor, let handleCellKeydown handle remaining keys
    if (editingCell || isCellInput) return;
    if (activeBusy) return;

    // 4. ⌘/Ctrl + ArrowDown: PK/FK jump to related table
    if (isPrimaryMod(event) && event.key === 'ArrowDown') {
      if (selectedCell) {
        event.preventDefault();
        triggerFkNavigation();
      }
      return;
    }

    // 5. ⌘/Ctrl + Backspace: stage row delete / undo delete / remove staged insert
    if (isPrimaryMod(event) && event.key === 'Backspace') {
      if (selectedCell && tableData?.editable) {
        event.preventDefault();
        if (selectedCell.kind === 'insert') {
          removeInsertRow(selectedCell.tempId);
        } else {
          toggleDeleteRow(selectedCell.rowId);
        }
      }
      return;
    }

    // 6. Plain cell navigation & edit entry (never hijack focus on unrelated buttons/tabs/links)
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const isNonCellControl = Boolean(
      event.target?.closest?.('button, a, [role="tab"], [role="button"], [role="separator"]') &&
      event.target?.dataset?.testid !== 'PostgresWorkbench_cell'
    );
    if (isNonCellControl) return;

    const isArrowKey =
      event.key === 'ArrowUp' || event.key === 'ArrowDown' || event.key === 'ArrowLeft' || event.key === 'ArrowRight';
    if (!selectedCell) {
      if (isArrowKey && tableData?.columns?.length) {
        const rows = getVisibleRowEntries();
        if (rows.length > 0) {
          event.preventDefault();
          const firstVisCol = displayColIndices[0] ?? 0;
          selectedCell =
            rows[0].kind === 'insert'
              ? { kind: 'insert', tempId: rows[0].tempId, colIndex: firstVisCol }
              : { kind: 'existing', rowId: rows[0].rowId, colIndex: firstVisCol };
          focusSelectedCell();
        }
      }
      return;
    }

    if (event.key === 'ArrowUp') {
      event.preventDefault();
      moveSelection(-1, 0);
    } else if (event.key === 'ArrowDown') {
      event.preventDefault();
      moveSelection(1, 0);
    } else if (event.key === 'ArrowLeft') {
      event.preventDefault();
      moveSelection(0, -1);
    } else if (event.key === 'ArrowRight') {
      event.preventDefault();
      moveSelection(0, 1);
    } else if (event.key === 'Enter' || event.key === 'F2') {
      event.preventDefault();
      enterEditForSelectedCell();
    } else if (event.key === 'Escape') {
      fkHint = null;
    }
  }

  function runQuery() {
    if (modalOpen || isPreview || activeBusy || sessionLost) return;
    openExportMenu = null;
    const selectedSql = editor ? editor.getSelectedText().trim() : '';
    const fullSql = editor ? editor.getValue().trim() : (tab.editorSql || '').trim();
    const sql = selectedSql || fullSql;
    if (!sql) {
      onUpdateTab(tabId, {
        error: {
          kind: 'validation',
          code: null,
          messageKey: 'pg.emptySqlError',
          message: t(lang, 'pg.emptySqlError'),
          disconnected: false,
        },
      });
      return;
    }
    const nextSourceMeta = selectedSql ? { type: 'selection' } : { type: 'query' };
    onExecuteQuery(tabId, sql, nextSourceMeta);
  }

  function handleReconnect() {
    if (!isPreview && editor) {
      const latestSql = editor.getValue();
      onUpdateTab(tabId, { editorSql: latestSql });
      onReconnect(session.id, latestSql);
      return;
    }
    onReconnect(session.id);
  }

  function switchPreviewMode(nextMode) {
    if (!isPreview || activeBusy || viewMode === nextMode) return;
    editingCell = null;
    fkNavChoices = null;
    openExportMenu = null;
    onUpdateTab(tabId, { viewMode: nextMode });
    if (nextMode === 'ddl' && !ddlData && !sessionLost) {
      onLoadDdl(tabId, false);
    } else if (nextMode === 'data' && !tableData && !sessionLost) {
      onRefreshPreview(tabId);
    }
  }

  async function copyDdl() {
    const text = ddlData?.ddl || '';
    if (!text) return;
    let copied = false;
    try {
      if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(text);
        copied = true;
      }
    } catch {
      // Fallback below.
    }
    if (!copied && typeof document !== 'undefined') {
      const ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      try {
        copied = document.execCommand('copy');
      } finally {
        document.body.removeChild(ta);
      }
    }
    if (copied) {
      ddlCopied = true;
      if (ddlCopyTimer) clearTimeout(ddlCopyTimer);
      ddlCopyTimer = setTimeout(() => {
        ddlCopied = false;
        ddlCopyTimer = null;
      }, 1800);
    }
  }

  // Data viewer query controls (limit / quick filter / column filters / sort)
  function applyLimit() {
    if (queryControlsDisabled) return;
    const raw = String(limitDraft ?? '').trim();
    const parsed = raw === '' ? 100 : Number(raw);
    const clamped = Number.isFinite(parsed) ? Math.max(1, Math.min(5000, Math.floor(parsed))) : 100;
    limitDraft = String(clamped);
    if (clamped === effectiveLimit) return;
    onQueryTableData(tabId, { limit: clamped });
  }

  function applyQuickFilter() {
    if (queryControlsDisabled) return;
    onQueryTableData(tabId, { quickFilter: quickFilterDraft });
  }

  function addColumnFilter() {
    if (queryControlsDisabled || !filterCol) return;
    if (filterOpNeedsValue && String(filterVal ?? '') === '') return;
    filterCounter += 1;
    const nextFilter = {
      id: `flt-${Date.now()}-${filterCounter}`,
      column: filterCol,
      operator: filterOp,
      value: filterOpNeedsValue ? filterVal : null,
    };
    const nextFilters = [...activeFilters, nextFilter];
    filterVal = '';
    onQueryTableData(tabId, { filters: nextFilters });
  }

  function removeColumnFilter(id) {
    if (queryControlsDisabled) return;
    const nextFilters = activeFilters.filter(f => f.id !== id);
    onQueryTableData(tabId, { filters: nextFilters });
  }

  function clearAllFilters() {
    if (queryControlsDisabled) return;
    quickFilterDraft = '';
    onQueryTableData(tabId, { quickFilter: '', filters: [] });
  }

  function sortInfoFor(colName, sortList) {
    const idx = (sortList || []).findIndex(s => s.column === colName);
    if (idx < 0) return null;
    return { direction: sortList[idx].direction, priority: idx + 1 };
  }

  function toggleColumnSort(colName, event) {
    if (queryControlsDisabled || resizingCol || justResized || draggingColIndex !== null || justReordered) return;
    const additive = Boolean(event?.shiftKey || event?.metaKey);
    const existingIdx = activeSort.findIndex(s => s.column === colName);
    let nextSort;
    if (existingIdx >= 0) {
      const curDir = activeSort[existingIdx].direction;
      if (curDir === 'asc') {
        nextSort = activeSort.map((s, i) => (i === existingIdx ? { ...s, direction: 'desc' } : s));
      } else {
        nextSort = activeSort.filter((_, i) => i !== existingIdx);
      }
    } else if (additive) {
      nextSort = [...activeSort, { column: colName, direction: 'asc' }];
    } else {
      nextSort = [{ column: colName, direction: 'asc' }];
    }
    onQueryTableData(tabId, { sort: nextSort });
  }

  function addSortColumn(event) {
    if (queryControlsDisabled) return;
    const colName = event.currentTarget.value;
    event.currentTarget.value = '';
    if (!colName || activeSort.some(s => s.column === colName)) return;
    onQueryTableData(tabId, { sort: [...activeSort, { column: colName, direction: 'asc' }] });
  }

  function toggleSortChipDirection(idx) {
    if (queryControlsDisabled || idx < 0 || idx >= activeSort.length) return;
    const nextSort = activeSort.map((s, i) =>
      i === idx ? { ...s, direction: s.direction === 'asc' ? 'desc' : 'asc' } : s
    );
    onQueryTableData(tabId, { sort: nextSort });
  }

  function moveSortPriority(idx, delta) {
    if (queryControlsDisabled) return;
    const targetIdx = idx + delta;
    if (idx < 0 || targetIdx < 0 || idx >= activeSort.length || targetIdx >= activeSort.length) return;
    const nextSort = activeSort.slice();
    const [moved] = nextSort.splice(idx, 1);
    nextSort.splice(targetIdx, 0, moved);
    onQueryTableData(tabId, { sort: nextSort });
  }

  function removeSortChip(idx) {
    if (queryControlsDisabled || idx < 0 || idx >= activeSort.length) return;
    const nextSort = activeSort.filter((_, i) => i !== idx);
    onQueryTableData(tabId, { sort: nextSort });
  }

  function clearAllSorts() {
    if (queryControlsDisabled || activeSort.length === 0) return;
    onQueryTableData(tabId, { sort: [] });
  }

  function formatFilterChip(f, currentLang) {
    const opLabel = t(currentLang, `pg.filterOp.${f.operator}`);
    if (f.operator === 'is_null' || f.operator === 'is_not_null') {
      return `${f.column} ${opLabel}`;
    }
    return `${f.column} ${opLabel} ${f.value}`;
  }

  // Data viewer editing helpers
  function effectiveExistingCell(row, colName, colIndex, updates) {
    const staged = updates[row.rowId]?.[colName];
    if (staged) return { ...staged, dirty: true };
    const orig = row.cells[colIndex];
    if (orig === null || orig === undefined) {
      return { kind: 'null', value: '', dirty: false };
    }
    return { kind: 'value', value: String(orig), dirty: false };
  }

  function setExistingCellValue(rowId, colName, colIndex, nextVal) {
    const row = rowById.get(rowId);
    if (!row) return;
    const orig = row.cells[colIndex];
    const matchesOrig =
      (orig === null && nextVal.kind === 'null') ||
      (orig !== null && nextVal.kind === 'value' && nextVal.value === orig);

    const nextUpdates = { ...stagedUpdates };
    const prevRowMap = nextUpdates[rowId] ? { ...nextUpdates[rowId] } : {};
    if (matchesOrig) {
      delete prevRowMap[colName];
      if (Object.keys(prevRowMap).length === 0) {
        delete nextUpdates[rowId];
      } else {
        nextUpdates[rowId] = prevRowMap;
      }
    } else {
      prevRowMap[colName] = nextVal;
      nextUpdates[rowId] = prevRowMap;
    }
    onUpdateTab(tabId, { stagedUpdates: nextUpdates, saveMessage: null });
  }

  function setInsertCellValue(tempId, colName, nextVal) {
    const nextInserts = stagedInserts.map(ins =>
      ins.tempId === tempId ? { ...ins, values: { ...ins.values, [colName]: nextVal } } : ins
    );
    onUpdateTab(tabId, { stagedInserts: nextInserts, saveMessage: null });
  }

  function selectExistingCell(rowId, colIndex) {
    if (
      editingCell &&
      (editingCell.kind !== 'existing' || editingCell.rowId !== rowId || editingCell.colIndex !== colIndex)
    ) {
      editingCell = null;
    }
    fkHint = null;
    fkNavChoices = null;
    selectedCell = { kind: 'existing', rowId, colIndex };
  }

  function selectInsertCell(tempId, colIndex) {
    if (
      editingCell &&
      (editingCell.kind !== 'insert' || editingCell.tempId !== tempId || editingCell.colIndex !== colIndex)
    ) {
      editingCell = null;
    }
    fkHint = null;
    fkNavChoices = null;
    selectedCell = { kind: 'insert', tempId, colIndex };
  }

  function computeTemporalPos(anchorEl) {
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1200;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 800;
    const popW = 340;
    const popH = 220;
    const targetEl =
      anchorEl?.closest?.('td') ||
      tableScrollEl?.querySelector('td.cell-selected, td.cell-editing') ||
      tableScrollEl?.querySelector('[data-testid="PostgresWorkbench_cell"][data-selected="true"]');
    if (targetEl && typeof targetEl.getBoundingClientRect === 'function') {
      const rect = targetEl.getBoundingClientRect();
      if (rect.width > 0 || rect.height > 0) {
        const left = Math.max(12, Math.min(vw - popW - 12, rect.left));
        const below = rect.bottom + 6;
        const top = below + popH > vh - 12 ? Math.max(12, rect.top - popH - 6) : below;
        return { left: Math.round(left), top: Math.round(top) };
      }
    }
    return {
      left: Math.max(12, Math.round((vw - popW) / 2)),
      top: Math.max(12, Math.round((vh - popH) / 2)),
    };
  }

  function displayForStagedOrInsertCell(cell, colEditorKind) {
    if (cell.kind !== 'value') {
      return { kind: cell.kind, text: '', truncated: false, sizeLabel: '', boolNorm: null, empty: false };
    }
    if (cell.value === '') {
      return { kind: 'value', text: '', truncated: false, sizeLabel: '', boolNorm: null, empty: true };
    }
    if (colEditorKind === 'boolean') {
      return {
        kind: 'value',
        text: cell.value,
        truncated: false,
        sizeLabel: '',
        boolNorm: normalizePgBoolean(cell.value),
        empty: false,
      };
    }
    return { kind: 'value', ...formatCellDisplay(cell.value), boolNorm: null, empty: false };
  }

  function initSmartEditorState(editorKind, current, anchorEl) {
    if (isPgTemporalKind(editorKind)) {
      const raw = current.kind === 'value' ? current.value : '';
      editingText = raw;
      temporalAnchorRaw = raw;
      temporalPickerVal = parsePgDateTimeForPicker(raw, editorKind);
      temporalPos = computeTemporalPos(anchorEl);
    } else if (editorKind === 'json') {
      usePlainJsonEditor = false;
      if (current.kind === 'value') {
        const check = validateAndFormatJson(current.value);
        jsonInitialRaw = current.value;
        jsonInitialPretty = check.valid ? check.pretty : current.value;
        jsonDraftText = jsonInitialPretty;
        jsonInitialSpecial = null;
        jsonModalSpecial = null;
      } else {
        jsonInitialRaw = '';
        jsonInitialPretty = '';
        jsonDraftText = '';
        jsonInitialSpecial = current.kind;
        jsonModalSpecial = current.kind;
      }
    } else if (editorKind === 'longtext') {
      if (current.kind === 'value') {
        textModalDraft = current.value;
        textModalSpecial = null;
      } else {
        textModalDraft = '';
        textModalSpecial = current.kind;
      }
    } else {
      editingText = current.kind === 'value' ? current.value : '';
    }
  }

  function startColumnResize(colIndex, event) {
    if (event.button !== undefined && event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    cleanupColumnResize();
    cleanupColumnReorder();

    const thEl = event.currentTarget?.closest?.('th');
    const targetTableEl = thEl?.closest?.('table') || (isPreview ? dataTableEl : queryTableEl);
    const measured = Math.round(thEl?.getBoundingClientRect?.().width || 140);
    const startWidth =
      typeof persistedColumnWidths[colIndex] === 'number'
        ? persistedColumnWidths[colIndex]
        : clampColWidth(measured);

    // Track drag width in a mutable state object and mutate only ONE CSS variable on `<table>`
    // inside requestAnimationFrame (zero Svelte re-renders during drag -> 60-120fps!).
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
      markJustResized();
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

  // Delegated click / dblclick handler on Data Viewer `<tbody>` (eliminates 300K per-cell closures).
  function handleDataTbodyClick(event) {
    const btn = event.target?.closest?.('[data-testid="PostgresWorkbench_cell"]');
    if (!btn || btn.disabled) return;
    const colIndex = Number(btn.dataset.colIndex);
    if (!Number.isInteger(colIndex)) return;
    if (btn.dataset.insertId) {
      selectInsertCell(btn.dataset.insertId, colIndex);
    } else if (btn.dataset.rowId !== undefined) {
      selectExistingCell(btn.dataset.rowId, colIndex);
    }
  }

  function handleDataTbodyDblclick(event) {
    const btn = event.target?.closest?.('[data-testid="PostgresWorkbench_cell"]');
    if (!btn || btn.disabled) return;
    const colIndex = Number(btn.dataset.colIndex);
    const col = tableData?.columns?.[colIndex];
    if (!col) return;
    if (btn.dataset.insertId) {
      const ins = stagedInserts.find(item => item.tempId === btn.dataset.insertId);
      if (ins) startEditInsertCell(ins, col, colIndex, btn);
    } else if (btn.dataset.rowId !== undefined) {
      const row = rowById.get(btn.dataset.rowId);
      if (row) startEditExistingCell(row, col, colIndex, btn);
    }
  }

  function resetColumnWidth(colIndex, event) {
    event?.preventDefault?.();
    event?.stopPropagation?.();
    cleanupColumnResize();
    markJustResized();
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
          : clampColWidth(Math.round(thEl?.getBoundingClientRect?.().width || 140));
      const next = clampColWidth(cur + (event.key === 'ArrowLeft' ? -16 : 16));
      onUpdateTab(tabId, { columnWidths: { ...persistedColumnWidths, [colIndex]: next }, columnSignature });
    } else if (event.key === 'Backspace' || event.key === 'Delete' || event.key === '0') {
      resetColumnWidth(colIndex, event);
    }
  }

  function resolveDropTarget(tableEl, sourceColIndex, clientX) {
    if (!tableEl) return null;
    const headerEls = Array.from(tableEl.querySelectorAll('[data-testid="PostgresWorkbench_colHeader"]'));
    const items = [];
    for (const el of headerEls) {
      const colIdx = Number(el.dataset.colIndex);
      if (!Number.isInteger(colIdx)) continue;
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0) continue;
      items.push({ colIndex: colIdx, rect });
    }
    if (items.length === 0) return null;
    items.sort((a, b) => a.rect.left - b.rect.left);

    const first = items[0];
    if (clientX < first.rect.left) {
      return first.colIndex === sourceColIndex ? null : { colIndex: first.colIndex, position: 'before' };
    }
    const last = items[items.length - 1];
    if (clientX > last.rect.right) {
      return last.colIndex === sourceColIndex ? null : { colIndex: last.colIndex, position: 'after' };
    }

    let hit = items.find(item => clientX >= item.rect.left && clientX <= item.rect.right);
    if (!hit) {
      let bestDist = Infinity;
      for (const item of items) {
        const mid = item.rect.left + item.rect.width / 2;
        const dist = Math.abs(clientX - mid);
        if (dist < bestDist) {
          bestDist = dist;
          hit = item;
        }
      }
    }
    if (!hit || hit.colIndex === sourceColIndex) return null;
    const position = clientX < hit.rect.left + hit.rect.width / 2 ? 'before' : 'after';
    return { colIndex: hit.colIndex, position };
  }

  function applyColumnReorder(sourceColIndex, targetColIndex, position) {
    if (sourceColIndex === null || sourceColIndex === targetColIndex) return;
    const currentOrder = displayColIndices.slice();
    const srcVis = currentOrder.indexOf(sourceColIndex);
    const tgtVis = currentOrder.indexOf(targetColIndex);
    if (srcVis < 0 || tgtVis < 0) return;

    const withoutSrc = currentOrder.filter(idx => idx !== sourceColIndex);
    const targetIdxInRest = withoutSrc.indexOf(targetColIndex);
    if (targetIdxInRest < 0) return;
    const insertIdx = position === 'after' ? targetIdxInRest + 1 : targetIdxInRest;
    withoutSrc.splice(insertIdx, 0, sourceColIndex);

    const unchanged = withoutSrc.every((origIdx, visIdx) => origIdx === currentOrder[visIdx]);
    if (unchanged) return;

    const isIdentity = withoutSrc.every((origIdx, visIdx) => origIdx === visIdx);
    onUpdateTab(tabId, {
      columnOrder: isIdentity ? null : withoutSrc,
      columnSignature,
    });
  }

  function startColumnReorder(colIndex, event) {
    if (event.button !== undefined && event.button !== 0) return;
    if (event.isPrimary === false) return;
    if (resizingCol) return;
    if (event.target?.closest?.('[data-testid="PostgresWorkbench_colResizer"]')) return;
    if (displayColIndices.length < 2) return;

    cleanupColumnReorder();

    const tableEl = event.currentTarget?.closest?.('table') || null;
    const scrollEl = tableEl?.closest?.('.table-scroll') || null;
    const label = activeColumnNames[colIndex] ?? '';
    const pointerId = event.pointerId;
    const dragState = {
      colIndex,
      startX: event.clientX,
      startY: event.clientY,
      active: false,
      tableEl,
      scrollEl,
      label,
    };

    let prevCursor = '';
    let prevUserSelect = '';
    let prevWebkitUserSelect = '';
    let bodyStyleApplied = false;
    let autoScrollRaf = null;
    let lastClientX = event.clientX;

    const updateDropTarget = clientX => {
      const next = resolveDropTarget(dragState.tableEl, dragState.colIndex, clientX);
      if (!next) {
        if (dropTargetCol !== null) dropTargetCol = null;
        return;
      }
      if (!dropTargetCol || dropTargetCol.colIndex !== next.colIndex || dropTargetCol.position !== next.position) {
        dropTargetCol = next;
      }
    };

    const computeAutoScrollDelta = clientX => {
      const el = dragState.scrollEl;
      if (!el || el.scrollWidth <= el.clientWidth + 1) return 0;
      const rect = el.getBoundingClientRect();
      if (rect.width <= 0) return 0;
      const edgeZone = Math.min(48, rect.width * 0.15);
      if (clientX < rect.left + edgeZone && el.scrollLeft > 0) {
        const ratio = Math.min(1, Math.max(0.2, (rect.left + edgeZone - clientX) / edgeZone));
        return -Math.ceil(ratio * 14);
      }
      const maxScroll = el.scrollWidth - el.clientWidth;
      if (clientX > rect.right - edgeZone && el.scrollLeft < maxScroll) {
        const ratio = Math.min(1, Math.max(0.2, (clientX - (rect.right - edgeZone)) / edgeZone));
        return Math.ceil(ratio * 14);
      }
      return 0;
    };

    const stepAutoScroll = () => {
      autoScrollRaf = null;
      if (!dragState.active || !dragState.scrollEl) return;
      const delta = computeAutoScrollDelta(lastClientX);
      if (delta === 0) return;
      const prevScrollLeft = dragState.scrollEl.scrollLeft;
      dragState.scrollEl.scrollLeft += delta;
      if (dragState.scrollEl.scrollLeft !== prevScrollLeft) {
        updateDropTarget(lastClientX);
        if (typeof requestAnimationFrame === 'function') {
          autoScrollRaf = requestAnimationFrame(stepAutoScroll);
        }
      }
    };

    const updateAutoScroll = clientX => {
      lastClientX = clientX;
      const delta = computeAutoScrollDelta(clientX);
      if (delta === 0) {
        if (autoScrollRaf !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(autoScrollRaf);
          autoScrollRaf = null;
        }
        return;
      }
      if (autoScrollRaf === null) {
        const el = dragState.scrollEl;
        const prevScrollLeft = el.scrollLeft;
        el.scrollLeft += delta;
        if (el.scrollLeft !== prevScrollLeft) {
          updateDropTarget(clientX);
          if (typeof requestAnimationFrame === 'function') {
            autoScrollRaf = requestAnimationFrame(stepAutoScroll);
          }
        }
      }
    };

    const finish = commit => {
      const wasActive = dragState.active;
      const sourceColIndex = draggingColIndex;
      const activeDrop = dropTargetCol;
      cleanupColumnReorder();
      if (!wasActive) return;
      markJustReordered();
      if (!commit || sourceColIndex === null || !activeDrop || activeDrop.colIndex === sourceColIndex) {
        return;
      }
      applyColumnReorder(sourceColIndex, activeDrop.colIndex, activeDrop.position);
    };

    const matchesPointer = evt =>
      pointerId === undefined || evt.pointerId === undefined || evt.pointerId === pointerId;

    const onMove = moveEvent => {
      if (!matchesPointer(moveEvent)) return;
      const dx = moveEvent.clientX - dragState.startX;
      const dy = moveEvent.clientY - dragState.startY;
      if (!dragState.active) {
        if (Math.hypot(dx, dy) < COL_REORDER_THRESHOLD) return;
        dragState.active = true;
        draggingColIndex = dragState.colIndex;
        dropTargetCol = null;
        if (!bodyStyleApplied && typeof document !== 'undefined') {
          prevCursor = document.body.style.cursor;
          prevUserSelect = document.body.style.userSelect;
          prevWebkitUserSelect = document.body.style.webkitUserSelect;
          document.body.style.cursor = 'grabbing';
          document.body.style.userSelect = 'none';
          document.body.style.webkitUserSelect = 'none';
          bodyStyleApplied = true;
        }
        try {
          window.getSelection?.()?.removeAllRanges?.();
        } catch {
          // Ignore selection clearing errors.
        }
      }
      moveEvent.preventDefault();
      colDragGhost = {
        label: dragState.label,
        x: moveEvent.clientX + 12,
        y: moveEvent.clientY + 12,
      };
      updateDropTarget(moveEvent.clientX);
      updateAutoScroll(moveEvent.clientX);
    };

    const onUp = upEvent => {
      if (!matchesPointer(upEvent)) return;
      if (dragState.active && Number.isFinite(upEvent.clientX)) {
        updateDropTarget(upEvent.clientX);
      }
      finish(true);
    };

    const onCancel = cancelEvent => {
      if (!matchesPointer(cancelEvent)) return;
      finish(false);
    };

    const onBlur = () => {
      finish(false);
    };

    const onKeydown = keyEvent => {
      if (keyEvent.key !== 'Escape') return;
      if (dragState.active) {
        keyEvent.preventDefault();
        keyEvent.stopPropagation();
      }
      finish(false);
    };

    if (typeof window !== 'undefined') {
      window.addEventListener('pointermove', onMove);
      window.addEventListener('pointerup', onUp);
      window.addEventListener('pointercancel', onCancel);
      window.addEventListener('keydown', onKeydown, true);
      window.addEventListener('blur', onBlur);
    }

    activeReorderCleanup = () => {
      dragState.active = false;
      if (autoScrollRaf !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(autoScrollRaf);
        autoScrollRaf = null;
      }
      if (typeof window !== 'undefined') {
        window.removeEventListener('pointermove', onMove);
        window.removeEventListener('pointerup', onUp);
        window.removeEventListener('pointercancel', onCancel);
        window.removeEventListener('keydown', onKeydown, true);
        window.removeEventListener('blur', onBlur);
      }
      if (bodyStyleApplied && typeof document !== 'undefined') {
        document.body.style.cursor = prevCursor;
        document.body.style.userSelect = prevUserSelect;
        document.body.style.webkitUserSelect = prevWebkitUserSelect;
        bodyStyleApplied = false;
      }
    };
  }

  function resetColumns() {
    cleanupColumnResize();
    cleanupColumnReorder();
    onUpdateTab(tabId, {
      columnWidths: {},
      columnOrder: null,
      columnSignature,
    });
  }

  function resolveEffectiveEditorKind(col, current) {
    const baseKind = detectPgEditorKind(col.typeName);
    if (
      baseKind === 'text' &&
      (isPgTextColumnType(col.typeName) || (current.kind === 'value' && isLongOrMultilineText(current.value)))
    ) {
      return 'longtext';
    }
    return baseKind;
  }

  function startEditExistingCell(row, col, colIndex, anchorEl = null) {
    selectedCell = { kind: 'existing', rowId: row.rowId, colIndex };
    fkHint = null;
    fkNavChoices = null;
    openExportMenu = null;
    if (!tableData?.editable || !col.editable || deletedSet.has(row.rowId) || activeBusy || sessionLost) {
      return;
    }
    const existingStaged = stagedUpdates[row.rowId]?.[col.name] || null;
    const current = effectiveExistingCell(row, col.name, colIndex, stagedUpdates);
    const editorKind = resolveEffectiveEditorKind(col, current);
    initSmartEditorState(editorKind, current, anchorEl);
    editingCell = {
      kind: 'existing',
      rowId: row.rowId,
      colName: col.name,
      colIndex,
      typeName: col.typeName,
      editorKind,
      isTimeTz: isPgTimeWithTz(col.typeName),
      snapshot: existingStaged ? { ...existingStaged } : null,
    };
  }

  function startEditInsertCell(ins, col, colIndex, anchorEl = null) {
    selectedCell = { kind: 'insert', tempId: ins.tempId, colIndex };
    fkHint = null;
    fkNavChoices = null;
    openExportMenu = null;
    if (!tableData?.editable || !col.editable || activeBusy || sessionLost) return;
    const current = ins.values?.[col.name] || { kind: 'null' };
    const editorKind = resolveEffectiveEditorKind(col, current);
    initSmartEditorState(editorKind, current, anchorEl);
    editingCell = {
      kind: 'insert',
      tempId: ins.tempId,
      colName: col.name,
      colIndex,
      typeName: col.typeName,
      editorKind,
      isTimeTz: isPgTimeWithTz(col.typeName),
      hasDefault: Boolean(col.hasDefault || col.isIdentity),
      snapshot: { ...current },
    };
  }

  function stageEditingCellValue(nextVal) {
    if (!editingCell) return;
    if (editingCell.kind === 'existing') {
      setExistingCellValue(editingCell.rowId, editingCell.colName, editingCell.colIndex, nextVal);
    } else {
      setInsertCellValue(editingCell.tempId, editingCell.colName, nextVal);
    }
  }

  function handleCellInput(event) {
    if (!editingCell) return;
    editingText = event.currentTarget.value;
    stageEditingCellValue({ kind: 'value', value: editingText });
  }

  function applyCellSpecial(nextVal) {
    if (!editingCell) return;
    editingText = nextVal.kind === 'value' ? nextVal.value : '';
    if (isPgTemporalKind(editingCell.editorKind)) {
      temporalPickerVal = nextVal.kind === 'value' ? parsePgDateTimeForPicker(nextVal.value, editingCell.editorKind) : '';
      if (nextVal.kind === 'value') {
        temporalAnchorRaw = nextVal.value;
      }
    }
    stageEditingCellValue(nextVal);
  }

  function applyBooleanValue(boolStr) {
    if (!editingCell) return;
    editingText = boolStr;
    stageEditingCellValue({ kind: 'value', value: boolStr });
  }

  function handleBooleanKeydown(event) {
    if (!editingCell || editingCell.editorKind !== 'boolean') return;
    if (isPrimaryMod(event) && event.key === 'Enter') return;
    const key = event.key;
    if (key === 't' || key === 'T' || key === '1') {
      event.preventDefault();
      event.stopPropagation();
      applyBooleanValue('true');
    } else if (key === 'f' || key === 'F' || key === '0') {
      event.preventDefault();
      event.stopPropagation();
      applyBooleanValue('false');
    } else if (key === ' ') {
      event.preventDefault();
      event.stopPropagation();
      const curBool = editingCurrentCell?.kind === 'value' ? normalizePgBoolean(editingCurrentCell.value) : null;
      applyBooleanValue(curBool === 'true' ? 'false' : 'true');
    } else if (key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      commitCellEdit();
    } else if (key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      cancelCellEdit();
    }
  }

  function handleTemporalPickerInput(event) {
    if (!editingCell || !isPgTemporalKind(editingCell.editorKind)) return;
    const nextPicker = event.currentTarget.value;
    temporalPickerVal = nextPicker;
    if (!nextPicker) return;
    const nextRaw = applyPickerValueToPgString(nextPicker, temporalAnchorRaw, editingCell.editorKind, {
      withTimeZone: Boolean(editingCell.isTimeTz),
    });
    editingText = nextRaw;
    temporalAnchorRaw = nextRaw;
    stageEditingCellValue({ kind: 'value', value: nextRaw });
  }

  function handleTemporalRawInput(event) {
    if (!editingCell || !isPgTemporalKind(editingCell.editorKind)) return;
    const nextRaw = event.currentTarget.value;
    editingText = nextRaw;
    temporalAnchorRaw = nextRaw;
    temporalPickerVal = parsePgDateTimeForPicker(nextRaw, editingCell.editorKind);
    stageEditingCellValue({ kind: 'value', value: nextRaw });
  }

  function applyTemporalNow() {
    if (!editingCell || !isPgTemporalKind(editingCell.editorKind)) return;
    const nowStr = formatNowForPgKind(editingCell.editorKind, new Date(), {
      withTimeZone: Boolean(editingCell.isTimeTz),
    });
    editingText = nowStr;
    temporalAnchorRaw = nowStr;
    temporalPickerVal = parsePgDateTimeForPicker(nowStr, editingCell.editorKind);
    stageEditingCellValue({ kind: 'value', value: nowStr });
  }

  function handleTemporalInputKeydown(event) {
    if (isPrimaryMod(event) && event.key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      commitCellEdit();
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      commitCellEdit();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      cancelCellEdit();
    }
  }

  function setJsonEditorText(nextText) {
    jsonDraftText = nextText;
    if (jsonAceEditor && jsonAceEditor.getValue() !== nextText) {
      jsonAceEditor.session.setValue(nextText);
      jsonAceEditor.clearSelection();
      jsonAceEditor.moveCursorTo(0, 0);
    }
  }

  function formatJsonModalPretty() {
    const check = validateAndFormatJson(jsonDraftText);
    if (!check.valid || check.pretty === null) return;
    jsonModalSpecial = null;
    setJsonEditorText(check.pretty);
  }

  function formatJsonModalMinify() {
    const check = validateAndFormatJson(jsonDraftText);
    if (!check.valid || check.minify === null) return;
    jsonModalSpecial = null;
    setJsonEditorText(check.minify);
  }

  function setJsonModalSpecial(specialKind) {
    jsonModalSpecial = specialKind;
    setJsonEditorText('');
  }

  function applyJsonModal() {
    if (!editingCell || editingCell.editorKind !== 'json') return;
    if (!jsonCanApply) return;
    if (jsonModalSpecial === 'null') {
      stageEditingCellValue({ kind: 'null' });
    } else if (jsonModalSpecial === 'default') {
      stageEditingCellValue({ kind: 'default' });
    } else {
      const unchanged = jsonInitialSpecial === null && jsonDraftText === jsonInitialPretty;
      const valueToStage = unchanged ? jsonInitialRaw : jsonDraftText;
      stageEditingCellValue({ kind: 'value', value: valueToStage });
    }
    editingCell = null;
    focusSelectedCell(true);
  }

  function cancelJsonModal() {
    if (!editingCell || editingCell.editorKind !== 'json') return;
    editingCell = null;
    focusSelectedCell(true);
  }

  function setLongTextSpecial(specialKind) {
    textModalSpecial = specialKind;
    textModalDraft = '';
  }

  function applyLongTextModal() {
    if (!editingCell || editingCell.editorKind !== 'longtext') return;
    if (textModalSpecial === 'null') {
      stageEditingCellValue({ kind: 'null' });
    } else if (textModalSpecial === 'default') {
      stageEditingCellValue({ kind: 'default' });
    } else {
      stageEditingCellValue({ kind: 'value', value: textModalDraft });
    }
    editingCell = null;
    focusSelectedCell(true);
  }

  function cancelLongTextModal() {
    if (!editingCell || editingCell.editorKind !== 'longtext') return;
    editingCell = null;
    focusSelectedCell(true);
  }

  function commitCellEdit() {
    editingCell = null;
    focusSelectedCell(true);
  }

  function cancelCellEdit() {
    if (!editingCell) return;
    if (editingCell.editorKind === 'json') {
      cancelJsonModal();
      return;
    }
    if (editingCell.editorKind === 'longtext') {
      cancelLongTextModal();
      return;
    }
    if (editingCell.kind === 'existing') {
      if (editingCell.snapshot) {
        setExistingCellValue(editingCell.rowId, editingCell.colName, editingCell.colIndex, editingCell.snapshot);
      } else {
        const row = rowById.get(editingCell.rowId);
        if (row) {
          const orig = row.cells[editingCell.colIndex];
          setExistingCellValue(
            editingCell.rowId,
            editingCell.colName,
            editingCell.colIndex,
            orig === null ? { kind: 'null' } : { kind: 'value', value: orig }
          );
        }
      }
    } else {
      setInsertCellValue(editingCell.tempId, editingCell.colName, editingCell.snapshot);
    }
    editingCell = null;
    focusSelectedCell(true);
  }

  function handleCellKeydown(event) {
    if (isPrimaryMod(event) && event.key === 'Enter') {
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      commitCellEdit();
    } else if (event.key === 'Escape') {
      event.preventDefault();
      cancelCellEdit();
    }
  }

  function addInsertRow() {
    if (!tableData?.editable || activeBusy || sessionLost) return;
    editingCell = null;
    fkHint = null;
    fkNavChoices = null;
    insertCounter += 1;
    const values = {};
    let firstEditableColIdx = displayColIndices[0] ?? 0;
    let foundEditable = false;
    (tableData.columns || []).forEach(col => {
      if (!col.editable) return;
      if (col.hasDefault || col.isIdentity) {
        values[col.name] = { kind: 'default' };
      } else if (col.nullable) {
        values[col.name] = { kind: 'null' };
      } else {
        values[col.name] = { kind: 'value', value: '' };
      }
    });
    for (const origIdx of displayColIndices) {
      if (tableData.columns?.[origIdx]?.editable) {
        firstEditableColIdx = origIdx;
        foundEditable = true;
        break;
      }
    }
    if (!foundEditable) {
      firstEditableColIdx = (tableData.columns || []).findIndex(c => c.editable);
      if (firstEditableColIdx < 0) firstEditableColIdx = 0;
    }
    const newRow = {
      tempId: `ins-${Date.now()}-${insertCounter}`,
      values,
    };
    onUpdateTab(tabId, {
      stagedInserts: [newRow, ...stagedInserts],
      saveMessage: null,
    });
    selectedCell = { kind: 'insert', tempId: newRow.tempId, colIndex: firstEditableColIdx };
    focusSelectedCell();
  }

  function toggleDeleteRow(rowId) {
    if (!tableData?.editable || activeBusy || sessionLost) return;
    if (editingCell?.kind === 'existing' && editingCell.rowId === rowId) {
      editingCell = null;
    }
    const nextDeletes = deletedSet.has(rowId) ? stagedDeletes.filter(id => id !== rowId) : [...stagedDeletes, rowId];
    onUpdateTab(tabId, { stagedDeletes: nextDeletes, saveMessage: null });
  }

  function removeInsertRow(tempId) {
    if (activeBusy || sessionLost) return;
    if (editingCell?.kind === 'insert' && editingCell.tempId === tempId) {
      editingCell = null;
    }
    if (selectedCell?.kind === 'insert' && selectedCell.tempId === tempId) {
      selectedCell = null;
    }
    onUpdateTab(tabId, {
      stagedInserts: stagedInserts.filter(ins => ins.tempId !== tempId),
      saveMessage: null,
    });
  }

  function discardChanges() {
    if (activeBusy) return;
    editingCell = null;
    onUpdateTab(tabId, {
      stagedUpdates: {},
      stagedDeletes: [],
      stagedInserts: [],
      dataError: null,
      error: null,
      saveMessage: null,
    });
  }

  function saveChanges() {
    if (!tableData?.editable || dirtyCount === 0 || activeBusy || sessionLost) return;
    editingCell = null;
    const payload = buildPgTableChangesInput(tableData, stagedUpdates, stagedDeletes, stagedInserts);
    if (payload.inserts.length + payload.updates.length + payload.deletes.length === 0) return;
    onApplyTableChanges(tabId, payload);
  }
</script>

<svelte:window on:keydown={handleWindowKeydown} on:pointerdown={handleWindowPointerdown} />

<section
  class:session-lost={sessionLost}
  style:--data-font-size={`${dataFontSize}px`}
  data-testid="PostgresWorkbench_root"
  data-tab-type={tab.type}
>
  {#if sessionLost}
    <div class="reconnect-banner" role="alert" data-testid="PostgresWorkbench_reconnectBanner">
      <div class="reconnect-copy">
        <strong>{t(lang, 'pg.sessionLostTitle')}</strong>
        <span>{t(lang, 'pg.sessionLostBody')}</span>
      </div>
      <button
        type="button"
        class="primary"
        data-testid="PostgresWorkbench_reconnect"
        disabled={connectionBusy}
        on:click={handleReconnect}
      >
        {t(lang, 'pg.reconnect')}
      </button>
    </div>
  {/if}

  {#if isPreview}
    <article class="preview-article">
      <div class="bar preview-bar">
        <div class="preview-title-group">
          <span class="kind-pill" class:view={isViewKind(tab.kind)}>{kindBadge(tab.kind)}</span>
          <strong data-testid="PostgresWorkbench_source">{sourceLabel}</strong>
          <div class="mode-switch" role="tablist" aria-label={t(lang, 'pg.previewModeAria')}>
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === 'data'}
              class:active={viewMode === 'data'}
              data-testid="PostgresWorkbench_modeData"
              disabled={Boolean(activeBusy)}
              on:click={() => switchPreviewMode('data')}
            >
              {t(lang, 'pg.modeData')}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={viewMode === 'ddl'}
              class:active={viewMode === 'ddl'}
              data-testid="PostgresWorkbench_modeDdl"
              disabled={Boolean(activeBusy)}
              on:click={() => switchPreviewMode('ddl')}
            >
              {t(lang, 'pg.modeDdl')}
            </button>
          </div>
          {#if dirtyCount > 0}
            <span class="dirty-pill" data-testid="PostgresWorkbench_dirtyCount">
              {t(lang, 'pg.dirtyCount', { count: dirtyCount })}
            </span>
          {/if}
        </div>

        <span class="stats-text" data-testid="PostgresWorkbench_stats">
          {#if activeBusy}
            {activeBusy === 'preview'
              ? t(lang, 'pg.busyPreview')
              : activeBusy === 'ddl'
                ? t(lang, 'pg.busyDdl')
                : activeBusy === 'save'
                  ? t(lang, 'pg.busySave')
                  : activeBusy === 'switch_database'
                    ? t(lang, 'pg.busySwitchDb')
                    : t(lang, 'pg.busyWorking')}
          {:else if viewMode === 'ddl'}
            {#if !ddlError && ddlData}
              {ddlElapsed} ms
            {/if}
          {:else if tableData}
            {formatTableDataStats(tableData, dataElapsed, lang)}
          {/if}
        </span>

        <div
          class="bar-actions"
          class:more-open={moreOpen}
          on:focusout={e => {
            if (!e.currentTarget.contains(e.relatedTarget)) moreOpen = false;
          }}
        >
          <button
            class="more-toggle"
            type="button"
            data-testid="PostgresWorkbench_more"
            aria-expanded={moreOpen}
            on:click={() => (moreOpen = !moreOpen)}>{t(lang, 'ux.more')} ▾</button
          >
          {#if viewMode === 'data'}
            {#if tableData?.editable}
              <button
                type="button"
                data-testid="PostgresWorkbench_addRow"
                disabled={Boolean(activeBusy) || sessionLost}
                on:click={addInsertRow}
              >
                {t(lang, 'pg.addRow')}
              </button>
              {#if dirtyCount > 0}
                <button
                  type="button"
                  data-testid="PostgresWorkbench_discardChanges"
                  disabled={Boolean(activeBusy)}
                  on:click={discardChanges}
                >
                  {t(lang, 'pg.discardChanges')}
                </button>
                <button
                  type="button"
                  class="primary"
                  data-testid="PostgresWorkbench_saveChanges"
                  disabled={Boolean(activeBusy) || sessionLost}
                  on:click={saveChanges}
                >
                  {activeBusy === 'save' ? t(lang, 'pg.savingChanges') : t(lang, 'pg.saveChanges')}
                </button>
              {/if}
            {/if}
            <button
              type="button"
              data-testid="PostgresWorkbench_previewRefresh"
              title={dirtyCount > 0 ? t(lang, 'pg.refreshDirtyTitle') : refreshTitle}
              disabled={queryControlsDisabled}
              on:click={() => onRefreshPreview(tabId)}
            >
              {activeBusy === 'preview' ? t(lang, 'pg.refreshing') : t(lang, 'pg.refresh')}
            </button>
            <button
              type="button"
              class:primary={!tableData?.editable || dirtyCount === 0}
              class="secondary-action"
              on:mousedown|preventDefault
              data-testid="PostgresWorkbench_openInSqlTab"
              disabled={sessionBusy === 'disconnect'}
              on:click={() => onOpenPreviewInSqlTab(session.id, tab.schema, tab.name)}
            >
              {t(lang, 'pg.openInSqlTab')}
            </button>
          {:else}
            <button
              type="button"
              data-testid="PostgresWorkbench_previewRefresh"
              title={refreshTitle}
              disabled={Boolean(activeBusy) || sessionLost}
              on:click={() => onLoadDdl(tabId, true)}
            >
              {activeBusy === 'ddl' ? t(lang, 'pg.refreshing') : t(lang, 'pg.refresh')}
            </button>
            <button
              type="button"
              data-testid="PostgresWorkbench_copyDdl"
              disabled={!ddlData?.ddl || Boolean(activeBusy)}
              on:click={copyDdl}
            >
              {ddlCopied ? t(lang, 'pg.copiedDdl') : t(lang, 'pg.copyDdl')}
            </button>
            <button
              type="button"
              class="primary secondary-action"
              on:mousedown|preventDefault
              data-testid="PostgresWorkbench_openDdlInSqlTab"
              disabled={!ddlData?.ddl || sessionBusy === 'disconnect'}
              on:click={() => onOpenDdlInSqlTab(session.id, ddlData?.ddl)}
            >
              {t(lang, 'pg.openDdlInSqlTab')}
            </button>
          {/if}
        </div>
      </div>

      <div class="results-pane" data-testid="PostgresWorkbench_results">
        {#if viewMode === 'ddl'}
          {#if ddlError}
            <div
              class="error-box result-error"
              role="alert"
              data-testid="PostgresWorkbench_error"
              data-error-kind={ddlError.kind}
              data-error-code={ddlError.code || undefined}
            >
              <div class="error-header">
                <span class="error-kind" data-testid="PostgresWorkbench_errorKind">
                  {errorLabel(ddlError.kind, lang)}
                </span>
                {#if ddlError.code}
                  <span class="error-code" data-testid="PostgresWorkbench_errorCode">
                    {formatErrorCode(ddlError, 'postgres')}
                  </span>
                {/if}
              </div>
              <p class="error-message" data-testid="PostgresWorkbench_errorMessage">
                {ddlError.messageKey ? t(lang, ddlError.messageKey) : ddlError.message}
              </p>
            </div>
          {:else if ddlData}
            {#if ddlData.notes?.length}
              <div class="info-banner" data-testid="PostgresWorkbench_ddlNotes">
                {#each ddlData.notes as note}
                  <span>{note}</span>
                {/each}
              </div>
            {/if}
            <div class="ddl-stage">
              <div
                class="ddl-editor-host"
                data-testid="PostgresWorkbench_ddlEditor"
                use:mountDdlEditor={ddlData.ddl}
              ></div>
            </div>
          {:else if !activeBusy}
            <p class="notice">{t(lang, 'pg.ddlIdleNotice')}</p>
          {/if}
        {:else}
          {#if tableData}
            <div class="query-controls-bar" title={dirtyCount > 0 ? t(lang, 'pg.dirtyQueryGuardTitle') : undefined}>
              <form class="control-group quick-group" on:submit|preventDefault={applyQuickFilter}>
                <input
                  type="search"
                  class="ctrl-input quick-input"
                  data-testid="PostgresWorkbench_quickFilter"
                  aria-label={t(lang, 'pg.quickFilterAria')}
                  placeholder={t(lang, 'pg.quickFilterPlaceholder')}
                  bind:value={quickFilterDraft}
                  disabled={queryControlsDisabled}
                  on:search={applyQuickFilter}
                />
              </form>

              <button
                type="button"
                class="filter-toggle"
                class:applied={activeFilters.length > 0}
                data-testid="PostgresWorkbench_filterToggle"
                aria-expanded={filterOpen}
                aria-controls={`filters-${tabId}`}
                on:click={() => (filterOpen = !filterOpen)}
              >
                <svg
                  width="14"
                  height="14"
                  viewBox="0 0 16 16"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.5"
                  stroke-linecap="round"
                  aria-hidden="true"
                >
                  <path d="M2 4h12M4 8h8M6 12h4" />
                </svg>
                {t(lang, 'pg.filters')}{#if activeFilters.length}
                  ({activeFilters.length}){/if}
              </button>

              <select
                class="ctrl-select sort-add-select"
                data-testid="PostgresWorkbench_sortAddSelect"
                aria-label={t(lang, 'pg.sortAddAria')}
                title={dirtyCount > 0 ? t(lang, 'pg.dirtyQueryGuardTitle') : t(lang, 'pg.sortAddAria')}
                disabled={queryControlsDisabled || availableSortColumns.length === 0}
                on:change={addSortColumn}
              >
                <option value="" selected>{t(lang, 'pg.sortAddPlaceholder')}</option>
                {#each availableSortColumns as col}
                  <option value={col.name}>{col.name}</option>
                {/each}
              </select>

              <form class="control-group limit-group" on:submit|preventDefault={applyLimit}>
                <label class="control-label" for={`pg-limit-${tabId}`}>{t(lang, 'pg.limitLabel')}</label>
                <input
                  id={`pg-limit-${tabId}`}
                  type="number"
                  min="1"
                  max="5000"
                  list={`pg-limit-presets-${tabId}`}
                  class="ctrl-input limit-input"
                  data-testid="PostgresWorkbench_limitInput"
                  aria-label={t(lang, 'pg.limitAria')}
                  bind:value={limitDraft}
                  disabled={queryControlsDisabled}
                  on:change={applyLimit}
                />
                <datalist id={`pg-limit-presets-${tabId}`}>
                  <option value="50"></option>
                  <option value="100"></option>
                  <option value="200"></option>
                  <option value="500"></option>
                  <option value="1000"></option>
                  <option value="5000"></option>
                </datalist>
              </form>

              {#if hasCustomColumns}
                <button
                  type="button"
                  class="ctrl-btn reset-cols-btn"
                  data-testid="PostgresWorkbench_resetColumns"
                  title={t(lang, 'pg.resetColumnsTitle')}
                  on:click={resetColumns}
                >
                  {t(lang, 'pg.resetColumns')}
                </button>
              {/if}

              {#if canExportPreview}
                <div class="export-menu-group" bind:this={exportMenuHostEl}>
                  <div class="dropdown-wrap">
                    <button
                      type="button"
                      class="ctrl-btn dropdown-btn"
                      data-testid="PostgresWorkbench_copyMenu"
                      aria-haspopup="menu"
                      aria-expanded={openExportMenu === 'copy'}
                      aria-label={t(lang, 'export.copyMenuAria')}
                      on:click={() => toggleExportMenu('copy')}
                    >
                      {t(lang, 'export.copyBtn')} ▾
                    </button>
                    {#if openExportMenu === 'copy'}
                      <div class="dropdown-menu" role="menu" data-testid="PostgresWorkbench_copyDropdown">
                        {#if selectedCell}
                          <button
                            type="button"
                            role="menuitem"
                            data-testid="PostgresWorkbench_copyCell"
                            on:click={copySelectedCell}
                          >
                            {t(lang, 'export.copyCell')}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            data-testid="PostgresWorkbench_copyRowJson"
                            on:click={() => copySelectedRowAs('json')}
                          >
                            {t(lang, 'export.copyRowJson')}
                          </button>
                          <button
                            type="button"
                            role="menuitem"
                            data-testid="PostgresWorkbench_copyRowTsv"
                            on:click={() => copySelectedRowAs('tsv')}
                          >
                            {t(lang, 'export.copyRowTsv')}
                          </button>
                          <div class="dropdown-divider" role="separator"></div>
                        {/if}
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_copyCsv"
                          on:click={() => copyDatasetAs('csv')}
                        >
                          {t(lang, 'export.copyCsv')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_copyTsv"
                          on:click={() => copyDatasetAs('tsv')}
                        >
                          {t(lang, 'export.copyTsv')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_copyJson"
                          on:click={() => copyDatasetAs('json')}
                        >
                          {t(lang, 'export.copyJson')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_copySql"
                          on:click={() => copyDatasetAs('sql')}
                        >
                          {t(lang, 'export.copySql')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_copyMd"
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
                      class="ctrl-btn dropdown-btn"
                      data-testid="PostgresWorkbench_exportMenu"
                      aria-haspopup="menu"
                      aria-expanded={openExportMenu === 'export'}
                      aria-label={t(lang, 'export.exportMenuAria')}
                      on:click={() => toggleExportMenu('export')}
                    >
                      {t(lang, 'export.exportBtn')} ▾
                    </button>
                    {#if openExportMenu === 'export'}
                      <div class="dropdown-menu" role="menu" data-testid="PostgresWorkbench_exportDropdown">
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_exportCsv"
                          on:click={() => exportDatasetAs('csv')}
                        >
                          {t(lang, 'export.fmtCsv')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_exportTsv"
                          on:click={() => exportDatasetAs('tsv')}
                        >
                          {t(lang, 'export.fmtTsv')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_exportJson"
                          on:click={() => exportDatasetAs('json')}
                        >
                          {t(lang, 'export.fmtJson')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_exportSql"
                          on:click={() => exportDatasetAs('sql')}
                        >
                          {t(lang, 'export.fmtSql')}
                        </button>
                        <button
                          type="button"
                          role="menuitem"
                          data-testid="PostgresWorkbench_exportMd"
                          on:click={() => exportDatasetAs('md')}
                        >
                          {t(lang, 'export.fmtMd')}
                        </button>
                      </div>
                    {/if}
                  </div>
                </div>
              {/if}

              <form
                id={`filters-${tabId}`}
                hidden={!filterOpen}
                class="control-group filter-builder"
                on:submit|preventDefault={addColumnFilter}
              >
                <select
                  class="ctrl-select"
                  data-testid="PostgresWorkbench_filterColumn"
                  aria-label={t(lang, 'pg.filterColAria')}
                  bind:value={filterCol}
                  disabled={queryControlsDisabled || !tableData.columns?.length}
                >
                  {#each tableData.columns as col}
                    <option value={col.name}>{col.name}</option>
                  {/each}
                </select>
                <select
                  class="ctrl-select op-select"
                  data-testid="PostgresWorkbench_filterOp"
                  aria-label={t(lang, 'pg.filterOpAria')}
                  bind:value={filterOp}
                  disabled={queryControlsDisabled}
                >
                  {#each FILTER_OPS as op}
                    <option value={op}>{t(lang, `pg.filterOp.${op}`)}</option>
                  {/each}
                </select>
                {#if filterOpNeedsValue}
                  <input
                    type="text"
                    class="ctrl-input filter-val-input"
                    data-testid="PostgresWorkbench_filterValue"
                    aria-label={t(lang, 'pg.filterValAria')}
                    placeholder={t(lang, 'pg.filterValPlaceholder')}
                    bind:value={filterVal}
                    disabled={queryControlsDisabled}
                  />
                {/if}
                <button
                  type="submit"
                  class="ctrl-btn"
                  data-testid="PostgresWorkbench_filterAdd"
                  disabled={queryControlsDisabled || !filterCol || (filterOpNeedsValue && filterVal === '')}
                >
                  {t(lang, 'pg.filterAdd')}
                </button>
              </form>
            </div>

            {#if activeSort.length > 0}
              <div
                class="sort-chips-bar"
                data-testid="PostgresWorkbench_sortBar"
                title={dirtyCount > 0 ? t(lang, 'pg.dirtyQueryGuardTitle') : undefined}
              >
                <span class="sort-bar-label">{t(lang, 'pg.sortBarLabel')}</span>
                {#each activeSort as sortItem, idx (sortItem.column)}
                  <span
                    class="sort-chip"
                    data-testid="PostgresWorkbench_sortChip"
                    data-col-name={sortItem.column}
                    data-sort-priority={idx + 1}
                    data-sort-dir={sortItem.direction}
                  >
                    <span class="sort-chip-priority">{idx + 1}.</span>
                    <span class="sort-chip-col">{sortItem.column}</span>
                    <button
                      type="button"
                      class="sort-chip-btn"
                      data-testid="PostgresWorkbench_sortToggleDir"
                      title={dirtyCount > 0
                        ? t(lang, 'pg.dirtyQueryGuardTitle')
                        : t(lang, 'pg.sortToggleDirTitle', {
                            col: sortItem.column,
                            dir: t(lang, sortItem.direction === 'asc' ? 'pg.sortAsc' : 'pg.sortDesc'),
                          })}
                      disabled={queryControlsDisabled}
                      on:click={() => toggleSortChipDirection(idx)}
                    >
                      {sortItem.direction === 'asc' ? '▲' : '▼'}
                    </button>
                    <button
                      type="button"
                      class="sort-chip-btn"
                      data-testid="PostgresWorkbench_sortMoveUp"
                      title={dirtyCount > 0
                        ? t(lang, 'pg.dirtyQueryGuardTitle')
                        : t(lang, 'pg.sortMoveUpTitle', { col: sortItem.column })}
                      disabled={queryControlsDisabled || idx === 0}
                      on:click={() => moveSortPriority(idx, -1)}
                    >
                      ←
                    </button>
                    <button
                      type="button"
                      class="sort-chip-btn"
                      data-testid="PostgresWorkbench_sortMoveDown"
                      title={dirtyCount > 0
                        ? t(lang, 'pg.dirtyQueryGuardTitle')
                        : t(lang, 'pg.sortMoveDownTitle', { col: sortItem.column })}
                      disabled={queryControlsDisabled || idx === activeSort.length - 1}
                      on:click={() => moveSortPriority(idx, 1)}
                    >
                      →
                    </button>
                    <button
                      type="button"
                      class="sort-chip-btn remove"
                      data-testid="PostgresWorkbench_sortRemove"
                      title={dirtyCount > 0
                        ? t(lang, 'pg.dirtyQueryGuardTitle')
                        : t(lang, 'pg.sortRemoveTitle', { col: sortItem.column })}
                      disabled={queryControlsDisabled}
                      on:click={() => removeSortChip(idx)}
                    >
                      ×
                    </button>
                  </span>
                {/each}
                <button
                  type="button"
                  class="chip-clear-btn"
                  data-testid="PostgresWorkbench_sortClear"
                  title={dirtyCount > 0 ? t(lang, 'pg.dirtyQueryGuardTitle') : undefined}
                  disabled={queryControlsDisabled}
                  on:click={clearAllSorts}
                >
                  {t(lang, 'pg.sortClear')}
                </button>
              </div>
            {/if}

            {#if activeFilters.length > 0 || (tab.quickFilter || '').trim()}
              <div class="filter-chips-bar">
                {#if (tab.quickFilter || '').trim()}
                  <span class="filter-chip" data-testid="PostgresWorkbench_filterChip">
                    <span>* ≈ {tab.quickFilter}</span>
                    <button
                      type="button"
                      class="chip-remove"
                      aria-label={t(lang, 'pg.filterRemoveAria')}
                      disabled={queryControlsDisabled}
                      on:click={() => {
                        quickFilterDraft = '';
                        onQueryTableData(tabId, { quickFilter: '' });
                      }}
                    >
                      ×
                    </button>
                  </span>
                {/if}
                {#each activeFilters as f (f.id)}
                  <span class="filter-chip" data-testid="PostgresWorkbench_filterChip">
                    <span>{formatFilterChip(f, lang)}</span>
                    <button
                      type="button"
                      class="chip-remove"
                      aria-label={t(lang, 'pg.filterRemoveAria')}
                      disabled={queryControlsDisabled}
                      on:click={() => removeColumnFilter(f.id)}
                    >
                      ×
                    </button>
                  </span>
                {/each}
                <button
                  type="button"
                  class="chip-clear-btn"
                  data-testid="PostgresWorkbench_filterClear"
                  disabled={queryControlsDisabled}
                  on:click={clearAllFilters}
                >
                  {t(lang, 'pg.filterClear')}
                </button>
              </div>
            {/if}
          {/if}

          {#if exportNotice}
            <div
              class="export-notice"
              class:error={exportNotice.error}
              role="status"
              data-testid="PostgresWorkbench_exportNotice"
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

          {#if dataError}
            <div
              class="error-box result-error"
              class:inline-banner-error={Boolean(tableData)}
              role="alert"
              data-testid="PostgresWorkbench_error"
              data-error-kind={dataError.kind}
              data-error-code={dataError.code || undefined}
            >
              <div class="error-header">
                <span class="error-kind" data-testid="PostgresWorkbench_errorKind">
                  {errorLabel(dataError.kind, lang)}
                </span>
                {#if dataError.code}
                  <span class="error-code" data-testid="PostgresWorkbench_errorCode">
                    {formatErrorCode(dataError, 'postgres')}
                  </span>
                {/if}
                {#if tableData}
                  <button
                    type="button"
                    class="banner-dismiss"
                    aria-label={t(lang, 'tree.dismissError')}
                    on:click={() => onUpdateTab(tabId, { dataError: null, error: null })}
                  >
                    ×
                  </button>
                {/if}
              </div>
              <p class="error-message" data-testid="PostgresWorkbench_errorMessage">
                {dataError.messageKey ? t(lang, dataError.messageKey) : dataError.message}
              </p>
            </div>
          {/if}

          {#if fkHint}
            <div class="warn-banner" role="status" data-testid="PostgresWorkbench_fkHint">
              <span>{t(lang, fkHint)}</span>
              <button
                type="button"
                class="banner-dismiss"
                aria-label={t(lang, 'tree.dismissError')}
                on:click={() => (fkHint = null)}
              >
                ×
              </button>
            </div>
          {/if}

          {#if tableData}
            {#if saveMessage}
              <div class="success-banner" role="status" data-testid="PostgresWorkbench_saveSuccess">
                <span>
                  {t(lang, 'pg.saveSuccess', {
                    inserted: saveMessage.inserted,
                    updated: saveMessage.updated,
                    deleted: saveMessage.deleted,
                  })}
                </span>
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

            {#if !tableData.editable}
              <div class="info-banner" role="status" data-testid="PostgresWorkbench_readOnlyNotice">
                <span>{tableData.readOnlyReason || t(lang, 'pg.readOnlyDefault')}</span>
              </div>
            {:else if tableData.identityMode === 'ctid'}
              <div class="info-banner" role="status" data-testid="PostgresWorkbench_ctidNotice">
                <span>{t(lang, 'pg.ctidNotice')}</span>
              </div>
            {/if}

            {#if tableData.truncated}
              {@const limitText =
                tableData.truncationReason === 'bytes'
                  ? t(lang, 'pg.limitBytes')
                  : t(lang, 'pg.limitRowsDynamic', { limit: effectiveLimit })}
              <div
                class="truncated-banner"
                role="status"
                data-testid="PostgresWorkbench_truncatedNotice"
                data-truncation-reason={tableData.truncationReason || undefined}
              >
                <strong>
                  {t(lang, 'pg.truncatedHeadingPlus', { shown: tableData.rows.length, limit: limitText })}
                </strong>
                <span>{t(lang, 'pg.truncatedDetail')}</span>
              </div>
            {/if}

            <div class="table-wrap">
              <div class="table-scroll" use:observeDataViewport on:scroll={handleDataScroll}>
                <table bind:this={dataTableEl} style={tableColWidthCss}>
                  <thead>
                    <tr>
                      {#if tableData.editable}
                        <th class="action-col"></th>
                      {/if}
                      {#each displayColIndices as colIndex, visIdx (colIndex)}
                        {@const col = tableData.columns[colIndex]}
                        {@const sortInfo = sortInfoFor(col.name, activeSort)}
                        <th
                          class="sortable-th resizable-th"
                          class:col-dragging={draggingColIndex === colIndex}
                          class:col-drop-before={dropTargetCol?.colIndex === colIndex &&
                            dropTargetCol?.position === 'before'}
                          class:col-drop-after={dropTargetCol?.colIndex === colIndex &&
                            dropTargetCol?.position === 'after'}
                          style={headerVarStyle(colIndex)}
                          data-testid="PostgresWorkbench_colHeader"
                          data-col-index={colIndex}
                          data-visual-index={visIdx}
                          on:pointerdown={e => startColumnReorder(colIndex, e)}
                        >
                          <button
                            type="button"
                            class="col-sort-btn"
                            class:sorted={Boolean(sortInfo)}
                            data-testid="PostgresWorkbench_colSort"
                            data-col-name={col.name}
                            data-sort-dir={sortInfo?.direction || undefined}
                            data-sort-priority={sortInfo ? String(sortInfo.priority) : undefined}
                            title={dirtyCount > 0
                              ? t(lang, 'pg.dirtyQueryGuardTitle')
                              : `${col.name}: ${col.typeName} · ${t(lang, 'pg.sortColTitle', { col: col.name })}`}
                            disabled={queryControlsDisabled}
                            on:click={e => toggleColumnSort(col.name, e)}
                          >
                            <span class="col-head">
                              <span class="col-name">{col.name}</span>
                              {#if sortInfo}
                                <span class="sort-indicator">
                                  {#if activeSort.length >= 2}
                                    <span class="sort-priority" data-testid="PostgresWorkbench_sortPriority">
                                      {sortInfo.priority}
                                    </span>
                                  {/if}
                                  {sortInfo.direction === 'asc' ? '▲' : '▼'}
                                </span>
                              {/if}
                              {#if col.isPrimaryKey}
                                <span class="pk-pill" title={t(lang, 'pg.pkBadgeTitle')}>PK</span>
                              {/if}
                              {#if col.isForeignKey}
                                <span class="fk-pill" title={t(lang, 'pg.fkBadgeTitle')}>FK</span>
                              {/if}
                              {#if !col.editable}
                                <span class="ro-pill" title={t(lang, 'pg.colReadOnlyTitle')}>RO</span>
                              {/if}
                            </span>
                            <small class="col-type">{col.typeName}</small>
                          </button>
                          <button
                            type="button"
                            class="col-resizer"
                            class:resizing={resizingCol?.colIndex === colIndex}
                            data-testid="PostgresWorkbench_colResizer"
                            data-col-index={colIndex}
                            aria-label={t(lang, 'pg.resizeColAria', { col: col.name })}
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
                  <!-- svelte-ignore a11y-click-events-have-key-events a11y-no-noninteractive-element-interactions -->
                  <tbody on:click={handleDataTbodyClick} on:dblclick={handleDataTbodyDblclick}>
                    {#each stagedInserts as ins (ins.tempId)}
                      {@const isRowSelected = selectedCell?.kind === 'insert' && selectedCell.tempId === ins.tempId}
                      <tr
                        class="row-inserted"
                        class:row-selected={isRowSelected}
                        data-testid="PostgresWorkbench_insertRow"
                        data-row-selected={isRowSelected ? 'true' : 'false'}
                      >
                        <td class="action-col">
                          <div class="row-action-group">
                            <span class="new-badge">{t(lang, 'pg.newRowBadge')}</span>
                            <button
                              type="button"
                              class="row-icon-btn danger"
                              data-testid="PostgresWorkbench_removeInsertRow"
                              title={t(lang, 'pg.removeInsertRowTitle')}
                              disabled={Boolean(activeBusy)}
                              on:click={() => removeInsertRow(ins.tempId)}
                            >
                              ×
                            </button>
                          </div>
                        </td>
                        {#each displayColIndices as colIndex (colIndex)}
                          {@const col = tableData.columns[colIndex]}
                          {@const isSelected = isRowSelected && selectedCell?.colIndex === colIndex}
                          {@const isEditing =
                            editingCell?.kind === 'insert' &&
                            editingCell.tempId === ins.tempId &&
                            editingCell.colName === col.name}
                          {@const cell = col.editable
                            ? ins.values?.[col.name] || { kind: 'null' }
                            : { kind: 'default' }}
                          {@const colEditorKind = colEditorKinds[colIndex] || 'text'}
                          {@const disp = displayForStagedOrInsertCell(cell, colEditorKind)}
                          {@const boolNorm = disp.boolNorm}
                          <td
                            class:cell-dirty={col.editable}
                            class:cell-selected={isSelected && !isEditing}
                            class:cell-editing={isEditing}
                            style={colVarStyle(colIndex)}
                          >
                            {#if isEditing && editingCell.editorKind === 'boolean'}
                              <div class="cell-editor bool-editor" title={t(lang, 'pg.boolEditorHint')}>
                                <button
                                  type="button"
                                  class="cell-opt bool-opt true-opt"
                                  class:active={boolNorm === 'true'}
                                  data-testid="PostgresWorkbench_boolTrue"
                                  use:focusOnMount
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={() => applyBooleanValue('true')}
                                >
                                  true
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt bool-opt false-opt"
                                  class:active={boolNorm === 'false'}
                                  data-testid="PostgresWorkbench_boolFalse"
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={() => applyBooleanValue('false')}
                                >
                                  false
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt"
                                  class:active={cell.kind === 'null'}
                                  data-testid="PostgresWorkbench_cellSetNull"
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={() => applyCellSpecial({ kind: 'null' })}
                                >
                                  {t(lang, 'pg.cellSetNull')}
                                </button>
                                {#if editingCell.hasDefault}
                                  <button
                                    type="button"
                                    class="cell-opt"
                                    class:active={cell.kind === 'default'}
                                    data-testid="PostgresWorkbench_cellSetDefault"
                                    on:mousedown|preventDefault
                                    on:keydown={handleBooleanKeydown}
                                    on:click={() => applyCellSpecial({ kind: 'default' })}
                                  >
                                    {t(lang, 'pg.cellSetDefault')}
                                  </button>
                                {/if}
                                <button
                                  type="button"
                                  class="cell-opt commit"
                                  data-testid="PostgresWorkbench_cellCommit"
                                  title={t(lang, 'pg.cellCommitTitle')}
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={commitCellEdit}
                                >
                                  ✓
                                </button>
                              </div>
                            {:else if isEditing && editingCell.editorKind === 'text'}
                              <div class="cell-editor">
                                <input
                                  type="text"
                                  class="cell-input"
                                  data-testid="PostgresWorkbench_cellInput"
                                  value={editingText}
                                  use:focusOnMount
                                  on:input={handleCellInput}
                                  on:keydown={handleCellKeydown}
                                />
                                <button
                                  type="button"
                                  class="cell-opt"
                                  class:active={cell.kind === 'null'}
                                  data-testid="PostgresWorkbench_cellSetNull"
                                  on:mousedown|preventDefault
                                  on:click={() => applyCellSpecial({ kind: 'null' })}
                                >
                                  {t(lang, 'pg.cellSetNull')}
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt"
                                  class:active={cell.kind === 'value' && cell.value === ''}
                                  data-testid="PostgresWorkbench_cellSetEmpty"
                                  on:mousedown|preventDefault
                                  on:click={() => applyCellSpecial({ kind: 'value', value: '' })}
                                >
                                  {t(lang, 'pg.cellSetEmpty')}
                                </button>
                                {#if editingCell.hasDefault}
                                  <button
                                    type="button"
                                    class="cell-opt"
                                    class:active={cell.kind === 'default'}
                                    data-testid="PostgresWorkbench_cellSetDefault"
                                    on:mousedown|preventDefault
                                    on:click={() => applyCellSpecial({ kind: 'default' })}
                                  >
                                    {t(lang, 'pg.cellSetDefault')}
                                  </button>
                                {/if}
                                <button
                                  type="button"
                                  class="cell-opt commit"
                                  data-testid="PostgresWorkbench_cellCommit"
                                  title={t(lang, 'pg.cellCommitTitle')}
                                  on:mousedown|preventDefault
                                  on:click={commitCellEdit}
                                >
                                  ✓
                                </button>
                              </div>
                            {:else}
                              <button
                                type="button"
                                class="cell-btn"
                                data-testid="PostgresWorkbench_cell"
                                data-insert-id={ins.tempId}
                                data-col-index={colIndex}
                                data-col-name={col.name}
                                data-selected={isSelected ? 'true' : 'false'}
                                title={col.editable ? cellSelectHint : cellSelectReadOnlyHint}
                                disabled={Boolean(activeBusy) || sessionLost}
                              >
                                {#if !col.editable || cell.kind === 'default'}
                                  <em class="default-cell">{defaultValueLabel}</em>
                                {:else if disp.kind === 'null'}
                                  <em class="null-cell">NULL</em>
                                {:else if boolNorm === 'true'}
                                  <span class="bool-pill bool-true" data-testid="PostgresWorkbench_boolPill" data-bool="true">true</span>
                                {:else if boolNorm === 'false'}
                                  <span class="bool-pill bool-false" data-testid="PostgresWorkbench_boolPill" data-bool="false">false</span>
                                {:else if disp.empty}
                                  <em class="empty-cell">{emptyStringLabel}</em>
                                {:else}
                                  <span class="cell-text">{disp.text}</span>
                                  {#if disp.truncated}
                                    <span class="cell-size-pill" data-testid="PostgresWorkbench_cellSize">{disp.sizeLabel}</span>
                                  {/if}
                                {/if}
                              </button>
                            {/if}
                          </td>
                        {/each}
                      </tr>
                    {/each}

                    {#if dataTopPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={dataColSpan} style:height={`${dataTopPad}px`}></td>
                      </tr>
                    {/if}

                    {#each visibleDataRows as item (item.row.rowId)}
                      {@const row = item.row}
                      {@const rowIndex = item.rowIndex}
                      {@const isDeleted = deletedSet.has(row.rowId)}
                      {@const isRowSelected = selectedCell?.kind === 'existing' && selectedCell.rowId === row.rowId}
                      {@const rowUpdates = stagedUpdates[row.rowId] || null}
                      {@const preRow = getDataRowDisplay(rowIndex, row)}
                      <tr
                        class:row-deleted={isDeleted}
                        class:row-selected={isRowSelected}
                        data-testid="PostgresWorkbench_dataRow"
                        data-row-id={row.rowId}
                        data-row-selected={isRowSelected ? 'true' : 'false'}
                      >
                        {#if tableData.editable}
                          <td class="action-col">
                            {#if isDeleted}
                              <button
                                type="button"
                                class="row-icon-btn undo"
                                data-testid="PostgresWorkbench_undoDeleteRow"
                                title={t(lang, 'pg.undoDeleteRowTitle')}
                                disabled={Boolean(activeBusy) || sessionLost}
                                on:click={() => toggleDeleteRow(row.rowId)}
                              >
                                ↩
                              </button>
                            {:else}
                              <button
                                type="button"
                                class="row-icon-btn danger"
                                data-testid="PostgresWorkbench_deleteRow"
                                title={t(lang, 'pg.deleteRowTitle')}
                                disabled={Boolean(activeBusy) || sessionLost}
                                on:click={() => toggleDeleteRow(row.rowId)}
                              >
                                ×
                              </button>
                            {/if}
                          </td>
                        {/if}
                        {#each displayColIndices as colIndex (colIndex)}
                          {@const col = tableData.columns[colIndex]}
                          {@const stagedCell = rowUpdates ? rowUpdates[col.name] : null}
                          {@const isDirty = Boolean(stagedCell)}
                          {@const colEditorKind = colEditorKinds[colIndex] || 'text'}
                          {@const disp = stagedCell
                            ? displayForStagedOrInsertCell(stagedCell, colEditorKind)
                            : preRow[colIndex]}
                          {@const boolNorm = disp.boolNorm}
                          {@const isSelected = isRowSelected && selectedCell?.colIndex === colIndex}
                          {@const isEditing =
                            editingCell?.kind === 'existing' &&
                            editingCell.rowId === row.rowId &&
                            editingCell.colName === col.name}
                          {@const canEditCell = Boolean(tableData.editable && col.editable && !isDeleted)}
                          <td
                            class:cell-dirty={!isDeleted && isDirty}
                            class:cell-selected={isSelected && !isEditing}
                            class:cell-editing={isEditing}
                            style={colVarStyle(colIndex)}
                          >
                            {#if isEditing && editingCell.editorKind === 'boolean'}
                              <div class="cell-editor bool-editor" title={t(lang, 'pg.boolEditorHint')}>
                                <button
                                  type="button"
                                  class="cell-opt bool-opt true-opt"
                                  class:active={boolNorm === 'true'}
                                  data-testid="PostgresWorkbench_boolTrue"
                                  use:focusOnMount
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={() => applyBooleanValue('true')}
                                >
                                  true
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt bool-opt false-opt"
                                  class:active={boolNorm === 'false'}
                                  data-testid="PostgresWorkbench_boolFalse"
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={() => applyBooleanValue('false')}
                                >
                                  false
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt"
                                  class:active={disp.kind === 'null'}
                                  data-testid="PostgresWorkbench_cellSetNull"
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={() => applyCellSpecial({ kind: 'null' })}
                                >
                                  {t(lang, 'pg.cellSetNull')}
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt commit"
                                  data-testid="PostgresWorkbench_cellCommit"
                                  title={t(lang, 'pg.cellCommitTitle')}
                                  on:mousedown|preventDefault
                                  on:keydown={handleBooleanKeydown}
                                  on:click={commitCellEdit}
                                >
                                  ✓
                                </button>
                              </div>
                            {:else if isEditing && editingCell.editorKind === 'text'}
                              <div class="cell-editor">
                                <input
                                  type="text"
                                  class="cell-input"
                                  data-testid="PostgresWorkbench_cellInput"
                                  value={editingText}
                                  use:focusOnMount
                                  on:input={handleCellInput}
                                  on:keydown={handleCellKeydown}
                                />
                                <button
                                  type="button"
                                  class="cell-opt"
                                  class:active={disp.kind === 'null'}
                                  data-testid="PostgresWorkbench_cellSetNull"
                                  on:mousedown|preventDefault
                                  on:click={() => applyCellSpecial({ kind: 'null' })}
                                >
                                  {t(lang, 'pg.cellSetNull')}
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt"
                                  class:active={disp.empty}
                                  data-testid="PostgresWorkbench_cellSetEmpty"
                                  on:mousedown|preventDefault
                                  on:click={() => applyCellSpecial({ kind: 'value', value: '' })}
                                >
                                  {t(lang, 'pg.cellSetEmpty')}
                                </button>
                                <button
                                  type="button"
                                  class="cell-opt commit"
                                  data-testid="PostgresWorkbench_cellCommit"
                                  title={t(lang, 'pg.cellCommitTitle')}
                                  on:mousedown|preventDefault
                                  on:click={commitCellEdit}
                                >
                                  ✓
                                </button>
                              </div>
                            {:else}
                              <button
                                type="button"
                                class="cell-btn"
                                data-testid="PostgresWorkbench_cell"
                                data-row-id={row.rowId}
                                data-col-index={colIndex}
                                data-col-name={col.name}
                                data-selected={isSelected ? 'true' : 'false'}
                                title={canEditCell ? cellSelectHint : cellSelectReadOnlyHint}
                                disabled={Boolean(activeBusy) || sessionLost}
                              >
                                {#if disp.kind === 'null'}
                                  <em class="null-cell">NULL</em>
                                {:else if boolNorm === 'true'}
                                  <span class="bool-pill bool-true" data-testid="PostgresWorkbench_boolPill" data-bool="true">true</span>
                                {:else if boolNorm === 'false'}
                                  <span class="bool-pill bool-false" data-testid="PostgresWorkbench_boolPill" data-bool="false">false</span>
                                {:else if disp.empty}
                                  <em class="empty-cell">{emptyStringLabel}</em>
                                {:else}
                                  <span class="cell-text">{disp.text}</span>
                                  {#if disp.truncated}
                                    <span class="cell-size-pill" data-testid="PostgresWorkbench_cellSize">{disp.sizeLabel}</span>
                                  {/if}
                                {/if}
                              </button>
                            {/if}
                          </td>
                        {/each}
                      </tr>
                    {/each}

                    {#if dataBottomPad > 0}
                      <tr class="virtual-spacer" aria-hidden="true">
                        <td colspan={dataColSpan} style:height={`${dataBottomPad}px`}></td>
                      </tr>
                    {/if}
                  </tbody>
                </table>
                {#if tableData.rows.length === 0 && stagedInserts.length === 0 && !tableData.truncated}
                  <p class="notice" data-testid="PostgresWorkbench_emptyRows">{t(lang, 'pg.emptyRows')}</p>
                {/if}
              </div>

              {#if isTemporalPopoverOpen && editingCell}
                <div class="temporal-popover-overlay">
                  <button
                    type="button"
                    class="temporal-popover-scrim"
                    aria-label={t(lang, 'pg.temporalApply')}
                    on:click={commitCellEdit}
                  ></button>
                  <div
                    class="temporal-popover"
                    role="dialog"
                    aria-modal="true"
                    aria-label={t(lang, 'pg.temporalPickerAria', { col: editingCell.colName })}
                    data-testid="PostgresWorkbench_temporalPopover"
                    data-editor-kind={editingCell.editorKind}
                    style:left={`${temporalPos.left}px`}
                    style:top={`${temporalPos.top}px`}
                  >
                    <div class="temporal-popover-head">
                      <strong>{editingCell.colName}</strong>
                      <span class="type-tag">{editingCell.typeName}</span>
                    </div>
                    <div class="temporal-popover-body">
                      {#if editingCell.editorKind === 'date'}
                        <input
                          type="date"
                          class="ctrl-input temporal-picker-input"
                          data-testid="PostgresWorkbench_temporalPicker"
                          aria-label={t(lang, 'pg.temporalPickerAria', { col: editingCell.colName })}
                          value={temporalPickerVal}
                          on:input={handleTemporalPickerInput}
                          on:change={handleTemporalPickerInput}
                          on:keydown={handleTemporalInputKeydown}
                        />
                      {:else if editingCell.editorKind === 'time'}
                        <input
                          type="time"
                          step="1"
                          class="ctrl-input temporal-picker-input"
                          data-testid="PostgresWorkbench_temporalPicker"
                          aria-label={t(lang, 'pg.temporalPickerAria', { col: editingCell.colName })}
                          value={temporalPickerVal}
                          on:input={handleTemporalPickerInput}
                          on:change={handleTemporalPickerInput}
                          on:keydown={handleTemporalInputKeydown}
                        />
                      {:else}
                        <input
                          type="datetime-local"
                          step="1"
                          class="ctrl-input temporal-picker-input"
                          data-testid="PostgresWorkbench_temporalPicker"
                          aria-label={t(lang, 'pg.temporalPickerAria', { col: editingCell.colName })}
                          value={temporalPickerVal}
                          on:input={handleTemporalPickerInput}
                          on:change={handleTemporalPickerInput}
                          on:keydown={handleTemporalInputKeydown}
                        />
                      {/if}
                      <input
                        type="text"
                        class="ctrl-input temporal-raw-input"
                        data-testid="PostgresWorkbench_cellInput"
                        aria-label={t(lang, 'pg.temporalRawAria', { col: editingCell.colName })}
                        value={editingText}
                        use:focusOnMount
                        on:input={handleTemporalRawInput}
                        on:keydown={handleTemporalInputKeydown}
                      />
                      {#if editingCell.editorKind === 'timestamptz' || editingCell.isTimeTz}
                        <small class="temporal-hint">{t(lang, 'pg.temporalTzHint')}</small>
                      {/if}
                    </div>
                    <div class="temporal-popover-foot">
                      <div class="temporal-foot-left">
                        <button
                          type="button"
                          class="cell-opt"
                          data-testid="PostgresWorkbench_temporalNow"
                          on:click={applyTemporalNow}
                        >
                          {editingCell.editorKind === 'date' ? t(lang, 'pg.temporalToday') : t(lang, 'pg.temporalNow')}
                        </button>
                        <button
                          type="button"
                          class="cell-opt"
                          class:active={editingCurrentCell?.kind === 'null'}
                          data-testid="PostgresWorkbench_cellSetNull"
                          on:click={() => applyCellSpecial({ kind: 'null' })}
                        >
                          {t(lang, 'pg.cellSetNull')}
                        </button>
                        {#if editingCell.kind === 'insert' && editingCell.hasDefault}
                          <button
                            type="button"
                            class="cell-opt"
                            class:active={editingCurrentCell?.kind === 'default'}
                            data-testid="PostgresWorkbench_cellSetDefault"
                            on:click={() => applyCellSpecial({ kind: 'default' })}
                          >
                            {t(lang, 'pg.cellSetDefault')}
                          </button>
                        {/if}
                      </div>
                      <div class="temporal-foot-right">
                        <button
                          type="button"
                          class="cell-opt"
                          data-testid="PostgresWorkbench_temporalCancel"
                          on:click={cancelCellEdit}
                        >
                          {t(lang, 'pg.temporalCancel')}
                        </button>
                        <button
                          type="button"
                          class="cell-opt commit"
                          data-testid="PostgresWorkbench_temporalApply"
                          on:click={commitCellEdit}
                        >
                          {t(lang, 'pg.temporalApply')}
                        </button>
                      </div>
                    </div>
                  </div>
                </div>
              {/if}

              {#if isJsonModalOpen && editingCell}
                <div class="json-modal-overlay">
                  <button
                    type="button"
                    class="fk-popover-scrim"
                    aria-label={t(lang, 'pg.jsonCancel')}
                    on:click={cancelJsonModal}
                  ></button>
                  <div
                    class="json-modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label={t(lang, 'pg.jsonModalTitle', { col: editingCell.colName })}
                    data-testid="PostgresWorkbench_jsonEditorModal"
                  >
                    <div class="json-modal-head">
                      <div class="json-modal-title-group">
                        <strong>{t(lang, 'pg.jsonModalTitle', { col: editingCell.colName })}</strong>
                        <span class="type-tag">{editingCell.typeName}</span>
                      </div>
                      <button
                        type="button"
                        class="banner-dismiss"
                        aria-label={t(lang, 'pg.jsonCancel')}
                        on:click={cancelJsonModal}
                      >
                        ×
                      </button>
                    </div>
                    <div class="json-modal-toolbar">
                      <span
                        class="json-status-badge"
                        class:valid={jsonModalSpecial === null && Boolean(jsonValidation?.valid)}
                        class:invalid={jsonModalSpecial === null && !jsonValidation?.valid}
                        class:special={jsonModalSpecial !== null}
                        data-testid="PostgresWorkbench_jsonStatus"
                        data-valid={jsonModalSpecial !== null
                          ? 'special'
                          : jsonValidation?.valid
                            ? 'true'
                            : 'false'}
                      >
                        {#if jsonModalSpecial === 'null'}
                          NULL
                        {:else if jsonModalSpecial === 'default'}
                          {t(lang, 'pg.defaultValueLabel')}
                        {:else if jsonValidation?.valid}
                          ✓ {t(lang, 'pg.jsonValid')}
                        {:else}
                          ✕ {t(lang, 'pg.jsonInvalid', { error: jsonValidation?.error || '' })}
                        {/if}
                      </span>
                      <div class="json-toolbar-actions">
                        <button
                          type="button"
                          class="ctrl-btn"
                          data-testid="PostgresWorkbench_jsonFormat"
                          disabled={jsonModalSpecial !== null || !jsonValidation?.valid}
                          on:click={formatJsonModalPretty}
                        >
                          {t(lang, 'pg.jsonFormat')}
                        </button>
                        <button
                          type="button"
                          class="ctrl-btn"
                          data-testid="PostgresWorkbench_jsonMinify"
                          disabled={jsonModalSpecial !== null || !jsonValidation?.valid}
                          on:click={formatJsonModalMinify}
                        >
                          {t(lang, 'pg.jsonMinify')}
                        </button>
                        <button
                          type="button"
                          class="ctrl-btn"
                          class:active-special={jsonModalSpecial === 'null'}
                          data-testid="PostgresWorkbench_jsonSetNull"
                          on:click={() => setJsonModalSpecial('null')}
                        >
                          {t(lang, 'pg.cellSetNull')}
                        </button>
                        {#if editingCell.kind === 'insert' && editingCell.hasDefault}
                          <button
                            type="button"
                            class="ctrl-btn"
                            class:active-special={jsonModalSpecial === 'default'}
                            data-testid="PostgresWorkbench_jsonSetDefault"
                            on:click={() => setJsonModalSpecial('default')}
                          >
                            {t(lang, 'pg.cellSetDefault')}
                          </button>
                        {/if}
                      </div>
                    </div>
                    <div class="json-ace-stage">
                      {#if !usePlainJsonEditor}
                        <div
                          class="json-ace-host"
                          data-testid="PostgresWorkbench_jsonAce"
                          use:mountJsonEditor
                        ></div>
                      {/if}
                      {#if !jsonAceEditor}
                        <textarea
                          class="longtext-textarea json-fallback"
                          style:font-size={`${editorFontSize}px`}
                          aria-label={t(lang, 'pg.jsonModalTitle', { col: editingCell.colName })}
                          spellcheck="false"
                          value={jsonDraftText}
                          on:input={event => {
                            // Keep the selection and undo history if typing starts before Ace loads.
                            usePlainJsonEditor = true;
                            jsonDraftText = event.currentTarget.value;
                            jsonModalSpecial = null;
                          }}
                        ></textarea>
                      {/if}
                    </div>
                    <div class="json-modal-foot">
                      <small>{t(lang, 'pg.jsonHint')}</small>
                      <div class="json-foot-actions">
                        <button
                          type="button"
                          data-testid="PostgresWorkbench_jsonCancel"
                          on:click={cancelJsonModal}
                        >
                          {t(lang, 'pg.jsonCancel')} (Esc)
                        </button>
                        <button
                          type="button"
                          class="primary"
                          data-testid="PostgresWorkbench_jsonApply"
                          disabled={!jsonCanApply}
                          on:click={applyJsonModal}
                        >
                          {t(lang, 'pg.jsonApply')} ({isMac ? '⌘↵' : 'Ctrl↵'})
                        </button>
                      </div>
                    </div>
                  </div>
                </div>
              {/if}

              {#if isLongTextModalOpen && editingCell}
                <div class="json-modal-overlay">
                  <button
                    type="button"
                    class="fk-popover-scrim"
                    aria-label={t(lang, 'pg.textCancel')}
                    on:click={cancelLongTextModal}
                  ></button>
                  <div
                    class="json-modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label={t(lang, 'pg.textModalTitle', { col: editingCell.colName })}
                    data-testid="PostgresWorkbench_textEditorModal"
                  >
                    <div class="json-modal-head">
                      <div class="json-modal-title-group">
                        <strong>{t(lang, 'pg.textModalTitle', { col: editingCell.colName })}</strong>
                        <span class="type-tag">{editingCell.typeName}</span>
                      </div>
                      <button
                        type="button"
                        class="banner-dismiss"
                        aria-label={t(lang, 'pg.textCancel')}
                        on:click={cancelLongTextModal}
                      >
                        ×
                      </button>
                    </div>
                    <div class="json-modal-toolbar">
                      <span class="json-status-badge special" data-testid="PostgresWorkbench_textStatus">
                        {#if textModalSpecial === 'null'}
                          NULL
                        {:else if textModalSpecial === 'default'}
                          {t(lang, 'pg.defaultValueLabel')}
                        {:else}
                          {t(lang, 'pg.textCharCount', {
                            chars: textModalDraft.length.toLocaleString(),
                            size: formatByteSize(getUtf8ByteLength(textModalDraft)),
                          })}
                        {/if}
                      </span>
                      <div class="json-toolbar-actions">
                        <button
                          type="button"
                          class="ctrl-btn"
                          class:active-special={textModalSpecial === 'null'}
                          data-testid="PostgresWorkbench_textSetNull"
                          on:click={() => setLongTextSpecial('null')}
                        >
                          {t(lang, 'pg.cellSetNull')}
                        </button>
                        <button
                          type="button"
                          class="ctrl-btn"
                          class:active-special={textModalSpecial === null && textModalDraft === ''}
                          data-testid="PostgresWorkbench_textSetEmpty"
                          on:click={() => {
                            textModalSpecial = null;
                            textModalDraft = '';
                            textModalTextareaEl?.focus();
                          }}
                        >
                          {t(lang, 'pg.cellSetEmpty')}
                        </button>
                        {#if editingCell.kind === 'insert' && editingCell.hasDefault}
                          <button
                            type="button"
                            class="ctrl-btn"
                            class:active-special={textModalSpecial === 'default'}
                            data-testid="PostgresWorkbench_textSetDefault"
                            on:click={() => setLongTextSpecial('default')}
                          >
                            {t(lang, 'pg.cellSetDefault')}
                          </button>
                        {/if}
                      </div>
                    </div>
                    <div class="longtext-stage">
                      <textarea
                        bind:this={textModalTextareaEl}
                        class="longtext-textarea"
                        style:font-size={`${editorFontSize}px`}
                        aria-label={t(lang, 'pg.textModalTitle', { col: editingCell.colName })}
                        placeholder={textModalSpecial === 'null'
                          ? 'NULL'
                          : textModalSpecial === 'default'
                            ? t(lang, 'pg.defaultValueLabel')
                            : undefined}
                        data-testid="PostgresWorkbench_cellInput"
                        spellcheck="false"
                        use:focusOnMount
                        value={textModalDraft}
                        on:input={e => {
                          textModalDraft = e.currentTarget.value;
                          if (textModalSpecial !== null) textModalSpecial = null;
                        }}
                      ></textarea>
                    </div>
                    <div class="json-modal-foot">
                      <small>{t(lang, 'pg.jsonHint')}</small>
                      <div class="json-foot-actions">
                        <button
                          type="button"
                          data-testid="PostgresWorkbench_textCancel"
                          on:click={cancelLongTextModal}
                        >
                          {t(lang, 'pg.textCancel')} (Esc)
                        </button>
                        <button
                          type="button"
                          class="primary"
                          data-testid="PostgresWorkbench_textApply"
                          on:click={applyLongTextModal}
                        >
                          {t(lang, 'pg.textApply')} ({isMac ? '⌘↵' : 'Ctrl↵'})
                        </button>
                      </div>
                    </div>
                  </div>
                </div>
              {/if}

              {#if fkNavChoices && fkNavChoices.length > 0}
                <div class="fk-popover-overlay">
                  <button
                    type="button"
                    class="fk-popover-scrim"
                    aria-label={t(lang, 'tree.dismissError')}
                    on:click={() => closeFkNavPopover(true)}
                  ></button>
                  <div
                    class="fk-popover"
                    role="dialog"
                    aria-modal="true"
                    aria-label={t(lang, 'pg.fkChooserTitle', { count: fkNavChoices.length })}
                    data-testid="PostgresWorkbench_fkNavPopover"
                  >
                    <div class="fk-popover-head">
                      <strong>
                        {fkNavFilter.trim()
                          ? t(lang, 'pg.fkChooserTitleFiltered', {
                              shown: filteredFkNavChoices.length,
                              total: fkNavChoices.length,
                            })
                          : t(lang, 'pg.fkChooserTitle', { count: fkNavChoices.length })}
                      </strong>
                      <button
                        type="button"
                        class="banner-dismiss"
                        aria-label={t(lang, 'tree.dismissError')}
                        on:click={() => closeFkNavPopover(true)}
                      >
                        ×
                      </button>
                    </div>
                    <div class="fk-popover-filter-bar">
                      <input
                        type="search"
                        class="ctrl-input fk-filter-input"
                        data-testid="PostgresWorkbench_fkNavFilter"
                        aria-label={t(lang, 'pg.fkChooserFilterAria')}
                        placeholder={t(lang, 'pg.fkChooserFilterPlaceholder')}
                        bind:value={fkNavFilter}
                        on:input={() => (fkNavIndex = 0)}
                        use:focusOnMount
                      />
                    </div>
                    <div class="fk-popover-list" bind:this={fkNavListEl}>
                      {#each filteredFkNavChoices as link, idx (`${link.direction}:${link.constraintName}:${idx}`)}
                        {@const mappingText = `${link.localColumns.join(', ')} → ${link.targetColumns.join(', ')} = ${link.localValues.join(', ')}`}
                        <button
                          type="button"
                          class="fk-choice-btn"
                          class:selected={idx === fkNavIndex}
                          data-testid="PostgresWorkbench_fkNavChoice"
                          data-selected={idx === fkNavIndex ? 'true' : 'false'}
                          data-direction={link.direction}
                          title={`${link.targetSchema}.${link.targetTable} · ${mappingText}`}
                          on:click={() => executeFkJump(link)}
                        >
                          <span class="fk-dir-pill" class:outgoing={link.direction === 'outgoing'}>
                            {link.direction === 'outgoing' ? '→' : '←'}
                          </span>
                          <span class="fk-choice-table">{link.targetSchema}.{link.targetTable}</span>
                          <span class="fk-choice-map">{mappingText}</span>
                          <span class="fk-choice-dir-label">
                            {t(
                              lang,
                              link.direction === 'outgoing' ? 'pg.fkDirectionOutgoing' : 'pg.fkDirectionIncoming'
                            )}
                          </span>
                        </button>
                      {:else}
                        <p class="fk-empty">{t(lang, 'pg.fkChooserNoMatch')}</p>
                      {/each}
                    </div>
                    <div class="fk-popover-foot">{t(lang, 'pg.fkChooserHint')}</div>
                  </div>
                </div>
              {/if}
            </div>

            <div class="shortcut-bar" data-testid="PostgresWorkbench_shortcutBar">
              {t(lang, 'pg.shortcutLegend')}
            </div>
          {:else if !activeBusy && !dataError}
            <p class="notice" data-testid="PostgresWorkbench_previewIdle">{t(lang, 'pg.previewIdleNotice')}</p>
          {/if}
        {/if}
      </div>
    </article>
  {:else}
    <article class="query-article">
      <div class="bar">
        <span>{t(lang, 'pg.editorTitle')}</span>
        <small class="shortcut">{t(lang, 'pg.editorHint')}</small>
        <ExecutionTarget {session} />
        <button
          type="button"
          class="primary"
          data-testid="PostgresWorkbench_run"
          disabled={Boolean(activeBusy) || sessionLost}
          on:mousedown|preventDefault
          on:click={runQuery}
        >
          {activeBusy === 'execute' ? t(lang, 'pg.running') : t(lang, 'pg.run')}
        </button>
      </div>
      <div class="editor-host" data-testid="PostgresWorkbench_editor" use:mountEditor></div>
      <div class="bar results-bar">
        <strong data-testid="PostgresWorkbench_source">{sourceLabel}</strong>
        <div class="results-bar-right">
          <span data-testid="PostgresWorkbench_stats">
            {#if activeBusy}
              {activeBusy === 'execute'
                ? t(lang, 'pg.busyExecute')
                : activeBusy === 'switch_database'
                  ? t(lang, 'pg.busySwitchDb')
                  : t(lang, 'pg.busyWorking')}
            {:else if !error && result}
              {formatRowsStats(result, elapsed, lang)}
            {/if}
          </span>
          {#if canExportQuery && hasCustomColumns}
            <button
              type="button"
              class="ctrl-btn reset-cols-btn"
              data-testid="PostgresWorkbench_resetColumns"
              title={t(lang, 'pg.resetColumnsTitle')}
              on:click={resetColumns}
            >
              {t(lang, 'pg.resetColumns')}
            </button>
          {/if}
          {#if canExportQuery}
            <div class="export-menu-group" bind:this={exportMenuHostEl}>
              <div class="dropdown-wrap">
                <button
                  type="button"
                  class="ctrl-btn dropdown-btn"
                  data-testid="PostgresWorkbench_copyMenu"
                  aria-haspopup="menu"
                  aria-expanded={openExportMenu === 'copy'}
                  aria-label={t(lang, 'export.copyMenuAria')}
                  on:click={() => toggleExportMenu('copy')}
                >
                  {t(lang, 'export.copyBtn')} ▾
                </button>
                {#if openExportMenu === 'copy'}
                  <div class="dropdown-menu" role="menu" data-testid="PostgresWorkbench_copyDropdown">
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_copyCsv"
                      on:click={() => copyDatasetAs('csv')}
                    >
                      {t(lang, 'export.copyCsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_copyTsv"
                      on:click={() => copyDatasetAs('tsv')}
                    >
                      {t(lang, 'export.copyTsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_copyJson"
                      on:click={() => copyDatasetAs('json')}
                    >
                      {t(lang, 'export.copyJson')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_copySql"
                      on:click={() => copyDatasetAs('sql')}
                    >
                      {t(lang, 'export.copySql')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_copyMd"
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
                  class="ctrl-btn dropdown-btn"
                  data-testid="PostgresWorkbench_exportMenu"
                  aria-haspopup="menu"
                  aria-expanded={openExportMenu === 'export'}
                  aria-label={t(lang, 'export.exportMenuAria')}
                  on:click={() => toggleExportMenu('export')}
                >
                  {t(lang, 'export.exportBtn')} ▾
                </button>
                {#if openExportMenu === 'export'}
                  <div class="dropdown-menu" role="menu" data-testid="PostgresWorkbench_exportDropdown">
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_exportCsv"
                      on:click={() => exportDatasetAs('csv')}
                    >
                      {t(lang, 'export.fmtCsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_exportTsv"
                      on:click={() => exportDatasetAs('tsv')}
                    >
                      {t(lang, 'export.fmtTsv')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_exportJson"
                      on:click={() => exportDatasetAs('json')}
                    >
                      {t(lang, 'export.fmtJson')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_exportSql"
                      on:click={() => exportDatasetAs('sql')}
                    >
                      {t(lang, 'export.fmtSql')}
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      data-testid="PostgresWorkbench_exportMd"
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
      <div class="results-pane" data-testid="PostgresWorkbench_results">
        {#if exportNotice}
          <div
            class="export-notice"
            class:error={exportNotice.error}
            role="status"
            data-testid="PostgresWorkbench_exportNotice"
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
            data-testid="PostgresWorkbench_error"
            data-error-kind={error.kind}
            data-error-code={error.code || undefined}
          >
            <div class="error-header">
              <span class="error-kind" data-testid="PostgresWorkbench_errorKind">{errorLabel(error.kind, lang)}</span>
              {#if error.code}
                <span class="error-code" data-testid="PostgresWorkbench_errorCode">
                  {formatErrorCode(error, 'postgres')}
                </span>
              {/if}
            </div>
            <p class="error-message" data-testid="PostgresWorkbench_errorMessage">
              {error.messageKey ? t(lang, error.messageKey) : error.message}
            </p>
          </div>
        {:else if result?.columns.length}
          {#if result.truncated}
            {@const limitText = t(lang, result.truncationReason === 'bytes' ? 'pg.limitBytes' : 'pg.limitRows')}
            <div
              class="truncated-banner"
              role="status"
              data-testid="PostgresWorkbench_truncatedNotice"
              data-truncation-reason={result.truncationReason || undefined}
            >
              <strong>
                {result.count > result.rows.length
                  ? t(lang, 'pg.truncatedHeadingOf', {
                      shown: result.rows.length,
                      total: result.count,
                      limit: limitText,
                    })
                  : t(lang, 'pg.truncatedHeadingPlus', { shown: result.rows.length, limit: limitText })}
              </strong>
              <span>{t(lang, 'pg.truncatedDetail')}</span>
            </div>
          {/if}
          <div class="table-scroll" use:observeQueryViewport on:scroll={handleQueryScroll}>
            <table bind:this={queryTableEl} style={tableColWidthCss}>
              <thead>
                <tr>
                  {#each displayColIndices as colIndex, visIdx (colIndex)}
                    {@const col = result.columns[colIndex]}
                    <th
                      class="query-th resizable-th"
                      class:col-dragging={draggingColIndex === colIndex}
                      class:col-drop-before={dropTargetCol?.colIndex === colIndex &&
                        dropTargetCol?.position === 'before'}
                      class:col-drop-after={dropTargetCol?.colIndex === colIndex &&
                        dropTargetCol?.position === 'after'}
                      style={headerVarStyle(colIndex)}
                      data-testid="PostgresWorkbench_colHeader"
                      data-col-index={colIndex}
                      data-visual-index={visIdx}
                      on:pointerdown={e => startColumnReorder(colIndex, e)}
                    >
                      <span class="query-col-label" title={col}>{col}</span>
                      <button
                        type="button"
                        class="col-resizer"
                        class:resizing={resizingCol?.colIndex === colIndex}
                        data-testid="PostgresWorkbench_colResizer"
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
                {#if queryTopPad > 0}
                  <tr class="virtual-spacer" aria-hidden="true">
                    <td colspan={displayColIndices.length} style:height={`${queryTopPad}px`}></td>
                  </tr>
                {/if}
                {#each visibleQueryRows as item (item.rowIndex)}
                  {@const row = getQueryRowDisplay(item.rowIndex, item.rawRow)}
                  <tr>
                    {#each displayColIndices as colIndex (colIndex)}
                      {@const disp = row[colIndex]}
                      <td class="query-cell" style={colVarStyle(colIndex)}>
                        {#if disp === null}
                          <em class="null-cell">NULL</em>
                        {:else}
                          <span class="query-cell-inner">
                            <span class="cell-text">{disp.text}</span>
                            {#if disp.truncated}
                              <span class="cell-size-pill" data-testid="PostgresWorkbench_cellSize">
                                {disp.sizeLabel}
                              </span>
                            {/if}
                          </span>
                        {/if}
                      </td>
                    {/each}
                  </tr>
                {/each}
                {#if queryBottomPad > 0}
                  <tr class="virtual-spacer" aria-hidden="true">
                    <td colspan={displayColIndices.length} style:height={`${queryBottomPad}px`}></td>
                  </tr>
                {/if}
              </tbody>
            </table>
            {#if result.rows.length === 0 && !result.truncated}
              <p class="notice" data-testid="PostgresWorkbench_emptyRows">{t(lang, 'pg.emptyRows')}</p>
            {/if}
          </div>
        {:else if result}
          <p class="notice" data-testid="PostgresWorkbench_statementResult">
            {#if result.count > 0}
              {lang === 'en' && result.count === 1
                ? t(lang, 'pg.statementCompletedAffectedOne')
                : t(lang, 'pg.statementCompletedAffected', { count: result.count })}
            {:else}
              {t(lang, 'pg.statementCompleted')}
            {/if}
          </p>
        {:else if !activeBusy}
          <p class="notice">{t(lang, 'pg.idleNotice')}</p>
        {/if}
      </div>
    </article>
  {/if}

  {#if colDragGhost}
    <div
      class="col-drag-ghost"
      data-testid="PostgresWorkbench_colDragGhost"
      style:left={`${colDragGhost.x}px`}
      style:top={`${colDragGhost.y}px`}
      aria-hidden="true"
    >
      <span class="col-drag-ghost-grip">⋮⋮</span>
      <span class="col-drag-ghost-label">{colDragGhost.label}</span>
    </div>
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
  .bar,
  .bar-actions,
  .preview-title-group {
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
  .query-article {
    display: grid;
    grid-template-rows: 40px minmax(0, 2fr) 38px minmax(0, 3fr);
    grid-template-columns: minmax(0, 1fr);
    height: 100%;
    min-height: 0;
    min-width: 0;
  }
  .preview-article {
    display: grid;
    grid-template-rows: 44px minmax(0, 1fr);
    grid-template-columns: minmax(0, 1fr);
    height: 100%;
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
    gap: 10px;
  }
  .preview-title-group {
    min-width: 0;
    flex: 1;
  }
  .mode-switch {
    flex: none;
    display: inline-flex;
    align-items: center;
    gap: 2px;
    padding: 2px;
    border-radius: 7px;
    background: var(--canvas);
    border: 1px solid var(--line);
  }
  .mode-switch button {
    border: none;
    border-radius: var(--radius);
    background: transparent;
    color: var(--muted);
    padding: 3px 9px;
    font-size: var(--small);
    font-weight: 650;
  }
  .mode-switch button.active {
    background: #2b3847;
    color: var(--text);
  }
  .dirty-pill {
    flex: none;
    font-size: 11px;
    font-weight: 700;
    padding: 2px 8px;
    border-radius: 999px;
    background: #332713;
    border: 1px solid #7d5b20;
    color: #ffd98f;
    white-space: nowrap;
  }
  .stats-text {
    flex: none;
    font-size: 12px;
  }
  .bar-actions {
    flex: none;
    gap: 6px;
  }
  .kind-pill {
    flex: none;
    min-width: 24px;
    text-align: center;
    font-size: 10px;
    font-weight: 700;
    padding: 1px 5px;
    border-radius: 4px;
    background: #22354a;
    color: #82c2ff;
  }
  .kind-pill.view {
    background: #36294a;
    color: #c8a2ff;
  }
  .editor-host {
    min-height: 0;
    min-width: 0;
  }
  .ddl-stage {
    position: relative;
    flex: 1;
    height: 100%;
    min-height: 0;
    min-width: 0;
  }
  .ddl-editor-host {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
  }
  .results-pane {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    overflow: hidden;
  }
  .query-controls-bar {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--gap);
    padding: 6px 12px;
    background: var(--panel);
    border-bottom: 1px solid var(--line);
  }
  .control-group {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    min-width: 0;
  }
  .quick-group {
    flex: 1;
    min-width: 95px;
    max-width: 380px;
  }
  .limit-group {
    margin-left: auto;
  }
  .filter-toggle {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    background: transparent;
    border-color: transparent;
    color: var(--muted);
    white-space: nowrap;
    font-size: 12px;
    padding: 4px 6px;
  }
  .filter-toggle:hover,
  .filter-toggle[aria-expanded='true'],
  .filter-toggle.applied {
    color: #a9d4ff;
    background: #203349;
  }
  .filter-builder[hidden] {
    display: none;
  }
  .filter-builder {
    flex: 1 0 100%;
    flex-wrap: wrap;
    padding: 2px 0;
  }
  .filter-builder select:first-child {
    max-width: min(38%, 240px);
  }
  .filter-builder input {
    max-width: 360px;
  }
  @container (max-width: 410px) {
    .limit-group label {
      display: none;
    }
    .limit-input {
      max-width: 60px;
    }
    .quick-group {
      min-width: 75px;
    }
  }
  .control-label {
    font-size: 11px;
    font-weight: 650;
    color: #93a1af;
    white-space: nowrap;
  }
  .ctrl-input,
  .ctrl-select {
    font: inherit;
    font-size: 12px;
    color: var(--text);
    background: var(--field);
    border: 1px solid var(--control-line);
    border-radius: var(--radius);
    padding: 4px 7px;
    min-width: 0;
  }
  .ctrl-input:focus,
  .ctrl-select:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .ctrl-input:disabled,
  .ctrl-select:disabled {
    opacity: 0.5;
  }
  .limit-input {
    width: 72px;
  }
  .quick-input {
    width: 100%;
  }
  .op-select {
    width: 92px;
  }
  .filter-val-input {
    flex: 1;
    min-width: 90px;
  }
  .ctrl-btn {
    flex: none;
    padding: 4px 9px;
    font-size: var(--small);
    font-weight: 600;
  }
  .filter-chips-bar {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding: 5px 12px;
    background: #14191f;
    border-bottom: 1px solid #28303a;
  }
  .filter-chip {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 1px 7px;
    border-radius: 999px;
    background: #1f3044;
    border: 1px solid #395c84;
    color: #c2e0ff;
    font-size: var(--small);
  }
  .filter-chip span {
    color: inherit;
  }
  .chip-remove {
    border: none;
    background: transparent;
    color: #9bc5ef;
    padding: 0 2px;
    font-size: 13px;
    line-height: 1;
  }
  .chip-clear-btn {
    margin-left: auto;
    padding: 2px 8px;
    font-size: 11px;
  }
  .notice {
    padding: 16px;
    margin: 0;
  }
  .info-banner,
  .success-banner,
  .warn-banner {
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
  .warn-banner {
    background: #2b2213;
    border-bottom-color: #6b4e1e;
  }
  .warn-banner span {
    color: #f3cf88;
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
  .table-wrap {
    position: relative;
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }
  .table-scroll {
    flex: 1;
    min-height: 0;
    overflow: auto;
    contain: layout style;
  }
  table {
    border-spacing: 0;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: var(--data-font-size, 13px);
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
  td.cell-editing {
    width: auto !important;
    min-width: 0 !important;
    max-width: none !important;
  }
  .query-cell-inner {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    max-width: 100%;
    min-width: 0;
    overflow: hidden;
  }
  th {
    position: sticky;
    top: 0;
    background: #252b31;
    z-index: 2;
  }
  th.resizable-th {
    overflow: hidden;
    user-select: none;
    -webkit-user-select: none;
  }
  th.query-th {
    padding-right: 16px;
    cursor: grab;
  }
  th.query-th:active {
    cursor: grabbing;
  }
  .query-col-label {
    display: block;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  th.sortable-th {
    padding: 0;
  }
  th.col-dragging {
    opacity: 0.45;
    background: #1f2b38;
  }
  th.col-drop-before {
    box-shadow: inset 3px 0 0 var(--accent-blue, #4da3ff);
  }
  th.col-drop-after {
    box-shadow: inset -3px 0 0 var(--accent-blue, #4da3ff);
  }
  .col-drag-ghost {
    position: fixed;
    z-index: 60;
    pointer-events: none;
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 260px;
    padding: 5px 10px;
    border-radius: 6px;
    background: #1e2a38;
    border: 1px solid var(--accent-blue, #4da3ff);
    box-shadow: 0 10px 26px rgba(0, 0, 0, 0.55);
    color: var(--text);
    font-size: 12px;
    font-weight: 600;
    white-space: nowrap;
    user-select: none;
    -webkit-user-select: none;
  }
  .col-drag-ghost-grip {
    color: #7cc0ff;
    font-size: 11px;
    line-height: 1;
    letter-spacing: -1px;
    flex: none;
  }
  .col-drag-ghost-label {
    color: var(--text);
    font-weight: 600;
    min-width: 0;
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
    z-index: 4;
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
  .reset-cols-btn {
    color: #9ecaff;
    border-color: #365678;
    background: #1a2838;
  }
  .col-head {
    display: flex;
    align-items: center;
    gap: 5px;
    width: 100%;
    min-width: 0;
    overflow: hidden;
  }
  .col-sort-btn {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    justify-content: center;
    gap: 1px;
    width: 100%;
    height: 100%;
    max-width: 100%;
    overflow: hidden;
    border: none;
    border-radius: 0;
    background: transparent;
    padding: 7px 14px 7px 11px;
    color: inherit;
    font: inherit;
    text-align: left;
    cursor: pointer;
  }
  .col-sort-btn:enabled:hover {
    background: rgba(107, 181, 255, 0.09);
    filter: none;
  }
  .col-sort-btn:enabled:hover .col-name {
    color: #7cc0ff;
  }
  .col-sort-btn.sorted .col-name,
  .sort-indicator {
    color: #6bb5ff;
  }
  .sort-indicator {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    font-size: 10px;
  }
  .sort-priority {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    min-width: 14px;
    height: 14px;
    padding: 0 3px;
    border-radius: 999px;
    background: #1d3650;
    border: 1px solid #3c6996;
    color: #9dd0ff;
    font-size: 9.5px;
    font-weight: 700;
    line-height: 1;
  }
  .sort-add-select {
    max-width: 150px;
    font-size: 12px;
  }
  .sort-chips-bar {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 6px;
    padding: 5px 12px;
    background: #14191f;
    border-bottom: 1px solid #28303a;
  }
  .sort-bar-label {
    font-size: 11px;
    font-weight: 700;
    color: #8fa1b3;
    margin-right: 2px;
  }
  .sort-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 2px 6px 2px 8px;
    border-radius: 999px;
    background: #1c2c3d;
    border: 1px solid #35587c;
    color: #cde6ff;
    font-size: var(--small);
  }
  .sort-chip-priority {
    color: #7cc0ff;
    font-weight: 700;
  }
  .sort-chip-col {
    color: var(--text);
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-weight: 600;
  }
  .sort-chip-btn {
    border: none;
    background: transparent;
    color: #9bc5ef;
    padding: 0 3px;
    font-size: 11px;
    line-height: 1.2;
    border-radius: 3px;
  }
  .sort-chip-btn:enabled:hover {
    background: rgba(124, 192, 255, 0.2);
    color: #ffffff;
    filter: none;
  }
  .sort-chip-btn.remove:enabled:hover {
    background: rgba(255, 110, 128, 0.25);
    color: #ffd5da;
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
    z-index: 35;
    min-width: 170px;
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
  .dropdown-divider {
    height: 1px;
    margin: 3px 4px;
    background: #303b48;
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
  .bool-pill {
    display: inline-flex;
    align-items: center;
    padding: 1px 7px;
    border-radius: 999px;
    font-size: 11.5px;
    font-weight: 700;
    line-height: 1.35;
  }
  .bool-pill.bool-true {
    background: #163628;
    border: 1px solid #2e7556;
    color: #8ee8bd;
  }
  .bool-pill.bool-false {
    background: #252c35;
    border: 1px solid #414d5c;
    color: #a8b6c4;
  }
  .bool-opt.true-opt.active {
    background: #194533;
    border-color: #3a966f;
    color: #a8f5d1;
  }
  .bool-opt.false-opt.active {
    background: #363f4c;
    border-color: #68788d;
    color: #eef4fa;
  }
  .type-tag {
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 11px;
    padding: 1px 6px;
    border-radius: 4px;
    background: #1d2b3b;
    border: 1px solid #354c66;
    color: #9bc8f5;
  }
  .temporal-popover-overlay {
    position: fixed;
    inset: 0;
    z-index: 44;
  }
  .temporal-popover-scrim {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    border: none;
    border-radius: 0;
    padding: 0;
    background: transparent;
    cursor: default;
  }
  .temporal-popover {
    position: fixed;
    z-index: 1;
    width: 340px;
    max-width: calc(100vw - 24px);
    border-radius: 9px;
    background: #1b222a;
    border: 1px solid #485b70;
    box-shadow: 0 18px 44px rgba(0, 0, 0, 0.72);
    overflow: hidden;
  }
  .temporal-popover-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 8px 11px;
    background: #212a34;
    border-bottom: 1px solid #323e4d;
    font-size: 12.5px;
    color: var(--text);
  }
  .temporal-popover-body {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 11px;
  }
  .temporal-picker-input,
  .temporal-raw-input {
    width: 100%;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    font-size: 12.5px;
  }
  .temporal-picker-input {
    color-scheme: dark;
  }
  .temporal-hint {
    font-size: 11px;
    color: #8b9aa8;
  }
  .temporal-popover-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 6px;
    padding: 8px 11px;
    background: #151b22;
    border-top: 1px solid #2b3440;
  }
  .temporal-foot-left,
  .temporal-foot-right {
    display: inline-flex;
    align-items: center;
    gap: 5px;
  }
  .json-modal-overlay {
    position: fixed;
    inset: 0;
    z-index: 46;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 20px;
  }
  .json-modal {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: min(760px, calc(100vw - 36px));
    height: min(560px, calc(100vh - 48px));
    border-radius: 10px;
    background: #1b222a;
    border: 1px solid #485b70;
    box-shadow: 0 24px 60px rgba(0, 0, 0, 0.78);
    overflow: hidden;
  }
  .json-modal-head {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 10px 14px;
    background: #212a34;
    border-bottom: 1px solid #323e4d;
  }
  .json-modal-title-group {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .json-modal-title-group strong {
    color: var(--text);
    font-size: 13.5px;
  }
  .json-modal-toolbar {
    flex: none;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    padding: 7px 14px;
    background: #171d24;
    border-bottom: 1px solid #2b3440;
  }
  .json-status-badge {
    font-size: 11.5px;
    font-weight: 650;
    padding: 2px 8px;
    border-radius: 999px;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .json-status-badge.valid {
    background: #142e23;
    border: 1px solid #2b7355;
    color: #93ecc6;
  }
  .json-status-badge.invalid {
    background: #35181c;
    border: 1px solid #8c3943;
    color: #ffb3bc;
  }
  .json-status-badge.special {
    background: #242c36;
    border: 1px solid #455262;
    color: #b7c4d1;
  }
  .json-toolbar-actions {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex: none;
  }
  .json-toolbar-actions .active-special {
    background: #334a66;
    border-color: var(--focus);
    color: #ffffff;
  }
  .json-ace-stage {
    position: relative;
    flex: 1;
    min-height: 0;
    min-width: 0;
  }
  .json-ace-host,
  .json-fallback {
    box-sizing: border-box;
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
  }
  .json-modal-foot {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    padding: 9px 14px;
    background: #151b22;
    border-top: 1px solid #2b3440;
  }
  .json-modal-foot small {
    font-size: 11.5px;
    color: #8b9aa8;
  }
  .json-foot-actions {
    display: inline-flex;
    align-items: center;
    gap: 8px;
  }
  .col-name {
    color: var(--text);
    font-weight: 600;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .col-type {
    display: block;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-size: 10.5px;
    color: #8895a3;
    font-weight: 400;
  }
  .pk-pill,
  .fk-pill,
  .ro-pill,
  .new-badge {
    font-size: 9.5px;
    font-weight: 700;
    padding: 0 4px;
    border-radius: 3px;
  }
  .pk-pill {
    background: #382c14;
    color: #ffd27a;
  }
  .fk-pill {
    background: #1d2f4a;
    color: #8cc7ff;
  }
  .ro-pill {
    background: #2d333c;
    color: var(--muted);
  }
  .new-badge {
    background: #173a29;
    color: #7ee3bd;
  }
  .action-col {
    width: 34px;
    padding: 4px 6px;
    text-align: center;
  }
  .row-action-group {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .row-icon-btn {
    padding: 1px 6px;
    font-size: 12px;
    line-height: 1.3;
    border-radius: 4px;
  }
  .row-icon-btn.danger:enabled:hover {
    background: #4d2228;
    border-color: #843b45;
    color: #ffd7dc;
  }
  .row-icon-btn.undo {
    background: #233345;
    border-color: #3f5f82;
    color: #b4d9ff;
  }
  tr.row-selected td {
    background: rgba(77, 163, 255, 0.08);
  }
  tr.row-inserted td {
    background: rgba(24, 62, 43, 0.35);
  }
  tr.row-deleted td {
    background: rgba(84, 29, 36, 0.35);
    text-decoration: line-through;
    opacity: 0.72;
  }
  td.cell-dirty {
    background: rgba(112, 82, 24, 0.32);
    box-shadow: inset 0 0 0 1px #8a6420;
  }
  td.cell-selected {
    box-shadow: inset 0 0 0 2px var(--accent-blue);
    background: rgba(77, 163, 255, 0.16);
  }
  td.cell-editing {
    padding: 3px 5px;
    background: #17202a;
    max-width: none;
    overflow: visible;
  }
  .cell-btn {
    display: flex;
    align-items: center;
    gap: 6px;
    width: 100%;
    min-width: 0;
    max-width: 100%;
    min-height: 20px;
    text-align: left;
    border: none;
    border-radius: 3px;
    padding: 1px 2px;
    background: transparent;
    color: inherit;
    font: inherit;
    font-size: var(--data-font-size, 13px);
    white-space: nowrap;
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
  .longtext-stage {
    flex: 1;
    min-height: 0;
    padding: 10px 14px;
    display: flex;
  }
  .longtext-textarea {
    flex: 1;
    width: 100%;
    height: 100%;
    resize: none;
    padding: 10px 12px;
    border-radius: 6px;
    border: 1px solid #334150;
    background: #101419;
    color: var(--text);
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    line-height: 1.5;
    white-space: pre-wrap;
    overflow: auto;
  }
  .longtext-textarea:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  .cell-btn:enabled:hover {
    background: rgba(77, 163, 255, 0.1);
    filter: none;
  }
  .cell-editor {
    display: inline-flex;
    align-items: center;
    gap: 4px;
  }
  .cell-input {
    min-width: 140px;
    padding: 4px 7px;
    font: inherit;
    font-size: var(--data-font-size, 13px);
    color: var(--text);
    background: #101418;
    border: 1px solid var(--focus);
    border-radius: 4px;
  }
  .cell-input:focus {
    outline: none;
  }
  .cell-opt {
    padding: 3px 6px;
    font-size: 11px;
    font-weight: 650;
    border-radius: 4px;
  }
  .cell-opt.active {
    background: #334a66;
    border-color: var(--focus);
    color: #ffffff;
  }
  .cell-opt.commit {
    background: #1c4734;
    border-color: #2f7d5b;
    color: #9be8c7;
  }
  .null-cell {
    color: #8b98a6;
    font-style: italic;
  }
  .empty-cell {
    color: #7ea3c4;
    font-style: italic;
  }
  .default-cell {
    color: #83c9a4;
    font-style: italic;
  }
  .fk-popover-overlay {
    position: fixed;
    inset: 0;
    z-index: 45;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 20px;
  }
  .fk-popover-scrim {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    border: none;
    border-radius: 0;
    padding: 0;
    background: rgba(8, 11, 15, 0.52);
    cursor: pointer;
  }
  .fk-popover {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: min(620px, calc(100vw - 32px));
    max-height: min(76vh, 620px);
    border-radius: 10px;
    background: #1b222a;
    border: 1px solid #485b70;
    box-shadow: 0 22px 54px rgba(0, 0, 0, 0.72);
    overflow: hidden;
  }
  .fk-popover-head {
    flex: none;
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 8px 12px;
    background: #212a34;
    border-bottom: 1px solid #323e4d;
    font-size: var(--ui);
    color: var(--text);
  }
  .fk-popover-filter-bar {
    flex: none;
    padding: 7px 10px;
    background: #171d24;
    border-bottom: 1px solid #2b3440;
  }
  .fk-filter-input {
    width: 100%;
  }
  .fk-popover-list {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
    gap: 2px;
    padding: 6px;
    overflow-y: auto;
  }
  .fk-choice-btn {
    flex: none;
    display: flex;
    align-items: center;
    gap: var(--gap);
    width: 100%;
    padding: 6px 9px;
    border: 1px solid transparent;
    border-radius: var(--radius);
    background: transparent;
    text-align: left;
    min-width: 0;
  }
  .fk-choice-btn.selected {
    background: #24374d;
    border-color: var(--accent-blue);
  }
  .fk-dir-pill {
    flex: none;
    width: 20px;
    height: 20px;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border-radius: var(--radius);
    background: #2b2740;
    color: #cbbdff;
    font-size: 11px;
    font-weight: 700;
  }
  .fk-dir-pill.outgoing {
    background: #1c354c;
    color: #8cc9ff;
  }
  .fk-choice-table {
    flex: none;
    max-width: 42%;
    color: var(--text);
    font-size: var(--ui);
    font-weight: 600;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .fk-choice-map {
    flex: 1;
    min-width: 0;
    color: #93a3b4;
    font-size: 11px;
    font-family: ui-monospace, SFMono-Regular, Menlo, monospace;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .fk-choice-dir-label {
    flex: none;
    font-size: 10.5px;
    color: #97a8b9;
    white-space: nowrap;
  }
  .fk-empty {
    margin: 0;
    padding: 14px 10px;
    text-align: center;
    font-size: 12px;
    color: #8b9aa8;
  }
  .fk-popover-foot {
    flex: none;
    padding: 5px 12px;
    font-size: 11px;
    color: #8b9aa8;
    background: #14191f;
    border-top: 1px solid #2b3440;
    text-align: center;
  }
  .shortcut-bar {
    flex: none;
    padding: 4px 12px;
    font-size: 11px;
    color: #8a98a6;
    background: #151a20;
    border-top: 1px solid #283039;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .more-toggle {
    display: none;
  }
  @container (max-width: 800px) {
    .preview-title-group {
      flex: 1 1 65%;
    }
    .stats-text {
      max-width: 31%;
      overflow: hidden;
      white-space: nowrap;
      text-overflow: ellipsis;
    }
    .preview-title-group strong {
      min-width: 0;
    }
    .bar-actions {
      flex-basis: 100%;
      flex-wrap: wrap;
      position: relative;
    }
    .more-toggle {
      display: block;
      order: 1;
      margin-left: auto;
    }
    .secondary-action {
      display: none;
    }
    .more-open .secondary-action {
      display: block;
      position: absolute;
      right: 0;
      top: 100%;
      z-index: 12;
      box-shadow: 0 5px 15px #0008;
    }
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
