<script>
  import { t } from './i18n.js';
  import { errorLabel } from './ipc.js';

  export let lang = 'ko';
  export let appVersion = '';
  export let status = 'idle';
  export let updateInfo = null;
  export let progress = { downloaded: 0, total: null };
  export let error = null;
  export let onCheck = () => {};
  export let onInstall = () => {};
  export let onClose = () => {};

  $: locked = status === 'downloading' || status === 'installing' || status === 'restarting';
  $: currentVersion = updateInfo?.currentVersion || appVersion || '—';
  $: targetVersion = updateInfo?.version || '';
  $: hasTotal = typeof progress?.total === 'number' && progress.total > 0;
  $: percent = hasTotal ? Math.min(100, Math.round(((progress.downloaded || 0) / progress.total) * 100)) : null;

  function formatBytes(bytes) {
    const value = Number(bytes || 0);
    if (!Number.isFinite(value) || value <= 0) return '0 B';
    if (value < 1024) return `${Math.round(value)} B`;
    if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
    return `${(value / (1024 * 1024)).toFixed(1)} MB`;
  }
</script>

<div
  class="update-card"
  role="dialog"
  aria-modal="true"
  aria-labelledby="update-modal-title"
  data-testid="UpdateModal_root"
>
  <div class="update-header">
    <h2 id="update-modal-title">{t(lang, 'update.modalTitle')}</h2>
    {#if currentVersion !== '—'}
      <span class="version-chip">v{currentVersion}</span>
    {/if}
  </div>

  {#if status === 'checking'}
    <div class="update-state" role="status" data-testid="UpdateModal_checking">
      <span class="spinner" aria-hidden="true"></span>
      <span>{t(lang, 'update.checking')}</span>
    </div>
  {:else if status === 'up-to-date'}
    <div class="update-box ok" role="status" data-testid="UpdateModal_upToDate">
      <div class="update-box-title">{t(lang, 'update.upToDateTitle')}</div>
      <p class="update-box-body">{t(lang, 'update.upToDateBody', { version: currentVersion })}</p>
    </div>
  {:else if status === 'available'}
    <div class="update-box available" data-testid="UpdateModal_available">
      <div class="update-box-title">{t(lang, 'update.availableHeading', { version: targetVersion })}</div>
      <div class="version-diff">
        <span class="ver-badge old">{t(lang, 'update.currentVersion')} v{currentVersion}</span>
        <span class="ver-arrow" aria-hidden="true">→</span>
        <span class="ver-badge new">{t(lang, 'update.newVersion')} v{targetVersion}</span>
      </div>
      {#if updateInfo?.date}
        <div class="release-date">{t(lang, 'update.releasedOn', { date: updateInfo.date })}</div>
      {/if}
    </div>
    <div class="notes-section">
      <div class="notes-label">{t(lang, 'update.releaseNotes')}</div>
      {#if updateInfo?.body}
        <pre class="notes-body">{updateInfo.body}</pre>
      {:else}
        <p class="notes-empty">{t(lang, 'update.noNotes')}</p>
      {/if}
    </div>
  {:else if status === 'downloading' || status === 'installing' || status === 'restarting'}
    <div class="update-box progress-box" role="status" data-testid="UpdateModal_progress">
      <div class="update-box-title">
        {#if status === 'downloading'}
          {#if hasTotal}
            {t(lang, 'update.downloadingProgress', {
              downloaded: formatBytes(progress.downloaded),
              total: formatBytes(progress.total),
              percent,
            })}
          {:else if (progress?.downloaded || 0) > 0}
            {t(lang, 'update.downloadingUnknown', { downloaded: formatBytes(progress.downloaded) })}
          {:else}
            {t(lang, 'update.downloading')}
          {/if}
        {:else if status === 'installing'}
          {t(lang, 'update.installing')}
        {:else}
          {t(lang, 'update.restarting')}
        {/if}
      </div>
      <div class="progress-track" aria-hidden="true">
        {#if status === 'downloading' && hasTotal}
          <div class="progress-fill" style:width={`${percent}%`}></div>
        {:else}
          <div class="progress-fill indeterminate"></div>
        {/if}
      </div>
    </div>
  {:else if status === 'error'}
    <div class="update-box err" role="alert" data-testid="UpdateModal_error">
      <div class="update-box-title">
        {errorLabel(error?.kind || 'connection', lang)}{#if error?.code}
          ({error.code}){/if}
      </div>
      <p class="update-box-body">{error?.message || t(lang, 'app.unexpectedError')}</p>
    </div>
  {/if}

  <div class="update-actions">
    {#if status === 'available'}
      <button type="button" data-testid="UpdateModal_later" on:click={onClose}>
        {t(lang, 'update.later')}
      </button>
      <button type="button" class="primary" data-testid="UpdateModal_install" on:click={onInstall}>
        {t(lang, 'update.installRestart')}
      </button>
    {:else if status === 'up-to-date'}
      <button type="button" data-testid="UpdateModal_checkAgain" on:click={onCheck}>
        {t(lang, 'update.checkAgain')}
      </button>
      <button type="button" class="primary" data-testid="UpdateModal_close" on:click={onClose}>
        {t(lang, 'update.close')}
      </button>
    {:else if status === 'error'}
      <button type="button" data-testid="UpdateModal_retry" on:click={onCheck}>
        {t(lang, 'update.retry')}
      </button>
      <button type="button" class="primary" data-testid="UpdateModal_close" on:click={onClose}>
        {t(lang, 'update.close')}
      </button>
    {:else}
      <button type="button" data-testid="UpdateModal_close" disabled={locked} on:click={onClose}>
        {t(lang, 'update.close')}
      </button>
    {/if}
  </div>
</div>

<style>
  .update-card {
    position: relative;
    z-index: 1;
    width: min(460px, 90vw);
    background: #1d232b;
    color: var(--text);
    border: 1px solid #434f60;
    border-radius: 10px;
    padding: 20px 22px;
    box-shadow: 0 24px 64px rgba(0, 0, 0, 0.65);
    overflow-wrap: anywhere;
  }
  .update-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    margin-bottom: 14px;
  }
  .update-header h2 {
    margin: 0;
    font-size: 16.5px;
    font-weight: 650;
  }
  .version-chip {
    font:
      11.5px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    padding: 2px 7px;
    border-radius: 999px;
    background: #14191f;
    border: 1px solid #303a47;
    color: #9fb0c2;
  }
  .update-state {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 16px 14px;
    border-radius: 8px;
    background: #14191f;
    border: 1px solid #2e3845;
    color: #cbd7e3;
    font-size: 13px;
  }
  .spinner {
    width: 15px;
    height: 15px;
    border-radius: 999px;
    border: 2px solid #3a4756;
    border-top-color: var(--accent-blue);
    animation: update-spin 0.8s linear infinite;
    flex: none;
  }
  @keyframes update-spin {
    to {
      transform: rotate(360deg);
    }
  }
  .update-box {
    padding: 12px 14px;
    border-radius: 8px;
    background: #14191f;
    border: 1px solid #303a47;
  }
  .update-box.ok {
    border-color: #2f5b46;
    background: #14221c;
  }
  .update-box.available {
    border-color: #355880;
    background: #152130;
  }
  .update-box.err {
    border-color: #7c3840;
    background: #221619;
  }
  .update-box-title {
    font-size: 13.5px;
    font-weight: 600;
    color: #f0f5fa;
  }
  .update-box.ok .update-box-title {
    color: #8ee6ba;
  }
  .update-box.err .update-box-title {
    color: #ffa6a6;
  }
  .update-box-body {
    margin: 6px 0 0;
    font-size: 12.5px;
    line-height: 1.55;
    color: #c2cedb;
  }
  .version-diff {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 8px;
    margin-top: 9px;
  }
  .ver-badge {
    font:
      11.5px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    padding: 2px 8px;
    border-radius: 5px;
  }
  .ver-badge.old {
    background: #202833;
    color: #aebbc9;
  }
  .ver-badge.new {
    background: #1e3b5c;
    color: #9ad0ff;
    font-weight: 600;
  }
  .ver-arrow {
    color: #798a9c;
  }
  .release-date {
    margin-top: 8px;
    font-size: 11.5px;
    color: #94a5b7;
  }
  .notes-section {
    margin-top: 12px;
  }
  .notes-label {
    font-size: 11.5px;
    font-weight: 600;
    color: #98a8b9;
    margin-bottom: 6px;
  }
  .notes-body {
    margin: 0;
    max-height: 180px;
    overflow-y: auto;
    padding: 10px 12px;
    border-radius: 7px;
    background: #12171d;
    border: 1px solid #2b3440;
    color: #cfd9e4;
    font:
      12px/1.55 system-ui,
      -apple-system,
      sans-serif;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .notes-empty {
    margin: 0;
    font-size: 12px;
    color: #8b9baa;
  }
  .progress-box {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .progress-track {
    position: relative;
    height: 7px;
    border-radius: 999px;
    background: #252f3b;
    overflow: hidden;
  }
  .progress-fill {
    height: 100%;
    border-radius: 999px;
    background: var(--accent-blue);
    transition: width 120ms ease-out;
  }
  .progress-fill.indeterminate {
    width: 38%;
    animation: update-slide 1.15s ease-in-out infinite;
  }
  @keyframes update-slide {
    0% {
      transform: translateX(-110%);
    }
    100% {
      transform: translateX(280%);
    }
  }
  .update-actions {
    display: flex;
    justify-content: flex-end;
    gap: var(--gap);
    margin-top: 18px;
  }
  .update-actions button {
    color: #dce6f0;
    border: 1px solid #465365;
    background: var(--control);
    padding: 7px 13px;
    border-radius: var(--radius);
    font: inherit;
    font-size: 12.5px;
    cursor: pointer;
  }
  .update-actions button.primary {
    background: var(--accent-blue);
    border-color: var(--accent-blue);
    color: #101820;
    font-weight: 600;
  }
  .update-actions button:enabled:hover {
    filter: brightness(1.09);
  }
  .update-actions button:disabled {
    opacity: 0.5;
    cursor: default;
  }
</style>
