import { guardFeatureAction } from './featureActionGuard.js';
import { getRuntimeFeatureContext } from './featureRegistry.js';
import {
  cancelPluginExecution as cancelPluginExecutionBackend,
  getPluginExecutionStatus as getPluginExecutionStatusBackend,
  getPluginFeatureStatus as getPluginFeatureStatusBackend,
  grantPluginConsent as grantPluginConsentBackend,
  inspectPluginPackage as inspectPluginPackageBackend,
  installPluginPackage as installPluginPackageBackend,
  listInstalledPlugins as listInstalledPluginsBackend,
  setPluginEnabled as setPluginEnabledBackend,
  startPluginExecution as startPluginExecutionBackend,
  uninstallPlugin as uninstallPluginBackend,
} from './services/backend/plugins.js';

function createRuneState(initial) {
  let current = $state.raw(initial);
  return {
    get value() {
      return current;
    },
    set value(next) {
      current = next;
    },
    set(next) {
      current = next;
    },
    update(updater) {
      current = updater(current);
    },
  };
}

// Yüklü eklentilerin listesi
export const installedPlugins = createRuneState([]);

// En son incelenen aday paket (Inspect/Review)
export const inspectionCandidate = createRuneState(null);

// Aktif yürütmelerin durum haritası: { [executionId]: PluginExecutionStatus }
export const activeExecutions = createRuneState({});
export const MAX_TERMINAL_ACTIVE_EXECUTIONS = 100;

const TERMINAL_EXECUTION_STATES = new Set([
  'COMPLETED',
  'CANCELLED',
  'FAILED',
  'TIMED_OUT',
]);

function isTerminalExecutionState(state) {
  return typeof state === 'string' && TERMINAL_EXECUTION_STATES.has(state);
}

function upsertActiveExecution(prev, executionId, record) {
  const next = { ...prev };
  // Move updated entries to the newest position so recently finished executions
  // are never evicted before older terminal records.
  delete next[executionId];
  next[executionId] = record;

  const terminalKeys = [];
  for (const [id, entry] of Object.entries(next)) {
    if (isTerminalExecutionState(entry?.state)) {
      terminalKeys.push(id);
    }
  }

  const excess = terminalKeys.length - MAX_TERMINAL_ACTIVE_EXECUTIONS;
  if (excess > 0) {
    for (let index = 0; index < excess; index += 1) {
      delete next[terminalKeys[index]];
    }
  }

  return next;
}

// Son kanca yürütmeleri (en yeni başta), pluginHookDispatcher yazar, PluginManagerModal
// gösterir: { execution_id, plugin_id, plugin_name, hook_name, origin: "auto"|"manual",
// state, result, error, started_at }. state ayrıca "DISCARDED" olabilir (belge değişti).
export const pluginExecutionHistory = createRuneState([]);

// Backend gate as last observed. `checked: false` until the first query; any
// failure reads as closed (fail-closed).
export const pluginBackendGate = createRuneState({ checked: false, enabled: false, buildProfile: null });

export async function checkPluginBackendGate() {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      let gate;
      try {
        const status = await getPluginFeatureStatusBackend();
        gate = {
          checked: true,
          enabled: status?.enabled === true,
          buildProfile: typeof status?.build_profile === 'string' ? status.build_profile : null,
        };
      } catch {
        gate = { checked: true, enabled: false, buildProfile: null };
      }
      pluginBackendGate.set(gate);
      return gate;
    },
  );
}

export async function refreshInstalledPlugins() {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const plugins = await listInstalledPluginsBackend();
      installedPlugins.set(plugins);
      return plugins;
    },
  );
}

export async function inspectPlugin(packagePath) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const result = await inspectPluginPackageBackend(packagePath);
      const candidateWithMeta = {
        ...result,
        package_path: packagePath,
      };
      inspectionCandidate.set(candidateWithMeta);
      return candidateWithMeta;
    },
  );
}

export async function grantConsent(pluginId, expectedPackageDigest, expectedPermissions) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const result = await grantPluginConsentBackend(pluginId, expectedPackageDigest, expectedPermissions);
      await refreshInstalledPlugins();
      return result;
    },
  );
}

export async function installPlugin(packagePath, expectedDigest) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const result = await installPluginPackageBackend(packagePath, expectedDigest);
      inspectionCandidate.set(null);
      await refreshInstalledPlugins();
      return result;
    },
  );
}

export async function uninstallPlugin(pluginId) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      await uninstallPluginBackend(pluginId);
      await refreshInstalledPlugins();
    },
  );
}

export async function togglePluginEnabled(pluginId, enabled) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const result = await setPluginEnabledBackend(pluginId, enabled);
      await refreshInstalledPlugins();
      return result;
    },
  );
}

export async function startPluginHook(pluginId, hookName, payloadJson = "{}") {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const executionId = crypto.randomUUID();
      const startResult = await startPluginExecutionBackend(
        pluginId,
        hookName,
        payloadJson,
        executionId,
      );

      activeExecutions.update((prev) =>
        upsertActiveExecution(prev, executionId, {
          execution_id: executionId,
          plugin_id: pluginId,
          hook_name: hookName,
          state: "RUNNING",
          result: null,
          error: null,
        }),
      );

      return startResult;
    },
  );
}

export async function cancelPlugin(executionId) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      await cancelPluginExecutionBackend(executionId);
    },
  );
}

export async function pollExecutionStatus(executionId) {
  return await guardFeatureAction(
    'plugin_system',
    getRuntimeFeatureContext(),
    async () => {
      const status = await getPluginExecutionStatusBackend(executionId);
      activeExecutions.update((prev) =>
        upsertActiveExecution(prev, executionId, status),
      );
      return status;
    },
  );
}
