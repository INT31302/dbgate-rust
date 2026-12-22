<script>
  import { connectionColor, connectionName } from './connectionAppearance.js';
  import { locale, t } from './i18n.js';

  export let session;
  $: database = session.engine === 'redis' ? 'db' + session.info.db : session.info.database;
  $: target = connectionName(session) + ' / ' + database;
</script>

<div
  class="destination"
  style:color={connectionColor(session)}
  title={target + ' @ ' + session.info.host + ':' + session.info.port}
  data-testid="ExecutionTarget_name"
>
  {#if session.production}<strong>⚠ {t($locale, 'ux.production')}</strong>{/if}
  <span>{target}</span>
</div>

<style>
  .destination {
    display: flex;
    align-items: center;
    min-width: 0;
    gap: 6px;
    margin-left: auto;
    white-space: nowrap;
    font-size: 12px;
  }
  strong {
    color: #ffaaaa;
    background: #49232a;
    padding: 2px 5px;
    border-radius: 4px;
  }
  span {
    overflow: hidden;
    text-overflow: ellipsis;
  }
</style>
