<script>
  import EngineIcon from './EngineIcon.svelte';
  import { tick } from 'svelte';
  import { connectionColor, connectionName } from './connectionAppearance.js';
  import { locale, t } from './i18n.js';

  export let sessions;
  export let activeConnectionId;
  export let onChoose;
  export let onClose;

  const pageSize = 60;
  let limit = pageSize;
  let query = '';
  let selected = 0;
  let list;

  function objects(session) {
    if (session.sessionLost || session.busy === 'switch_database' || session.busy === 'disconnect') return [];
    const pg = session.engine === 'postgres';
    const database = pg ? session.info.database : 'db' + session.info.db;
    const alias = connectionName(session);
    const context = alias + ' / ' + database;
    const host = session.info.host + ':' + session.info.port;
    const scope = (context + ' ' + host).toLowerCase();
    return (pg ? session.relations : session.keys).map(item => {
      const name = pg ? item.name : item.key;
      const label = pg ? item.schema + '.' + name : name;
      return {
        key: `${session.id}\0${pg ? 'pg' : 'redis'}\0${label}`,
        session,
        item,
        label,
        context,
        host,
        scope,
        name: name.toLowerCase(),
        path: label.toLowerCase(),
      };
    });
  }

  function search(entries, text) {
    const phrase = text.trim().toLowerCase();
    if (!phrase) return entries;
    const tokens = phrase.split(/\s+/);
    const exact = [],
      prefixes = [],
      other = [];
    for (const entry of entries) {
      if (!tokens.every(token => entry.path.includes(token) || entry.scope.includes(token))) continue;
      if (entry.name === phrase || entry.path === phrase) exact.push(entry);
      else if (entry.name.startsWith(phrase)) prefixes.push(entry);
      else other.push(entry);
    }
    return [...exact, ...prefixes, ...other];
  }

  $: lang = $locale;
  $: entries = [...sessions]
    .sort((a, b) => Number(b.id === activeConnectionId) - Number(a.id === activeConnectionId))
    .flatMap(objects);
  $: results = search(entries, query);
  $: visible = results.slice(0, limit);
  $: current = Math.min(selected, visible.length - 1);
  $: redisKeyBadge = t(lang, 'shell.tabKeyBadge');
  $: prodBadge = t(lang, 'ux.production');

  function reset() {
    selected = 0;
    limit = pageSize;
    list.scrollTop = 0;
  }

  async function navigate(event) {
    if (event.isComposing || event.keyCode === 229 || !results.length) return;
    if (event.key === 'Enter') {
      event.preventDefault();
      onChoose(visible[current]);
      return;
    }
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    event.preventDefault();
    selected = Math.max(0, Math.min(results.length - 1, current + (event.key === 'ArrowDown' ? 1 : -1)));
    if (selected >= limit) limit += pageSize;
    await tick();
    list?.children[selected]?.scrollIntoView({ block: 'nearest' });
  }
</script>

<div class="search">
  <svg
    width="18"
    height="18"
    viewBox="0 0 20 20"
    stroke="currentColor"
    fill="none"
    stroke-width="1.7"
    aria-hidden="true"
  >
    <circle cx="8" cy="8" r="6" /><path d="m13 13 5 5" />
  </svg>
  <input
    type="text"
    role="combobox"
    aria-label={t($locale, 'ux.findObject')}
    aria-expanded="true"
    aria-autocomplete="list"
    aria-controls="finder-results"
    aria-activedescendant={current >= 0 ? 'finder-' + current : undefined}
    data-testid="ObjectFinder_search"
    placeholder={t($locale, 'ux.findPlaceholder')}
    autocomplete="off"
    spellcheck="false"
    bind:value={query}
    on:input={reset}
    on:keydown={navigate}
  />
  <button type="button" on:click={onClose} aria-label={t($locale, 'connect.cancel')} data-testid="ObjectFinder_close"
    >Esc</button
  >
</div>
<div
  class="results"
  bind:this={list}
  role="listbox"
  id="finder-results"
  aria-label={t($locale, 'ux.findObject')}
  on:scroll={() => {
    if (limit < results.length && list.scrollHeight - list.scrollTop - list.clientHeight < 100) limit += pageSize;
  }}
>
  {#each visible as entry, index (entry.key)}
    {@const pg = entry.session.engine === 'postgres'}
    <button
      type="button"
      role="option"
      id={'finder-' + index}
      aria-selected={current === index}
      tabindex="-1"
      data-testid="ObjectFinder_result"
      class="result"
      style:--accent={connectionColor(entry.session)}
      title={entry.label + ' · ' + entry.context + ' @ ' + entry.host}
      on:mousedown|preventDefault
      on:click={() => onChoose(entry)}
    >
      <EngineIcon engine={entry.session.engine} />
      <span class="kind">{pg ? t(lang, 'pg.kind.' + entry.item.kind) : redisKeyBadge}</span>
      <strong>{entry.label}</strong>
      {#if entry.session.production}<span class="prod">⚠ {prodBadge}</span>{/if}
      <span class="context">{entry.context}</span>
    </button>
  {/each}
</div>
{#if !results.length}
  <p role="status">{t($locale, 'ux.findEmpty')}</p>
{/if}
<footer>
  <span>{t($locale, 'ux.findHint')}</span>
  <span role="status">{t($locale, 'ux.findCount', { count: results.length })}</span>
</footer>

<style>
  .search,
  .result,
  footer {
    display: flex;
    align-items: center;
    gap: 10px;
  }
  .search {
    padding: 12px 15px;
    color: #8bbdf2;
    border-bottom: 1px solid #35404d;
  }
  input {
    flex: 1;
    min-width: 0;
    background: transparent;
    border: none;
    outline: none;
    font: inherit;
    font-size: 15px;
    color: var(--text);
  }
  input::placeholder {
    color: #9baaba;
  }
  button {
    font: inherit;
    cursor: pointer;
  }
  .search button {
    color: #bfccda;
    border: 1px solid #44515e;
    border-radius: 4px;
    padding: 3px 6px;
    font-size: 11px;
    background: #222b35;
  }
  .results {
    padding: 5px;
    max-height: min(48vh, 380px);
    overflow-y: auto;
  }
  .result {
    border: none;
    padding: 10px;
    border-radius: var(--radius);
    width: 100%;
    background: transparent;
    text-align: left;
    color: #dce6ee;
  }
  .result:hover {
    background: #232e3b;
  }
  .result[aria-selected='true'] {
    background: #283d55;
    box-shadow: inset 3px 0 #69b4ff;
  }
  .kind {
    color: #afbed0;
    min-width: 45px;
    font-size: 11px;
  }
  strong {
    flex: 1;
    font:
      13px ui-monospace,
      monospace;
  }
  .context,
  strong {
    text-overflow: ellipsis;
    overflow: hidden;
    white-space: nowrap;
  }
  .context {
    color: var(--accent);
    max-width: 42%;
    font-size: 12px;
  }
  .prod {
    font-size: 11px;
    color: #ff9d9d;
  }
  p {
    padding: 16px;
    text-align: center;
    color: #bdc9d6;
  }
  footer {
    justify-content: space-between;
    padding: 9px 15px;
    border-top: 1px solid #35404d;
    font-size: 12px;
    color: #aebdce;
  }
</style>
