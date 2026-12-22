<script>
  import EngineIcon from './EngineIcon.svelte';
  import { locale, t } from './i18n.js';
  import { loadAppearance } from './connectionAppearance.js';

  export let savedProfiles;
  export let recentProfileIds;
  export let connectingProfileIds;
  export let deletingProfileIds;
  export let savedProfileErrors;
  export let onConnect;

  let showAll = false;
  $: lang = $locale;
  $: profiles = new Map(savedProfiles.map(profile => [profile.id, profile]));
  $: recent = recentProfileIds.map(id => profiles.get(id)).filter(Boolean);
  $: showRecent = !showAll && recent.length > 0;
</script>

<div class="start" data-testid="SavedConnections_root">
  <div class="heading">
    <h2 role="status">
      {t(
        lang,
        connectingProfileIds.size
          ? 'tree.savedConnecting'
          : showRecent
            ? 'shell.recentConnections'
            : 'shell.savedConnections'
      )}
    </h2>
    {#if recent.length && recent.length < savedProfiles.length}
      <button type="button" class="toggle" data-testid="SavedConnections_toggle" on:click={() => (showAll = !showAll)}>
        {t(lang, showRecent ? 'shell.allConnections' : 'shell.recentConnections')}
      </button>
    {/if}
  </div>
  <div class="saved-list">
    {#each showRecent ? recent : savedProfiles as profile (profile.id)}
      {@const appearance = loadAppearance(profile.id)}
      {@const db = profile.engine === 'redis' ? 'db' + (profile.db ?? 0) : profile.database || profile.user}
      {@const target = profile.host + ':' + profile.port}
      {@const error = savedProfileErrors[profile.id]}
      <button
        class="saved-option"
        type="button"
        data-testid="SavedConnections_open"
        disabled={connectingProfileIds.has(profile.id) || deletingProfileIds.has(profile.id)}
        on:click={() => onConnect(profile)}
      >
        <EngineIcon engine={profile.engine} />
        <span class="saved-summary">
          <strong>{profile.name || target} / {db}</strong>
          {#if profile.name}<small title={target}>{target}</small>{/if}
          {#if error}<small class="error" title={error.message}>{error.message}</small>{/if}
        </span>
        {#if appearance.production}<span class="prod">⚠ {t(lang, 'ux.production')}</span>{/if}
        <span>{t(lang, connectingProfileIds.has(profile.id) ? 'tree.savedConnecting' : 'tree.savedConnect')}</span>
      </button>
    {/each}
  </div>
</div>

<style>
  .start {
    min-height: 0;
    height: 100%;
    display: flex;
    flex-direction: column;
    justify-content: center;
    align-items: center;
    padding: 24px;
  }
  .heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    width: min(100%, 440px);
    gap: var(--gap);
  }
  h2 {
    margin: 0;
    color: var(--text);
    font-size: 18px;
  }
  .toggle {
    background: none;
    border: 0;
    color: #9acaff;
    font: inherit;
    font-size: 12px;
    cursor: pointer;
  }
  .toggle:hover {
    text-decoration: underline;
  }
  .prod,
  .saved-summary .error {
    color: #ff9999;
    font-size: 11px;
  }
  .saved-list {
    width: min(100%, 440px);
    margin-top: 10px;
    overflow-y: auto;
  }
  .saved-option {
    display: flex;
    align-items: center;
    gap: 12px;
    padding: 12px;
    width: 100%;
    background: transparent;
    color: #9acaff;
    border: none;
    border-bottom: 1px solid #303b47;
    font: inherit;
    font-size: 13px;
    cursor: pointer;
  }
  .saved-option:hover,
  .saved-option:focus-visible {
    background: #202a35;
  }
  .saved-option:disabled {
    opacity: 0.65;
    cursor: default;
  }
  .saved-summary {
    flex: 1;
    min-width: 0;
    text-align: left;
    color: var(--text);
  }
  .saved-summary strong,
  .saved-summary small {
    display: block;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .saved-summary small {
    margin-top: 4px;
    color: var(--muted);
  }
</style>
