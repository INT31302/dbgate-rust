<script context="module">
  export function engineName(engine) {
    return engine === 'postgres' ? 'PostgreSQL' : 'Redis';
  }
</script>

<script>
  import { locale, t } from './i18n.js';

  export let engine;
  export let version = null;

  $: name = engineName(engine);
  $: title = version
    ? t($locale, engine === 'postgres' ? 'pg.serverVersionTitle' : 'redis.serverVersionTitle', { version })
    : name;
</script>

<span {title} data-testid={$$props['data-testid']}>
  <img
    src={engine === 'postgres' ? './postgres.svg' : './redis.svg'}
    alt={name}
    width={version ? 16 : 18}
    height={version ? 16 : 18}
    draggable="false"
    data-testid="EngineIcon_logo"
  />
  {#if version}{version}{/if}
</span>

<style>
  span {
    display: inline-flex;
    align-items: center;
    flex: none;
    gap: 4px;
    color: #c2ccd6;
    font-size: var(--small);
    white-space: nowrap;
  }
  img {
    display: block;
    object-fit: contain;
  }
</style>
