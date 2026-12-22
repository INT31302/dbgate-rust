<script>
  import EngineIcon from './EngineIcon.svelte';
  import { createEventDispatcher, onDestroy, tick } from 'svelte';
  import { colors, loadAppearance, saveAppearance } from './connectionAppearance.js';
  import { locale, t } from './i18n.js';
  import { errorLabel, formatErrorCode, formatSslModeBadge, invokeTauri, isLocalHost, normalizeError } from './ipc.js';

  export let initialDraft = null;
  export let folders = [];
  export let canCancel = false;
  export let modalMode = false;

  const dispatch = createEventDispatcher();

  let engine = 'postgres';
  let mode = 'params';

  // Saved profile fields
  let editingProfileId = null;
  let editingProfileEngine = null;
  let editingConnectionId = null;
  let profileName = '';
  let appearance = loadAppearance(null);
  let feedback;
  $: if (testResult || error) revealFeedback();

  async function revealFeedback() {
    await tick();
    feedback?.scrollIntoView({ block: 'nearest' });
  }
  let folderId = '';
  let saveProfile = true;
  let saveSecrets = false;
  let hasSavedPassword = false;
  let hasSavedSshPassword = false;
  let hasSavedSshPassphrase = false;
  let hasSavedClientKeyPassword = false;

  // PostgreSQL fields
  let host = 'localhost';
  let port = '5432';
  let databaseName = '';
  let user = 'postgres';
  let password = '';
  let pgUseSsl = true;
  let sslMode = 'prefer';
  let sslModeTouched = false;
  let pgSslCaCertPath = '';
  let pgSslClientCertPath = '';
  let pgSslClientKeyPath = '';
  let pgSslClientKeyPassword = '';
  let uri = '';

  // Both engines use the same SSH tunnel settings.
  let sshEnabled = false;
  let sshHost = '127.0.0.1';
  let sshPort = '22';
  let sshUser = '';
  let sshAuthMode = 'password';
  let sshPassword = '';
  let sshPrivateKeyPath = '';
  let sshPassphrase = '';
  let sshStrictHostKeyCheck = false;

  // Redis fields
  let redisHost = 'localhost';
  let redisPort = '6379';
  let redisDb = '';
  let redisUsername = '';
  let redisPassword = '';
  let redisTls = true;
  let redisTlsVerify = true;
  let redisUri = '';
  let redisUriTlsVerify = true;
  let redisSslCaCertPath = '';
  let redisSslClientCertPath = '';
  let redisSslClientKeyPath = '';
  let redisSslClientKeyPassword = '';

  let busyAction = '';
  let pickingFile = '';
  let error = null;
  let testResult = null;
  let appliedDraftRef = null;

  function blurActivePasswordInput() {
    if (
      typeof document !== 'undefined' &&
      document.activeElement &&
      typeof document.activeElement.blur === 'function' &&
      document.activeElement.tagName === 'INPUT' &&
      document.activeElement.type === 'password'
    ) {
      document.activeElement.blur();
    }
  }

  function clearSecrets() {
    blurActivePasswordInput();
    password = '';
    uri = '';
    pgSslClientKeyPassword = '';
    sshPassword = '';
    sshPassphrase = '';
    redisPassword = '';
    redisUri = '';
    redisSslClientKeyPassword = '';
  }

  function resetForm() {
    clearSecrets();
    engine = 'postgres';
    mode = 'params';
    editingProfileId = null;
    editingProfileEngine = null;
    editingConnectionId = null;
    appearance = loadAppearance(null);
    profileName = '';
    folderId = '';
    saveProfile = true;
    saveSecrets = false;
    hasSavedPassword = false;
    hasSavedSshPassword = false;
    hasSavedSshPassphrase = false;
    hasSavedClientKeyPassword = false;
    host = 'localhost';
    port = '5432';
    databaseName = '';
    user = 'postgres';
    pgUseSsl = true;
    sslMode = 'prefer';
    sslModeTouched = false;
    pgSslCaCertPath = '';
    pgSslClientCertPath = '';
    pgSslClientKeyPath = '';
    sshEnabled = false;
    sshHost = '127.0.0.1';
    sshPort = '22';
    sshUser = '';
    sshAuthMode = 'password';
    sshPrivateKeyPath = '';
    sshStrictHostKeyCheck = false;
    redisHost = 'localhost';
    redisPort = '6379';
    redisDb = '';
    redisUsername = '';
    redisTls = true;
    redisTlsVerify = true;
    redisUriTlsVerify = true;
    redisSslCaCertPath = '';
    redisSslClientCertPath = '';
    redisSslClientKeyPath = '';
    error = null;
    testResult = null;
  }

  onDestroy(() => {
    clearSecrets();
    testResult = null;
    dispatch('busyChange', false);
  });

  function applyDraft(draft) {
    if (!draft) return;
    engine = draft.engine === 'redis' ? 'redis' : 'postgres';
    mode = 'params';
    error = draft.initialError || null;
    testResult = null;

    // Strictly clear all secret fields on any draft pre-fill.
    clearSecrets();

    editingProfileId = draft.profileId || null;
    editingProfileEngine = editingProfileId ? engine : null;
    editingConnectionId = draft.editingConnectionId || null;
    appearance = loadAppearance(draft.profileId, draft.appearance);
    profileName = draft.name || '';
    folderId = draft.folderId || '';
    saveProfile = draft.saveProfile !== undefined ? Boolean(draft.saveProfile) : true;
    saveSecrets = draft.saveSecrets !== undefined ? Boolean(draft.saveSecrets) : false;
    hasSavedPassword = Boolean(draft.hasSavedPassword);
    hasSavedSshPassword = Boolean(draft.hasSavedSshPassword);
    hasSavedSshPassphrase = Boolean(draft.hasSavedSshPassphrase);
    hasSavedClientKeyPassword = Boolean(draft.hasSavedClientKeyPassword);

    sshEnabled = Boolean(draft.sshTunnel);
    sshHost = draft.sshTunnel?.host || '127.0.0.1';
    sshPort = String(draft.sshTunnel?.port || 22);
    sshUser = draft.sshTunnel?.user || '';
    sshAuthMode = draft.sshTunnel?.authMode === 'keyFile' ? 'keyFile' : 'password';
    sshPrivateKeyPath = draft.sshTunnel?.privateKeyPath || '';
    sshStrictHostKeyCheck = Boolean(draft.sshTunnel?.strictHostKeyCheck);

    if (engine === 'postgres') {
      host = draft.host || 'localhost';
      port = String(draft.port || 5432);
      databaseName = draft.database || '';
      user = draft.user || 'postgres';
      pgSslCaCertPath = draft.sslCerts?.caCertPath || '';
      pgSslClientCertPath = draft.sslCerts?.clientCertPath || '';
      pgSslClientKeyPath = draft.sslCerts?.clientKeyPath || '';
      const draftUseSsl = draft.sslMode !== 'disable';
      pgUseSsl = draftUseSsl;
      const defaultForHost = isLocalHost(host) && !pgSslCaCertPath.trim() ? 'prefer' : 'verify-full';
      const validSslModes = ['prefer', 'require', 'verify-ca', 'verify-full'];
      if (draftUseSsl) {
        sslMode = validSslModes.includes(draft.sslMode) ? draft.sslMode : defaultForHost;
        sslModeTouched = sslMode !== defaultForHost;
      } else {
        sslMode = defaultForHost;
        sslModeTouched = false;
      }
    } else {
      redisHost = draft.host || 'localhost';
      redisPort = String(draft.port || 6379);
      redisDb = draft.db !== undefined && draft.db !== null ? String(draft.db) : '';
      redisUsername = draft.username || '';
      redisTls = Boolean(draft.tls);
      redisTlsVerify = draft.tls ? Boolean(draft.tlsVerify ?? true) : true;
      redisSslCaCertPath = draft.sslCerts?.caCertPath || '';
      redisSslClientCertPath = draft.sslCerts?.clientCertPath || '';
      redisSslClientKeyPath = draft.sslCerts?.clientKeyPath || '';
    }
  }

  $: if (initialDraft !== appliedDraftRef) {
    appliedDraftRef = initialDraft;
    if (initialDraft) {
      applyDraft(initialDraft);
    } else {
      resetForm();
    }
  }

  $: lang = $locale;
  $: busy = Boolean(busyAction);
  $: locked = busy || Boolean(pickingFile);
  $: dispatch('busyChange', locked);
  $: isEditingProfile = Boolean((editingProfileId || editingConnectionId) && !initialDraft?.sessionLostReconnect);
  $: isEditingActiveConnection = Boolean(editingConnectionId && !initialDraft?.sessionLostReconnect);
  $: hasAnySavedSecret = Boolean(
    hasSavedPassword || hasSavedSshPassword || hasSavedSshPassphrase || hasSavedClientKeyPassword
  );
  $: showKeychainRemoveHint = Boolean(editingProfileId && saveProfile && !saveSecrets && hasAnySavedSecret);
  $: pgPasswordPlaceholder =
    editingProfileId && saveProfile && saveSecrets && hasSavedPassword
      ? t(lang, 'connect.keychainSavedPlaceholder')
      : t(lang, 'connect.pgPasswordPlaceholder');
  $: sshPasswordPlaceholder =
    editingProfileId && saveProfile && saveSecrets && hasSavedSshPassword
      ? t(lang, 'connect.keychainSavedPlaceholder')
      : t(lang, 'connect.sshPasswordPlaceholder');
  $: sshPassphrasePlaceholder =
    editingProfileId && saveProfile && saveSecrets && hasSavedSshPassphrase
      ? t(lang, 'connect.keychainSavedPlaceholder')
      : t(lang, 'connect.sshPassphrasePlaceholder');
  $: sslKeyPasswordPlaceholder =
    editingProfileId && saveProfile && saveSecrets && hasSavedClientKeyPassword
      ? t(lang, 'connect.keychainSavedPlaceholder')
      : t(lang, 'connect.sslClientKeyPasswordPlaceholder');
  $: redisPasswordPlaceholder =
    editingProfileId && saveProfile && saveSecrets && hasSavedPassword
      ? t(lang, 'connect.keychainSavedPlaceholder')
      : t(lang, 'connect.redisPasswordPlaceholder');

  // PostgreSQL SSL mode auto-selection (remote host or custom CA auto-upgrades to verify-full unless touched)
  $: isPgRemoteHost = Boolean(host.trim()) && !isLocalHost(host);
  $: hasPgCaCert = Boolean(pgSslCaCertPath.trim());
  $: recommendedPgSslMode = isPgRemoteHost || hasPgCaCert ? 'verify-full' : 'prefer';
  $: if (!sslModeTouched) {
    sslMode = recommendedPgSslMode;
  }
  $: effectivePgSslMode = pgUseSsl ? sslMode : 'disable';
  $: pgRemoteUnverifiedSsl =
    isPgRemoteHost &&
    (effectivePgSslMode === 'disable' || effectivePgSslMode === 'prefer' || effectivePgSslMode === 'require');
  $: pgCaIgnoredHint = mode === 'params' && pgUseSsl && hasPgCaCert && (sslMode === 'prefer' || sslMode === 'require');
  $: pgSslPairIncomplete =
    (mode === 'uri' || pgUseSsl) && Boolean(pgSslClientCertPath.trim()) !== Boolean(pgSslClientKeyPath.trim());

  // Redis TLS warnings & custom CA hints
  $: isRedisRemoteHost = Boolean(redisHost.trim()) && !isLocalHost(redisHost);
  $: hasRedisCaCert = Boolean(redisSslCaCertPath.trim());
  $: redisRemoteUnsafeTls = isRedisRemoteHost && (!redisTls || !redisTlsVerify);
  $: redisCaIgnoredHint =
    hasRedisCaCert && ((mode === 'params' && redisTls && !redisTlsVerify) || (mode === 'uri' && !redisUriTlsVerify));
  $: redisSslPairIncomplete =
    (mode === 'uri' || redisTls) && Boolean(redisSslClientCertPath.trim()) !== Boolean(redisSslClientKeyPath.trim());

  $: tlsSummary =
    mode === 'uri'
      ? t(lang, 'connect.modeUri')
      : engine === 'postgres'
        ? formatSslModeBadge(effectivePgSslMode, lang)
        : !redisTls
          ? t(lang, 'tls.plain')
          : t(lang, redisTlsVerify ? 'redis.tlsVerifiedBadge' : 'redis.tlsUnverifiedBadge');
  $: tlsWarning =
    engine === 'postgres'
      ? (mode === 'params' && pgRemoteUnverifiedSsl) || pgCaIgnoredHint || pgSslPairIncomplete
      : (mode === 'uri' ? !redisUriTlsVerify : redisRemoteUnsafeTls || (redisTls && !redisTlsVerify)) ||
        redisCaIgnoredHint ||
        redisSslPairIncomplete;

  // Port & DB validation
  $: pgParsedPort = Number(port);
  $: pgPortValid =
    String(port ?? '').trim() !== '' && Number.isInteger(pgParsedPort) && pgParsedPort >= 1 && pgParsedPort <= 65535;

  $: sshParsedPort = Number(sshPort);
  $: sshPortValid =
    String(sshPort ?? '').trim() !== '' &&
    Number.isInteger(sshParsedPort) &&
    sshParsedPort >= 1 &&
    sshParsedPort <= 65535;
  $: sshValid =
    !sshEnabled ||
    Boolean(
      sshHost.trim() &&
      sshPortValid &&
      sshUser.trim() &&
      (sshAuthMode === 'password' || Boolean(sshPrivateKeyPath.trim()))
    );

  $: redisParsedPort = Number(redisPort);
  $: redisPortValid =
    String(redisPort ?? '').trim() !== '' &&
    Number.isInteger(redisParsedPort) &&
    redisParsedPort >= 1 &&
    redisParsedPort <= 65535;
  $: redisDbTrimmed = String(redisDb ?? '').trim();
  $: redisParsedDb = redisDbTrimmed === '' ? 0 : Number(redisDbTrimmed);
  $: redisDbValid =
    redisDbTrimmed === '' || (Number.isInteger(redisParsedDb) && redisParsedDb >= 0 && redisParsedDb <= 65535);

  function clearStaleTestResult() {
    if (testResult) {
      testResult = null;
    }
  }

  $: clearStaleTestResult(
    engine,
    mode,
    host,
    port,
    databaseName,
    user,
    password,
    pgUseSsl,
    sslMode,
    pgSslCaCertPath,
    pgSslClientCertPath,
    pgSslClientKeyPath,
    pgSslClientKeyPassword,
    uri,
    sshEnabled,
    sshHost,
    sshPort,
    sshUser,
    sshAuthMode,
    sshPassword,
    sshPrivateKeyPath,
    sshPassphrase,
    sshStrictHostKeyCheck,
    redisHost,
    redisPort,
    redisDb,
    redisUsername,
    redisPassword,
    redisTls,
    redisTlsVerify,
    redisUri,
    redisUriTlsVerify,
    redisSslCaCertPath,
    redisSslClientCertPath,
    redisSslClientKeyPath,
    redisSslClientKeyPassword,
    editingProfileId,
    saveProfile,
    saveSecrets
  );

  $: canSubmit =
    !locked &&
    sshValid &&
    (engine === 'postgres'
      ? mode === 'uri'
        ? Boolean(uri.trim())
        : Boolean(host.trim() && user.trim() && pgPortValid)
      : mode === 'uri'
        ? Boolean(redisUri.trim())
        : Boolean(redisHost.trim() && redisPortValid && redisDbValid));

  function buildSslCerts(caCertPath, clientCertPath, clientKeyPath, clientKeyPassword) {
    const ca = caCertPath.trim();
    const cert = clientCertPath.trim();
    const key = clientKeyPath.trim();
    if (!ca && !cert && !key) {
      return null;
    }
    const cfg = {};
    if (ca) cfg.caCertPath = ca;
    if (cert) cfg.clientCertPath = cert;
    if (key) cfg.clientKeyPath = key;
    if (key && clientKeyPassword) cfg.clientKeyPassword = clientKeyPassword;
    return cfg;
  }

  function buildSshConfig() {
    if (!sshEnabled) return null;
    const base = {
      host: sshHost.trim(),
      port: sshParsedPort,
      user: sshUser.trim(),
      authMode: sshAuthMode,
      strictHostKeyCheck: sshStrictHostKeyCheck,
    };
    if (sshAuthMode === 'keyFile') {
      return {
        ...base,
        privateKeyPath: sshPrivateKeyPath.trim(),
        ...(sshPassphrase ? { passphrase: sshPassphrase } : {}),
      };
    }
    return {
      ...base,
      password: sshPassword,
    };
  }

  function buildConnectInput() {
    const sshTunnel = buildSshConfig();
    if (engine === 'postgres') {
      const trimmedDb = databaseName.trim();
      const sslCerts =
        mode === 'uri' || pgUseSsl
          ? buildSslCerts(pgSslCaCertPath, pgSslClientCertPath, pgSslClientKeyPath, pgSslClientKeyPassword)
          : null;
      return mode === 'uri'
        ? {
            engine: 'postgres',
            mode: 'uri',
            uri: uri.trim(),
            ...(sslCerts ? { sslCerts } : {}),
            sshTunnel,
          }
        : {
            engine: 'postgres',
            mode: 'params',
            host: host.trim(),
            port: pgParsedPort,
            ...(trimmedDb ? { database: trimmedDb } : {}),
            user: user.trim(),
            password,
            sslMode: effectivePgSslMode,
            ...(sslCerts ? { sslCerts } : {}),
            sshTunnel,
          };
    }

    const sslCerts =
      mode === 'uri' || redisTls
        ? buildSslCerts(redisSslCaCertPath, redisSslClientCertPath, redisSslClientKeyPath, redisSslClientKeyPassword)
        : null;
    return mode === 'uri'
      ? {
          engine: 'redis',
          sshTunnel,
          mode: 'uri',
          uri: redisUri.trim(),
          tlsVerify: redisUriTlsVerify,
          ...(sslCerts ? { sslCerts } : {}),
        }
      : {
          engine: 'redis',
          sshTunnel,
          mode: 'params',
          host: redisHost.trim(),
          port: redisParsedPort,
          ...(redisDbTrimmed !== '' ? { db: redisParsedDb } : {}),
          username: redisUsername.trim() || undefined,
          password: redisPassword || undefined,
          tls: redisTls,
          tlsVerify: redisTls ? redisTlsVerify : true,
          ...(sslCerts ? { sslCerts } : {}),
        };
  }

  function buildSecretsOverride() {
    const secrets = {};
    if (sshEnabled && sshAuthMode === 'password' && sshPassword) secrets.sshPassword = sshPassword;
    if (sshEnabled && sshAuthMode === 'keyFile' && sshPassphrase) secrets.sshPassphrase = sshPassphrase;
    if (engine === 'postgres') {
      if (password) secrets.password = password;
      if ((mode === 'uri' || pgUseSsl) && pgSslClientKeyPath.trim() && pgSslClientKeyPassword) {
        secrets.clientKeyPassword = pgSslClientKeyPassword;
      }
    } else {
      if (redisPassword) secrets.password = redisPassword;
      if ((mode === 'uri' || redisTls) && redisSslClientKeyPath.trim() && redisSslClientKeyPassword) {
        secrets.clientKeyPassword = redisSslClientKeyPassword;
      }
    }
    return Object.keys(secrets).length > 0 ? secrets : null;
  }

  function resolveSelectedFolderId() {
    if (!folderId) return null;
    return (folders || []).some(f => f.id === folderId) ? folderId : null;
  }

  function buildSaveInput(connectInput) {
    const trimmedName = profileName.trim();
    return {
      ...(editingProfileId ? { id: editingProfileId } : {}),
      ...(trimmedName ? { name: trimmedName } : {}),
      folderId: resolveSelectedFolderId(),
      connectInput,
      saveSecrets: Boolean(saveSecrets),
      keepExistingSecrets: Boolean(editingProfileId && saveSecrets),
    };
  }

  function needsSavedKeychainSecrets() {
    if (!editingProfileId || !saveProfile || !saveSecrets) return false;
    if (sshEnabled && sshAuthMode === 'password' && hasSavedSshPassword && !sshPassword) return true;
    if (sshEnabled && sshAuthMode === 'keyFile' && hasSavedSshPassphrase && !sshPassphrase) return true;
    if (mode === 'uri') return false;
    if (engine === 'postgres') {
      return Boolean(
        (hasSavedPassword && !password) ||
        (pgUseSsl && Boolean(pgSslClientKeyPath.trim()) && hasSavedClientKeyPassword && !pgSslClientKeyPassword)
      );
    }
    return Boolean(
      (hasSavedPassword && !redisPassword) ||
      (redisTls && Boolean(redisSslClientKeyPath.trim()) && hasSavedClientKeyPassword && !redisSslClientKeyPassword)
    );
  }

  function applySavedProfileMeta(saved) {
    if (!saved) return;
    saveAppearance(saved.id, appearance);
    editingProfileId = saved.id;
    editingProfileEngine = saved.engine === 'redis' ? 'redis' : 'postgres';
    profileName = saved.name || '';
    folderId = saved.folderId || '';
    saveSecrets = Boolean(saved.saveSecrets);
    hasSavedPassword = Boolean(saved.hasSavedPassword);
    hasSavedSshPassword = Boolean(saved.hasSavedSshPassword);
    hasSavedSshPassphrase = Boolean(saved.hasSavedSshPassphrase);
    hasSavedClientKeyPassword = Boolean(saved.hasSavedClientKeyPassword);
  }

  async function testConnection() {
    if (!canSubmit) return;
    blurActivePasswordInput();
    busyAction = 'test';
    error = null;
    testResult = null;
    const targetEngine = engine;
    const input = buildConnectInput();
    const profileId =
      editingProfileId && editingProfileEngine === targetEngine && saveProfile && saveSecrets ? editingProfileId : null;
    try {
      testResult = await invokeTauri('test_connection', { input, profileId });
    } catch (e) {
      error = normalizeError(e, 'test_connection', targetEngine, lang);
    } finally {
      busyAction = '';
    }
  }

  async function saveOnly() {
    if (!canSubmit || !saveProfile) return;
    blurActivePasswordInput();
    busyAction = 'save';
    error = null;
    testResult = null;
    try {
      const connectInput = buildConnectInput();
      const saved = await invokeTauri('save_connection', { input: buildSaveInput(connectInput) });
      applySavedProfileMeta(saved);
      clearSecrets();
      dispatch('saved', { profile: saved, editingConnectionId });
    } catch (e) {
      error = normalizeError(e, 'save_connection', engine, lang);
    } finally {
      busyAction = '';
    }
  }

  async function submit() {
    if (!canSubmit) return;
    blurActivePasswordInput();
    busyAction = 'connect';
    error = null;
    testResult = null;

    const sshDraftMeta = sshEnabled
      ? {
          privateKeyPath: sshAuthMode === 'keyFile' ? sshPrivateKeyPath.trim() : null,
          strictHostKeyCheck: sshStrictHostKeyCheck,
        }
      : null;

    const connectInput = buildConnectInput();
    const useSavedKeychainFlow = needsSavedKeychainSecrets();
    const secretsOverride = useSavedKeychainFlow ? buildSecretsOverride() : null;

    try {
      let response;
      let savedProfile = null;
      let saveWarning = null;

      if (useSavedKeychainFlow) {
        savedProfile = await invokeTauri('save_connection', { input: buildSaveInput(connectInput) });
        applySavedProfileMeta(savedProfile);
        dispatch('profileSaved', { profile: savedProfile });
        response = await invokeTauri('connect_saved_connection', {
          profileId: savedProfile.id,
          ...(secretsOverride ? { secrets: secretsOverride } : {}),
        });
      } else {
        response = await invokeTauri('connect', { input: connectInput });
        if (saveProfile) {
          try {
            savedProfile = await invokeTauri('save_connection', { input: buildSaveInput(connectInput) });
            applySavedProfileMeta(savedProfile);
          } catch (saveErr) {
            saveWarning = normalizeError(saveErr, 'save_connection', engine, lang);
          }
        }
      }

      clearSecrets();
      dispatch('connected', {
        appearance,
        name: profileName.trim(),
        // URI credentials are parsed by the native backend, so require Keychain for that mode.
        passwordless:
          !savedProfile?.saveSecrets &&
          connectInput.mode === 'params' &&
          !connectInput.password &&
          !connectInput.sshTunnel?.password &&
          !connectInput.sshTunnel?.passphrase &&
          !connectInput.sslCerts?.clientKeyPassword,
        response,
        savedProfile,
        saveWarning,
        profileId: savedProfile?.id || (saveProfile ? editingProfileId : null),
        folderId: savedProfile ? (savedProfile.folderId ?? null) : resolveSelectedFolderId(),
        sshDraftMeta,
        reconnectConnectionId:
          initialDraft && initialDraft.engine === response.engine
            ? initialDraft.reconnectConnectionId || editingConnectionId || null
            : null,
        preservedEditorSql:
          initialDraft && initialDraft.engine === 'postgres' && response.engine === 'postgres'
            ? initialDraft.preservedEditorSql || null
            : null,
        preservedCommandText:
          initialDraft && initialDraft.engine === 'redis' && response.engine === 'redis'
            ? initialDraft.preservedCommandText || null
            : null,
      });
    } catch (e) {
      error = normalizeError(e, useSavedKeychainFlow ? 'connect_saved_connection' : 'connect', engine, lang);
    } finally {
      busyAction = '';
    }
  }

  function switchEngine(nextEngine) {
    blurActivePasswordInput();
    if (engine !== nextEngine) {
      sshEnabled = false;
      sshPassword = '';
      sshPassphrase = '';
      editingProfileId = null;
      editingProfileEngine = null;
      editingConnectionId = null;
      hasSavedPassword = false;
      hasSavedSshPassword = false;
      hasSavedSshPassphrase = false;
      hasSavedClientKeyPassword = false;
    }
    engine = nextEngine;
    error = null;
    testResult = null;
  }

  function switchMode(nextMode) {
    blurActivePasswordInput();
    mode = nextMode;
    error = null;
    testResult = null;
  }

  function handleRedisTlsToggle(event) {
    blurActivePasswordInput();
    redisTls = event.currentTarget.checked;
    if (redisTls) {
      redisTlsVerify = true;
    }
  }

  function handleCancel() {
    if (!canCancel || locked) return;
    clearSecrets();
    dispatch('cancel');
  }

  async function browseSshKey() {
    if (locked) return;
    blurActivePasswordInput();
    pickingFile = 'ssh';
    try {
      const selected = await invokeTauri('pick_ssh_private_key', {
        title: t(lang, 'connect.sshKeyDialogTitle'),
      });
      if (typeof selected === 'string' && selected.trim()) {
        sshPrivateKeyPath = selected.trim();
        if (error && (error.kind === 'validation' || error.kind === 'ssh_auth')) {
          error = null;
        }
      }
    } catch (e) {
      error = normalizeError(e, 'pick_ssh_private_key', engine, lang);
    } finally {
      pickingFile = '';
    }
  }

  async function browseSslFile(kind) {
    if (locked) return;
    const targetEngine = engine;
    const currentPath =
      targetEngine === 'postgres'
        ? kind === 'ca'
          ? pgSslCaCertPath
          : kind === 'cert'
            ? pgSslClientCertPath
            : pgSslClientKeyPath
        : kind === 'ca'
          ? redisSslCaCertPath
          : kind === 'cert'
            ? redisSslClientCertPath
            : redisSslClientKeyPath;

    const titleKey =
      kind === 'ca'
        ? 'connect.sslCaDialogTitle'
        : kind === 'cert'
          ? 'connect.sslClientCertDialogTitle'
          : 'connect.sslClientKeyDialogTitle';

    blurActivePasswordInput();
    pickingFile = kind;
    try {
      const selected = await invokeTauri('pick_ssl_file', {
        kind,
        currentPath: currentPath.trim() || null,
        title: t(lang, titleKey),
      });
      if (typeof selected === 'string' && selected.trim()) {
        const path = selected.trim();
        if (targetEngine === 'postgres') {
          if (kind === 'ca') {
            pgSslCaCertPath = path;
          } else if (kind === 'cert') {
            pgSslClientCertPath = path;
          } else {
            pgSslClientKeyPath = path;
          }
        } else {
          if (kind === 'ca') {
            redisSslCaCertPath = path;
          } else if (kind === 'cert') {
            redisSslClientCertPath = path;
          } else {
            redisSslClientKeyPath = path;
          }
        }
        if (
          error &&
          (error.kind === 'validation' || error.kind === 'tls_certificate' || error.kind === 'tls_connection')
        ) {
          error = null;
        }
      }
    } catch (e) {
      error = normalizeError(e, 'pick_ssl_file', targetEngine, lang);
    } finally {
      pickingFile = '';
    }
  }
