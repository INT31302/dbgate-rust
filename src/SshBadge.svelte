<script>
  import { locale, t } from './i18n.js';

  export let tunnel;
</script>

{#if tunnel}
  <span
    data-testid={$$props['data-testid']}
    title={t($locale, 'connect.sshBadgeTitle', {
      user: tunnel.user,
      host: tunnel.host,
      port: tunnel.port,
      authMode: t(
        $locale,
        tunnel.authMode === 'keyFile' ? 'connect.sshAuthLabel.keyFile' : 'connect.sshAuthLabel.password'
      ),
    })}
  >
    SSH · {tunnel.host}:{tunnel.port}
  </span>
{/if}

<style>
  span {
    font-size: var(--small);
    font-weight: 600;
    padding: 2px 8px;
    border-radius: 999px;
    background: #1d2740;
    border: 1px solid #3f5894;
    color: #a9c7ff;
    max-width: 22ch;
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
</style>