</script>

<div class="connect-root" class:modal-mode={modalMode}>
  <form on:submit|preventDefault={submit}>
    <div class="form-scroll">
      <div class="form-top">
        <h1>
          {engine === 'postgres'
            ? t(lang, isEditingProfile ? 'connect.titlePgEdit' : 'connect.titlePg')
            : t(lang, isEditingProfile ? 'connect.titleRedisEdit' : 'connect.titleRedis')}
        </h1>
        {#if canCancel}
          <button
            type="button"
            class="close-icon-btn"
            data-testid="ConnectForm_close"
            aria-label={t(lang, 'connect.closeModalAria')}
            title={t(lang, 'connect.cancel')}
            disabled={locked}
            on:click={handleCancel}
          >
            ×
          </button>
        {/if}
      </div>

      <div class="selectors">
        <div class="tabs engine-tabs" role="tablist" aria-label={t(lang, 'connect.engineAria')}>
          <button
            type="button"
            role="tab"
            aria-selected={engine === 'postgres'}
            class:active={engine === 'postgres'}
            data-testid="ConnectForm_enginePostgres"
            disabled={locked}
            on:click={() => switchEngine('postgres')}
          >
            <EngineIcon engine="postgres" /> PostgreSQL
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={engine === 'redis'}
            class:active={engine === 'redis'}
            data-testid="ConnectForm_engineRedis"
            disabled={locked}
            on:click={() => switchEngine('redis')}
          >
            <EngineIcon engine="redis" /> Redis
          </button>
        </div>

        <div class="tabs mode-tabs" role="tablist" aria-label={t(lang, 'connect.modeAria')}>
          <button
            type="button"
            role="tab"
            aria-selected={mode === 'params'}
            class:active={mode === 'params'}
            data-testid="ConnectForm_modeParams"
            disabled={locked}
            on:click={() => switchMode('params')}
          >
            {t(lang, 'connect.modeParams')}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={mode === 'uri'}
            class:active={mode === 'uri'}
            data-testid="ConnectForm_modeUri"
            disabled={locked}
            on:click={() => switchMode('uri')}
          >
            {t(lang, 'connect.modeUri')}
          </button>
        </div>
      </div>
      <div class="grid-2 equal">
        <div class="field">
          <label for="profile-name">{t(lang, 'connect.profileName')}</label>
          <input
            id="profile-name"
            data-testid="ConnectForm_profileName"
            type="text"
            autocomplete="off"
            spellcheck="false"
            placeholder={t(lang, 'connect.profileNamePlaceholder')}
            bind:value={profileName}
            disabled={locked}
          />
        </div>
        <div class="field">
          <label for="profile-folder">{t(lang, 'connect.folder')}</label>
          <select id="profile-folder" data-testid="ConnectForm_folder" bind:value={folderId} disabled={locked}>
            <option value="">{t(lang, 'connect.folderRoot')}</option>
            {#each folders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>

      <div class="appearance" role="group" aria-label={t(lang, 'ux.settings')}>
        <label class="checkbox-row" for="production">
          <input
            id="production"
            data-testid="ConnectForm_production"
            type="checkbox"
            disabled={locked}
            bind:checked={appearance.production}
          />
          <span>{t(lang, 'ux.markProduction')}</span>
        </label>
        <div class="colors" role="group" aria-label={t(lang, 'ux.color')}>
          <span>{t(lang, 'ux.color')}</span>
          <button
            type="button"
            disabled={locked}
            aria-pressed={!appearance.color}
            on:click={() => (appearance.color = '')}>{t(lang, 'ux.auto')}</button
          >
          {#each colors as color}
            <button
              type="button"
              disabled={locked}
              class="swatch"
              data-testid="ConnectForm_color"
              aria-label={t(lang, 'ux.color') + ' ' + color}
              aria-pressed={appearance.color === color}
              style:background={color}
              on:click={() => (appearance.color = color)}
            ></button>
          {/each}
        </div>
      </div>

      {#if engine === 'postgres'}
        {#if mode === 'params'}
          <div class="grid-2">
            <div class="field">
              <label for="pg-host">{t(lang, 'connect.host')}</label>
              <input
                id="pg-host"
                data-testid="ConnectForm_host"
                type="text"
                required
                autocomplete="off"
                spellcheck="false"
                placeholder="localhost"
                bind:value={host}
                disabled={locked}
              />
            </div>
            <div class="field">
              <label for="pg-port">{t(lang, 'connect.port')}</label>
              <input
                id="pg-port"
                data-testid="ConnectForm_port"
                type="number"
                min="1"
                max="65535"
                required
                bind:value={port}
                disabled={locked}
              />
            </div>
          </div>

          <div class="grid-2 equal">
            <div class="field">
              <label for="pg-db">{t(lang, 'connect.database')}</label>
              <input
                id="pg-db"
                data-testid="ConnectForm_database"
                type="text"
                autocomplete="off"
                spellcheck="false"
                placeholder={t(lang, 'connect.pgDatabasePlaceholder')}
                bind:value={databaseName}
                disabled={locked}
              />
            </div>
            <div class="field">
              <label for="pg-user">{t(lang, 'connect.user')}</label>
              <input
                id="pg-user"
                data-testid="ConnectForm_user"
                type="text"
                required
                autocomplete="off"
                spellcheck="false"
                placeholder="postgres"
                bind:value={user}
                disabled={locked}
              />
            </div>
          </div>

          <div class="field">
            <label for="pg-password">{t(lang, 'connect.password')}</label>
            <input
              id="pg-password"
              data-testid="ConnectForm_password"
              type="password"
              autocomplete="off"
              placeholder={pgPasswordPlaceholder}
              bind:value={password}
              disabled={locked}
            />
          </div>
        {:else}
          <div class="field">
            <label for="pg-uri">{t(lang, 'connect.uri')}</label>
            <input
              id="pg-uri"
              data-testid="ConnectForm_uri"
              type="password"
              required
              autocomplete="off"
              spellcheck="false"
              placeholder="postgresql://user:password@host:5432/postgres?sslmode=verify-full"
              bind:value={uri}
              disabled={locked}
            />
            <p class="guidance" data-testid="ConnectForm_uriGuidance">{t(lang, 'connect.pgUriGuidance')}</p>
          </div>
        {/if}
      {:else if mode === 'params'}
        <div class="grid-3">
          <div class="field">
            <label for="redis-host">{t(lang, 'connect.host')}</label>
            <input
              id="redis-host"
              data-testid="ConnectForm_redisHost"
              type="text"
              required
              autocomplete="off"
              spellcheck="false"
              placeholder="localhost"
              bind:value={redisHost}
              disabled={locked}
            />
          </div>
          <div class="field">
            <label for="redis-port">{t(lang, 'connect.port')}</label>
            <input
              id="redis-port"
              data-testid="ConnectForm_redisPort"
              type="number"
              min="1"
              max="65535"
              required
              bind:value={redisPort}
              disabled={locked}
            />
          </div>
          <div class="field">
            <label for="redis-db">{t(lang, 'connect.redisDb')}</label>
            <input
              id="redis-db"
              data-testid="ConnectForm_redisDb"
              type="number"
              min="0"
              max="65535"
              placeholder="0"
              bind:value={redisDb}
              disabled={locked}
            />
          </div>
        </div>

        <div class="grid-2 equal">
          <div class="field">
            <label for="redis-user">{t(lang, 'connect.redisUsername')}</label>
            <input
              id="redis-user"
              data-testid="ConnectForm_redisUsername"
              type="text"
              autocomplete="off"
              spellcheck="false"
              placeholder={t(lang, 'connect.redisUsernamePlaceholder')}
              bind:value={redisUsername}
              disabled={locked}
            />
          </div>
          <div class="field">
            <label for="redis-password">{t(lang, 'connect.password')}</label>
            <input
              id="redis-password"
              data-testid="ConnectForm_redisPassword"
              type="password"
              autocomplete="off"
              placeholder={redisPasswordPlaceholder}
              bind:value={redisPassword}
              disabled={locked}
            />
          </div>
        </div>
      {:else}
        <div class="field">
          <label for="redis-uri">{t(lang, 'connect.uri')}</label>
          <input
            id="redis-uri"
            data-testid="ConnectForm_redisUri"
            type="password"
            required
            autocomplete="off"
            spellcheck="false"
            placeholder="rediss://user:password@host:6379/0"
            bind:value={redisUri}
            disabled={locked}
          />
        </div>
      {/if}

      <div class="storage">
        <label class="checkbox-row" for="save-profile">
          <input
            id="save-profile"
            data-testid="ConnectForm_saveProfile"
            type="checkbox"
            bind:checked={saveProfile}
            disabled={locked}
          />
          <span>{t(lang, 'connect.saveProfile')}</span>
        </label>

        {#if saveProfile}
          <label class="checkbox-row secondary" for="save-secrets">
            <input
              id="save-secrets"
              data-testid="ConnectForm_saveSecrets"
              type="checkbox"
              bind:checked={saveSecrets}
              disabled={locked}
            />
            <span>{t(lang, 'connect.saveSecrets')}</span>
          </label>

          {#if showKeychainRemoveHint}
            <p class="guidance warn" data-testid="ConnectForm_keychainRemoveHint">
              {t(lang, 'connect.keychainRemoveHint')}
            </p>
          {/if}
        {/if}
      </div>

      <small data-testid="ConnectForm_storageNotice">
        {#if !saveProfile}
          {t(lang, 'connect.memoryNotice')}
        {:else if saveSecrets}
          {t(lang, 'connect.savedKeychainNotice')}
        {:else}
          {t(lang, 'connect.savedNoSecretsNotice')}
        {/if}
      </small>

      <h2>{t(lang, 'connect.advanced')}</h2>
      <details
        class="advanced"
        open={Boolean(
          initialDraft?.sslCerts?.caCertPath ||
          initialDraft?.sslCerts?.clientCertPath ||
          initialDraft?.sslCerts?.clientKeyPath
        )}
      >
        <summary data-testid="ConnectForm_tlsSection">
          SSL / TLS
          <span class:warning={tlsWarning}>
            {#if tlsWarning}⚠ {t(lang, 'connect.checkSettings')} ·
            {/if}{tlsSummary}
          </span>
        </summary>
        {#if engine === 'postgres'}
          <div class="subcard">
            {#if mode === 'params'}
              <label class="checkbox-row" for="pg-use-ssl">
                <input
                  id="pg-use-ssl"
                  data-testid="ConnectForm_pgUseSsl"
                  type="checkbox"
                  bind:checked={pgUseSsl}
                  disabled={locked}
                />
                <span>{t(lang, 'connect.pgUseSsl')}</span>
              </label>

              {#if pgUseSsl}
                <div class="ssl-fields">
                  <div class="field">
                    <label for="pg-ssl">{t(lang, 'connect.sslMode')}</label>
                    <select
                      id="pg-ssl"
                      data-testid="ConnectForm_sslMode"
                      bind:value={sslMode}
                      on:change={() => (sslModeTouched = true)}
                      disabled={locked}
                    >
                      <option value="prefer">{t(lang, 'connect.sslOptPrefer')}</option>
                      <option value="require">{t(lang, 'connect.sslOptRequire')}</option>
                      <option value="verify-ca">{t(lang, 'connect.sslOptVerifyCa')}</option>
                      <option value="verify-full">{t(lang, 'connect.sslOptVerifyFull')}</option>
                    </select>
                    <p
                      class="guidance"
                      class:warn={pgRemoteUnverifiedSsl}
                      class:recommended={(isPgRemoteHost && sslMode === 'verify-full') ||
                        (!isPgRemoteHost && hasPgCaCert && sslMode === 'verify-full' && !sslModeTouched)}
                      data-testid="ConnectForm_sslGuidance"
                    >
                      {#if pgRemoteUnverifiedSsl}
                        <strong>{t(lang, 'connect.sslRemoteWarnLead')}</strong>
                        {t(lang, 'connect.sslRemoteWarnBody', { mode: sslMode })}
                      {:else if isPgRemoteHost && sslMode === 'verify-full'}
                        <strong>{t(lang, 'connect.sslRemoteWarnLead')}</strong>
                        {sslModeTouched ? t(lang, 'connect.sslRemoteUsingBody') : t(lang, 'connect.sslRemoteAutoBody')}
                      {:else if !isPgRemoteHost && hasPgCaCert && sslMode === 'verify-full' && !sslModeTouched}
                        {t(lang, 'connect.sslCaAutoVerifyBody')}
                      {/if}
                      {t(lang, 'connect.sslGuidanceBase')}
                    </p>
                  </div>
                </div>
              {:else}
                <p class="guidance" class:warn={pgRemoteUnverifiedSsl} data-testid="ConnectForm_sslGuidance">
                  {#if pgRemoteUnverifiedSsl}
                    <strong>{t(lang, 'connect.sslRemoteWarnLead')}</strong>
                    {t(lang, 'connect.sslRemoteWarnBody', { mode: 'disable' })}
                  {/if}
                  {t(lang, 'connect.sslDisabledGuidance')}
                </p>
              {/if}
            {/if}

            {#if mode === 'uri' || pgUseSsl}
              <details
                class="ssl-certs-block"
                open={Boolean(initialDraft?.sslCerts?.caCertPath || initialDraft?.sslCerts?.clientCertPath)}
              >
                <summary data-testid="ConnectForm_pgCertificates"
                  >{t(lang, mode === 'uri' ? 'connect.sslUriCertSectionTitle' : 'connect.sslCertSectionTitle')}</summary
                >
                <div class="field">
                  <label for="pg-ssl-ca">{t(lang, 'connect.sslCaCert')}</label>
                  <div class="input-action-row">
                    <input
                      id="pg-ssl-ca"
                      data-testid="ConnectForm_sslCaCertPath"
                      type="text"
                      autocomplete="off"
                      spellcheck="false"
                      placeholder={t(lang, 'connect.sslCaCertPlaceholder')}
                      bind:value={pgSslCaCertPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sslBrowseCaCert"
                      aria-label={t(lang, 'connect.sslBrowseCaCertAria')}
                      disabled={locked}
                      on:click={() => browseSslFile('ca')}
                    >
                      {pickingFile === 'ca' ? t(lang, 'connect.sslBrowsingFile') : t(lang, 'connect.sslBrowseFile')}
                    </button>
                  </div>
                  {#if pgCaIgnoredHint}
                    <p class="guidance warn" data-testid="ConnectForm_sslCaHint">
                      {t(lang, 'connect.sslPgCaIgnored', { mode: sslMode })}
                    </p>
                  {/if}
                </div>

                <div class="field">
                  <label for="pg-ssl-client-cert">{t(lang, 'connect.sslClientCert')}</label>
                  <div class="input-action-row">
                    <input
                      id="pg-ssl-client-cert"
                      data-testid="ConnectForm_sslClientCertPath"
                      type="text"
                      autocomplete="off"
                      spellcheck="false"
                      placeholder={t(lang, 'connect.sslClientCertPlaceholder')}
                      bind:value={pgSslClientCertPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sslBrowseClientCert"
                      aria-label={t(lang, 'connect.sslBrowseClientCertAria')}
                      disabled={locked}
                      on:click={() => browseSslFile('cert')}
                    >
                      {pickingFile === 'cert' ? t(lang, 'connect.sslBrowsingFile') : t(lang, 'connect.sslBrowseFile')}
                    </button>
                  </div>
                </div>

                <div class="field">
                  <label for="pg-ssl-client-key">{t(lang, 'connect.sslClientKey')}</label>
                  <div class="input-action-row">
                    <input
                      id="pg-ssl-client-key"
                      data-testid="ConnectForm_sslClientKeyPath"
                      type="text"
                      autocomplete="off"
                      spellcheck="false"
                      placeholder={t(lang, 'connect.sslClientKeyPlaceholder')}
                      bind:value={pgSslClientKeyPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sslBrowseClientKey"
                      aria-label={t(lang, 'connect.sslBrowseClientKeyAria')}
                      disabled={locked}
                      on:click={() => browseSslFile('key')}
                    >
                      {pickingFile === 'key' ? t(lang, 'connect.sslBrowsingFile') : t(lang, 'connect.sslBrowseFile')}
                    </button>
                  </div>
                  {#if pgSslPairIncomplete}
                    <p class="guidance warn" data-testid="ConnectForm_sslPairHint">
                      {t(lang, 'connect.sslPairIncomplete')}
                    </p>
                  {/if}
                </div>

                <div class="field">
                  <label for="pg-ssl-key-password">{t(lang, 'connect.sslClientKeyPassword')}</label>
                  <input
                    id="pg-ssl-key-password"
                    data-testid="ConnectForm_sslClientKeyPassword"
                    type="password"
                    autocomplete="off"
                    placeholder={sslKeyPasswordPlaceholder}
                    bind:value={pgSslClientKeyPassword}
                    disabled={locked}
                  />
                </div>
              </details>
            {/if}
          </div>
        {:else}
          <div class="subcard">
            {#if mode === 'params'}
              <label class="checkbox-row" for="redis-tls">
                <input
                  id="redis-tls"
                  data-testid="ConnectForm_redisTls"
                  type="checkbox"
                  checked={redisTls}
                  on:change={handleRedisTlsToggle}
                  disabled={locked}
                />
                <span>{t(lang, 'connect.redisTls')}</span>
              </label>

              {#if redisTls}
                <label class="checkbox-row secondary" for="redis-tls-verify">
                  <input
                    id="redis-tls-verify"
                    data-testid="ConnectForm_redisTlsVerify"
                    type="checkbox"
                    bind:checked={redisTlsVerify}
                    disabled={locked}
                  />
                  <span>{t(lang, 'connect.redisTlsVerify')}</span>
                </label>
              {/if}

              <p
                class="guidance"
                class:warn={redisRemoteUnsafeTls || (redisTls && !redisTlsVerify)}
                class:recommended={isRedisRemoteHost && redisTls && redisTlsVerify}
                data-testid="ConnectForm_redisTlsGuidance"
              >
                {#if redisRemoteUnsafeTls}
                  <strong>{t(lang, 'connect.redisRemoteWarnLead')}</strong>
                  {t(lang, 'connect.redisRemoteWarnBody')}
                {:else if redisTls && !redisTlsVerify}
                  <strong>{t(lang, 'connect.redisUnverifiedLead')}</strong>
                  {t(lang, 'connect.redisUnverifiedBody')}
                {:else if isRedisRemoteHost && redisTls && redisTlsVerify}
                  <strong>{t(lang, 'connect.redisRemoteWarnLead')}</strong>
                  {t(lang, 'connect.redisRemoteUsingBody')}
                {:else if !redisTls}
                  {t(lang, 'connect.redisPlainGuidance')}
                {:else}
                  {t(lang, 'connect.redisLocalDefault')}
                {/if}
              </p>
            {:else}
              <label class="checkbox-row" for="redis-uri-tls-verify">
                <input
                  id="redis-uri-tls-verify"
                  data-testid="ConnectForm_redisUriTlsVerify"
                  type="checkbox"
                  bind:checked={redisUriTlsVerify}
                  disabled={locked}
                />
                <span>{t(lang, 'connect.redisUriTlsVerify')}</span>
              </label>
              <p class="guidance" class:warn={!redisUriTlsVerify} data-testid="ConnectForm_redisUriGuidance">
                {t(lang, 'connect.redisUriGuidance')}
              </p>
            {/if}

            {#if mode === 'uri' || redisTls}
              <details
                class="ssl-certs-block"
                open={Boolean(initialDraft?.sslCerts?.caCertPath || initialDraft?.sslCerts?.clientCertPath)}
              >
                <summary data-testid="ConnectForm_redisCertificates"
                  >{t(lang, mode === 'uri' ? 'connect.sslUriCertSectionTitle' : 'connect.sslCertSectionTitle')}</summary
                >
                <div class="field">
                  <label for="redis-ssl-ca">{t(lang, 'connect.sslCaCert')}</label>
                  <div class="input-action-row">
                    <input
                      id="redis-ssl-ca"
                      data-testid="ConnectForm_sslCaCertPath"
                      type="text"
                      autocomplete="off"
                      spellcheck="false"
                      placeholder={t(lang, 'connect.sslCaCertPlaceholder')}
                      bind:value={redisSslCaCertPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sslBrowseCaCert"
                      aria-label={t(lang, 'connect.sslBrowseCaCertAria')}
                      disabled={locked}
                      on:click={() => browseSslFile('ca')}
                    >
                      {pickingFile === 'ca' ? t(lang, 'connect.sslBrowsingFile') : t(lang, 'connect.sslBrowseFile')}
                    </button>
                  </div>
                  {#if redisCaIgnoredHint}
                    <p class="guidance warn" data-testid="ConnectForm_sslCaHint">
                      {t(lang, 'connect.sslRedisCaIgnored')}
                    </p>
                  {/if}
                </div>

                <div class="field">
                  <label for="redis-ssl-client-cert">{t(lang, 'connect.sslClientCert')}</label>
                  <div class="input-action-row">
                    <input
                      id="redis-ssl-client-cert"
                      data-testid="ConnectForm_sslClientCertPath"
                      type="text"
                      autocomplete="off"
                      spellcheck="false"
                      placeholder={t(lang, 'connect.sslClientCertPlaceholder')}
                      bind:value={redisSslClientCertPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sslBrowseClientCert"
                      aria-label={t(lang, 'connect.sslBrowseClientCertAria')}
                      disabled={locked}
                      on:click={() => browseSslFile('cert')}
                    >
                      {pickingFile === 'cert' ? t(lang, 'connect.sslBrowsingFile') : t(lang, 'connect.sslBrowseFile')}
                    </button>
                  </div>
                </div>

                <div class="field">
                  <label for="redis-ssl-client-key">{t(lang, 'connect.sslClientKey')}</label>
                  <div class="input-action-row">
                    <input
                      id="redis-ssl-client-key"
                      data-testid="ConnectForm_sslClientKeyPath"
                      type="text"
                      autocomplete="off"
                      spellcheck="false"
                      placeholder={t(lang, 'connect.sslClientKeyPlaceholder')}
                      bind:value={redisSslClientKeyPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sslBrowseClientKey"
                      aria-label={t(lang, 'connect.sslBrowseClientKeyAria')}
                      disabled={locked}
                      on:click={() => browseSslFile('key')}
                    >
                      {pickingFile === 'key' ? t(lang, 'connect.sslBrowsingFile') : t(lang, 'connect.sslBrowseFile')}
                    </button>
                  </div>
                  {#if redisSslPairIncomplete}
                    <p class="guidance warn" data-testid="ConnectForm_sslPairHint">
                      {t(lang, 'connect.sslPairIncomplete')}
                    </p>
                  {/if}
                </div>

                <div class="field">
                  <label for="redis-ssl-key-password">{t(lang, 'connect.sslClientKeyPassword')}</label>
                  <input
                    id="redis-ssl-key-password"
                    data-testid="ConnectForm_sslClientKeyPassword"
                    type="password"
                    autocomplete="off"
                    placeholder={sslKeyPasswordPlaceholder}
                    bind:value={redisSslClientKeyPassword}
                    disabled={locked}
                  />
                </div>
              </details>
            {/if}
          </div>
        {/if}
      </details>
      <details class="advanced" open={Boolean(initialDraft?.sshTunnel)}>
        <summary data-testid="ConnectForm_sshSection">
          {t(lang, 'connect.sshSection')}
          <span class:warning={!sshValid}>
            {#if !sshValid}⚠ {t(lang, 'connect.checkSettings')}
            {:else if sshEnabled}{sshHost}:{sshPort}
            {:else}{t(lang, 'connect.off')}{/if}
          </span>
        </summary>
        <div class="subcard">
          <label class="checkbox-row" for="ssh-enabled">
            <input
              id="ssh-enabled"
              data-testid="ConnectForm_sshEnabled"
              type="checkbox"
              bind:checked={sshEnabled}
              disabled={locked}
            />
            <span>{t(lang, 'connect.sshUse')}</span>
          </label>

          {#if sshEnabled}
            <div class="ssh-fields">
              <div class="grid-2">
                <div class="field">
                  <label for="ssh-host">{t(lang, 'connect.sshHost')}</label>
                  <input
                    id="ssh-host"
                    data-testid="ConnectForm_sshHost"
                    type="text"
                    required
                    autocomplete="off"
                    spellcheck="false"
                    placeholder="bastion.example.com"
                    bind:value={sshHost}
                    disabled={locked}
                  />
                </div>
                <div class="field">
                  <label for="ssh-port">{t(lang, 'connect.sshPort')}</label>
                  <input
                    id="ssh-port"
                    data-testid="ConnectForm_sshPort"
                    type="number"
                    min="1"
                    max="65535"
                    required
                    bind:value={sshPort}
                    disabled={locked}
                  />
                </div>
              </div>

              <div class="grid-2 equal">
                <div class="field">
                  <label for="ssh-user">{t(lang, 'connect.sshUser')}</label>
                  <input
                    id="ssh-user"
                    data-testid="ConnectForm_sshUser"
                    type="text"
                    required
                    autocomplete="off"
                    spellcheck="false"
                    placeholder="ubuntu"
                    bind:value={sshUser}
                    disabled={locked}
                  />
                </div>
                <div class="field">
                  <span class="field-label">{t(lang, 'connect.sshAuth')}</span>
                  <div class="tabs compact-tabs" role="tablist" aria-label={t(lang, 'connect.sshAuthAria')}>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={sshAuthMode === 'password'}
                      class:active={sshAuthMode === 'password'}
                      data-testid="ConnectForm_sshAuthPassword"
                      disabled={locked}
                      on:click={() => (sshAuthMode = 'password')}
                    >
                      {t(lang, 'connect.sshAuthPassword')}
                    </button>
                    <button
                      type="button"
                      role="tab"
                      aria-selected={sshAuthMode === 'keyFile'}
                      class:active={sshAuthMode === 'keyFile'}
                      data-testid="ConnectForm_sshAuthKeyFile"
                      disabled={locked}
                      on:click={() => (sshAuthMode = 'keyFile')}
                    >
                      {t(lang, 'connect.sshAuthKeyFile')}
                    </button>
                  </div>
                </div>
              </div>

              {#if sshAuthMode === 'password'}
                <div class="field">
                  <label for="ssh-password">{t(lang, 'connect.sshPassword')}</label>
                  <input
                    id="ssh-password"
                    data-testid="ConnectForm_sshPassword"
                    type="password"
                    autocomplete="off"
                    placeholder={sshPasswordPlaceholder}
                    bind:value={sshPassword}
                    disabled={locked}
                  />
                </div>
              {:else}
                <div class="field">
                  <label for="ssh-key-path">{t(lang, 'connect.sshKeyPath')}</label>
                  <div class="input-action-row">
                    <input
                      id="ssh-key-path"
                      data-testid="ConnectForm_sshPrivateKeyPath"
                      type="text"
                      required
                      autocomplete="off"
                      spellcheck="false"
                      placeholder="~/.ssh/id_ed25519"
                      bind:value={sshPrivateKeyPath}
                      disabled={locked}
                    />
                    <button
                      type="button"
                      class="browse-btn"
                      data-testid="ConnectForm_sshBrowseKey"
                      aria-label={t(lang, 'connect.sshBrowseKeyAria')}
                      disabled={locked}
                      on:click={browseSshKey}
                    >
                      {pickingFile === 'ssh' ? t(lang, 'connect.sshBrowsingKey') : t(lang, 'connect.sshBrowseKey')}
                    </button>
                  </div>
                </div>
                <div class="field">
                  <label for="ssh-passphrase">{t(lang, 'connect.sshPassphrase')}</label>
                  <input
                    id="ssh-passphrase"
                    data-testid="ConnectForm_sshPassphrase"
                    type="password"
                    autocomplete="off"
                    placeholder={sshPassphrasePlaceholder}
                    bind:value={sshPassphrase}
                    disabled={locked}
                  />
                </div>
              {/if}

              <label class="checkbox-row secondary" for="ssh-strict-host-key">
                <input
                  id="ssh-strict-host-key"
                  data-testid="ConnectForm_sshStrictHostKey"
                  type="checkbox"
                  bind:checked={sshStrictHostKeyCheck}
                  disabled={locked}
                />
                <span>{t(lang, 'connect.sshStrictHostKey')}</span>
              </label>

              <p class="guidance" data-testid="ConnectForm_sshGuidance">{t(lang, 'connect.sshGuidance')}</p>
            </div>
          {/if}
        </div>
      </details>
      <div bind:this={feedback} class="feedback">
        {#if testResult}
          <div
            class="test-success-box"
            role="status"
            data-testid="ConnectForm_testSuccess"
            data-engine={testResult.engine}
            data-tls-active={testResult.tlsActive ? 'true' : 'false'}
            data-ssh-active={testResult.sshActive ? 'true' : 'false'}
          >
            <div class="test-success-header">
              <span class="test-success-title">{t(lang, 'connect.testSuccessTitle')}</span>
              <span class="test-success-elapsed" data-testid="ConnectForm_testElapsed">
                {testResult.elapsedMs} ms
              </span>
            </div>
            <div class="test-success-meta">
              <span class="test-meta-target">
                {#if testResult.engine === 'postgres'}
                  {testResult.host}:{testResult.port}{testResult.database ? `/${testResult.database}` : ''}
                {:else}
                  {testResult.host}:{testResult.port}{testResult.db !== null && testResult.db !== undefined
                    ? `/db${testResult.db}`
                    : ''}
                {/if}
              </span>
              {#if testResult.serverVersion}
                <EngineIcon engine={testResult.engine} version={testResult.serverVersion} />
              {/if}
              <span class="test-pill" class:tls={testResult.tlsActive} class:plain={!testResult.tlsActive}>
                {t(lang, testResult.tlsActive ? 'tls.active' : 'tls.plain')}
              </span>
              {#if testResult.engine === 'postgres' && testResult.sslMode}
                <span class="test-pill">{formatSslModeBadge(testResult.sslMode, lang)}</span>
              {:else if testResult.engine === 'redis' && testResult.tlsActive}
                <span class="test-pill" class:warn={!testResult.tlsVerified}>
                  {t(lang, testResult.tlsVerified ? 'redis.tlsVerifiedBadge' : 'redis.tlsUnverifiedBadge')}
                </span>
              {/if}
              {#if testResult.sshActive}
                <span class="test-pill ssh">SSH</span>
              {/if}
            </div>
          </div>
        {/if}

        {#if error}
          <div
            class="error-box"
            role="alert"
            data-testid="ConnectForm_error"
            data-error-kind={error.kind}
            data-error-code={error.code || undefined}
          >
            <div class="error-header">
              <span class="error-kind" data-testid="ConnectForm_errorKind">{errorLabel(error.kind, lang)}</span>
              {#if error.code}
                <span class="error-code" data-testid="ConnectForm_errorCode">{formatErrorCode(error, engine)}</span>
              {/if}
            </div>
            <p class="error-message" data-testid="ConnectForm_errorMessage">{error.message}</p>
          </div>
        {/if}
      </div>
    </div>
    <div class="submit-row">
      {#if canCancel}
        <button
          type="button"
          class="cancel-btn"
          data-testid="ConnectForm_cancel"
          disabled={locked}
          on:click={handleCancel}
        >
          {t(lang, 'connect.cancel')}
        </button>
      {/if}
      <button
        type="button"
        class="test-btn"
        data-testid="ConnectForm_test"
        disabled={!canSubmit}
        on:click={testConnection}
      >
        {busyAction === 'test' ? t(lang, 'connect.testing') : t(lang, 'connect.testConnection')}
      </button>
      {#if saveProfile}
        <button
          type="button"
          class="save-only-btn"
          data-testid="ConnectForm_saveOnly"
          disabled={!canSubmit}
          on:click={saveOnly}
        >
          {busyAction === 'save' ? t(lang, 'connect.savingOnly') : t(lang, 'connect.saveOnly')}
        </button>
      {/if}
      <button class="primary submit" data-testid="ConnectForm_connect" disabled={!canSubmit}>
        {#if busyAction === 'connect'}
          {t(lang, 'connect.submitting')}
        {:else if isEditingActiveConnection}
          {t(lang, saveProfile ? 'connect.submitSaveReconnect' : 'connect.submitReconnect')}
        {:else}
          {t(lang, saveProfile ? 'ux.saveConnect' : 'connect.submit')}
        {/if}
      </button>
    </div>
  </form>
</div>

<style>
  .connect-root {
    display: flex;
    justify-content: center;
    align-items: flex-start;
    height: 100%;
    width: 100%;
    overflow: hidden;
    padding: 14px;
    background: radial-gradient(ellipse at top, #1d2a38, #15181c 72%);
  }
  .connect-root.modal-mode {
    display: block;
    height: min(740px, calc(100vh - 52px));
    padding: 0;
    overflow: visible;
    background: transparent;
  }
  form {
    width: 100%;
    display: flex;
    flex-direction: column;
    max-height: 100%;
    max-width: 600px;
    overflow: hidden;
    margin: auto 0;
    background: var(--toolbar);
    border: 1px solid var(--control-line);
    border-radius: 10px;
    box-shadow: 0 18px 50px #0006;
  }
  .connect-root.modal-mode form {
    max-width: none;
    margin: 0;
    border: none;
    box-shadow: none;
    border-radius: 10px;
  }
  .form-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 12px;
  }
  h1 {
    margin: 0;
    font-size: 18px;
    letter-spacing: -0.4px;
  }
  p,
  small,
  span {
    color: var(--muted);
    font-weight: 400;
    line-height: 1.45;
  }
  .tabs {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: 6px;
    background: var(--canvas);
    padding: 4px;
    border-radius: 8px;
    border: 1px solid var(--line);
  }
  .engine-tabs {
    margin-bottom: 10px;
  }
  .mode-tabs {
    margin-bottom: 14px;
  }
  .compact-tabs {
    padding: 3px;
  }
  .tabs button {
    border: none;
    background: transparent;
    color: var(--muted);
    padding: 6px 8px;
    font-size: 12px;
    font-weight: 600;
  }
  .tabs button.active {
    background: #2b3440;
    color: var(--text);
  }
  .grid-2 {
    display: grid;
    grid-template-columns: 2fr 1fr;
    gap: 10px;
  }
  .grid-2.equal {
    grid-template-columns: 1fr 1fr;
  }
  .grid-3 {
    display: grid;
    grid-template-columns: 2fr 1fr 0.75fr;
    gap: 10px;
  }
  .input-action-row {
    display: flex;
    align-items: stretch;
    gap: var(--gap);
  }
  .input-action-row input {
    flex: 1;
    min-width: 0;
  }
  .browse-btn {
    flex: none;
    white-space: nowrap;
    padding: 0 12px;
  }
  label,
  .field-label {
    display: block;
    font-size: 12px;
    font-weight: 600;
    color: #c5cfd9;
    margin-bottom: 4px;
  }
  .subcard {
    background: #171b20;
    border: 1px solid var(--line);
  }
  .ssh-fields {
    margin-top: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--line);
  }
  .ssl-certs-block {
    margin-top: 10px;
    padding-top: 10px;
    border-top: 1px solid var(--line);
  }
  .ssl-certs-block .field {
    margin-bottom: 8px;
  }
  .ssl-certs-block .field:last-of-type {
    margin-bottom: 0;
  }
  .ssl-certs-block input {
    padding: 6px 9px;
    font-size: 13px;
  }
  .ssl-certs-block .browse-btn {
    padding: 0 10px;
    font-size: 12px;
  }
  .checkbox-row {
    display: flex;
    align-items: center;
    gap: var(--gap);
    margin: 0;
    cursor: pointer;
    font-size: 13px;
    font-weight: 600;
    color: #dfe7ef;
  }
  .checkbox-row.secondary {
    margin-top: 8px;
    font-size: 12px;
    font-weight: 500;
    color: #bcc7d2;
  }
  .checkbox-row span {
    color: inherit;
    font-weight: inherit;
  }
  .checkbox-row input[type='checkbox'] {
    width: auto;
    margin: 0;
    padding: 0;
    accent-color: var(--accent-blue);
  }
  .guidance {
    margin: 7px 0 0;
    padding: 8px 10px;
    font-size: 12px;
    line-height: 1.45;
    border-radius: var(--radius);
    background: #151a20;
    border: 1px solid #2e3640;
    color: #b4c0cc;
  }
  .guidance strong {
    color: var(--text);
  }
  .guidance.recommended {
    background: #132520;
    border-color: #285b48;
    color: #b7e6d2;
  }
  .guidance.warn {
    background: #2c2113;
    border-color: #6b4e1e;
    color: #f3cf88;
  }
  .guidance.warn strong {
    color: #ffe0a3;
  }
  .test-success-box {
    margin: 12px 0 0;
    padding: 10px 12px;
    border-radius: 8px;
    background: #132520;
    border: 1px solid #2b6650;
  }
  .test-success-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--gap);
  }
  .test-success-title {
    font-size: var(--ui);
    font-weight: 700;
    color: #8ee5be;
  }
  .test-success-elapsed {
    font:
      11px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 4px;
    background: #18362b;
    border: 1px solid #2f7559;
    color: #bff2da;
  }
  .test-success-meta {
    margin-top: 6px;
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 6px;
  }
  .test-meta-target {
    font:
      12px ui-monospace,
      SFMono-Regular,
      Menlo,
      monospace;
    color: #d6f3e5;
    overflow-wrap: anywhere;
  }
  .test-pill {
    font-size: 11px;
    font-weight: 600;
    padding: 1px 6px;
    border-radius: 999px;
    background: #1b342b;
    border: 1px solid #2d614e;
    color: #c3ebd8;
  }
  .test-pill.tls {
    background: #153b2e;
    border-color: #2f8062;
    color: #9bf0c9;
  }
  .test-pill.plain {
    background: #232a32;
    border-color: #46505c;
    color: #c5cfd9;
  }
  .test-pill.warn {
    background: #302514;
    border-color: #6b4e1e;
    color: #f3cf88;
  }
  .test-pill.ssh {
    background: #1c2d42;
    border-color: #3a608c;
    color: #b7d7ff;
  }
  .error-box {
    margin: 12px 0 0;
    padding: 10px 12px;
    border-radius: 8px;
    background: #2b1619;
    border: 1px solid #6e2d35;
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
  input,
  select,
  button {
    font: inherit;
    color: inherit;
    border-radius: var(--radius);
    border: 1px solid var(--control-line);
  }
  input,
  select {
    width: 100%;
    padding: 8px 10px;
    background: var(--field);
  }
  input:focus,
  select:focus {
    outline: 1px solid var(--focus);
    border-color: var(--focus);
  }
  button {
    padding: 6px 12px;
    background: var(--control);
    cursor: pointer;
    font-size: 13px;
  }
  button:enabled:hover {
    filter: brightness(1.18);
  }
  button:disabled {
    opacity: 0.55;
    cursor: default;
  }
  .close-icon-btn {
    flex: none;
    width: 30px;
    height: 30px;
    padding: 0;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font-size: 18px;
    line-height: 1;
    color: #b4c0cc;
  }
  .submit-row {
    display: flex;
    align-items: stretch;
    flex-wrap: wrap;
    gap: var(--gap);
    flex: none;
    padding: 12px 18px;
    border-top: 1px solid #35404d;
    background: #1a2027;
  }
  .cancel-btn,
  .test-btn,
  .save-only-btn {
    flex: none;
    padding: 9px 13px;
    font-size: 13.5px;
    white-space: nowrap;
  }
  .test-btn {
    background: #1a2d28;
    border-color: #2e5f50;
    color: #9ee3c3;
    font-weight: 600;
  }
  .save-only-btn {
    background: #233040;
    border-color: #3d5776;
    color: #cde4ff;
    font-weight: 600;
  }
  .primary {
    background: var(--accent-blue);
    color: #0b1929;
    border: none;
    font-weight: 650;
  }
  .submit {
    flex: 1;
    min-width: 110px;
    padding: 9px 14px;
    font-size: 13.5px;
    white-space: nowrap;
  }
  h2 {
    margin: 14px 0 5px;
    font-size: var(--small);
    color: var(--muted);
    font-weight: 600;
  }
  .advanced {
    border-top: 1px solid var(--control-line);
  }
  .advanced > summary {
    display: flex;
    gap: var(--gap);
    align-items: center;
    cursor: pointer;
    font-size: var(--ui);
    font-weight: 600;
    padding: 9px 2px;
    white-space: nowrap;
  }
  .advanced > summary::-webkit-details-marker {
    display: none;
  }
  .advanced > summary::before {
    content: '';
    width: 6px;
    height: 6px;
    border: solid var(--muted);
    border-width: 0 1.5px 1.5px 0;
    transform: rotate(-45deg);
    margin-right: 3px;
    flex: none;
  }
  .advanced[open] > summary::before {
    transform: rotate(45deg);
  }
  .advanced > summary span {
    margin-left: auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-size: var(--small);
  }
  .advanced > summary:hover,
  .advanced > summary:hover span {
    color: var(--text);
  }
  .advanced > summary span.warning {
    color: #ffcd81;
  }
  .advanced .subcard {
    margin: 0 0 8px;
    border: none;
  }
  .form-scroll {
    container-type: inline-size;
    min-height: 0;
    overflow: auto;
    padding: 14px 20px 10px;
  }
  .form-top {
    margin-bottom: 10px;
  }
  .selectors,
  .appearance,
  .storage,
  .colors {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  .selectors {
    margin-bottom: 9px;
  }
  .selectors .tabs {
    flex: 1 1 195px;
    margin-bottom: 0;
  }
  .selectors button {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 5px;
    padding: 4px 2px;
    white-space: nowrap;
  }
  .appearance {
    justify-content: space-between;
    margin-bottom: 9px;
  }
  .appearance span,
  .storage span {
    font-size: 12px;
  }
  .colors {
    gap: 7px;
  }
  .colors span {
    font-size: 11px;
  }
  .colors button {
    font-size: 11px;
    padding: 2px 5px;
  }
  .colors .swatch {
    padding: 0;
    width: 16px;
    height: 16px;
    border-radius: 50%;
  }
  .colors button[aria-pressed='true'] {
    outline: 1px solid #eef5ff;
    outline-offset: 1px;
  }
  .storage {
    margin: 0 0 6px;
    gap: 8px 18px;
  }
  .storage .secondary {
    margin: 0;
  }
  .field {
    min-width: 0;
    margin-bottom: 8px;
  }
  .field input,
  .field select {
    padding: 6px 9px;
    font-size: 13px;
  }
  .subcard {
    margin: 8px 0 0;
    padding: 9px 11px;
    border-radius: var(--radius);
  }
  .ssl-fields {
    margin-top: 6px;
    padding-top: 6px;
  }
  .ssl-fields .guidance:not(.warn):not(.recommended) {
    padding: 0;
    border: 0;
    background: none;
  }
  .ssl-fields .field {
    margin-bottom: 0;
  }
  @container (min-width: 460px) {
    .subcard:has(.ssl-fields) {
      display: grid;
      align-items: center;
      grid-template-columns: auto minmax(0, 1fr);
      column-gap: 16px;
    }
    .ssl-fields,
    .ssl-fields .field {
      display: contents;
    }
    .ssl-fields .guidance,
    .ssl-certs-block {
      grid-column: 1 / -1;
    }
    .ssl-fields label {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip-path: inset(50%);
    }
  }
  .ssl-certs-block {
    margin-top: 7px;
    padding-top: 7px;
  }
  .ssl-certs-block summary {
    font-size: 12px;
    cursor: pointer;
    color: #bad5ef;
  }
  .ssl-certs-block[open] summary {
    margin-bottom: 10px;
  }
  .feedback {
    scroll-margin: 10px;
  }
</style>
