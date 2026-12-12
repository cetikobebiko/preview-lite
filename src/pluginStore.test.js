import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { get } from 'svelte/store';
import {
  installedPlugins,
  inspectionCandidate,
  activeExecutions,
  MAX_TERMINAL_ACTIVE_EXECUTIONS,
  pluginBackendGate,
  checkPluginBackendGate,
  refreshInstalledPlugins,
  inspectPlugin,
  installPlugin,
  grantConsent,
  uninstallPlugin,
  togglePluginEnabled,
  startPluginHook,
  cancelPlugin,
  pollExecutionStatus,
} from './pluginStore.js';
import * as pluginBackend from './services/backend/plugins.js';
import * as featureRegistry from './featureRegistry.js';
import { FeatureUnavailableError } from './featureActionGuard.js';

vi.mock('./services/backend/plugins.js', () => ({
  listInstalledPlugins: vi.fn(),
  inspectPluginPackage: vi.fn(),
  installPluginPackage: vi.fn(),
  grantPluginConsent: vi.fn(),
  uninstallPlugin: vi.fn(),
  setPluginEnabled: vi.fn(),
  startPluginExecution: vi.fn(),
  cancelPluginExecution: vi.fn(),
  getPluginExecutionStatus: vi.fn(),
  getPluginFeatureStatus: vi.fn(),
}));

describe('pluginStore & frontend actions', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    installedPlugins.set([]);
    inspectionCandidate.set(null);
    activeExecutions.set({});
  });

  afterEach(() => {
    vi.unstubAllEnvs();
  });

  it('fails with FeatureUnavailableError in a production build (plugin_system is development-only)', async () => {
    vi.stubEnv('DEV', false);
    await expect(checkPluginBackendGate()).rejects.toThrow(FeatureUnavailableError);
    await expect(refreshInstalledPlugins()).rejects.toThrow(FeatureUnavailableError);
    await expect(inspectPlugin('/some/path')).rejects.toThrow(FeatureUnavailableError);
    await expect(installPlugin('/some/path', 'digest123')).rejects.toThrow(FeatureUnavailableError);
    await expect(grantConsent('p1', 'digest123', [])).rejects.toThrow(FeatureUnavailableError);
    await expect(uninstallPlugin('p1')).rejects.toThrow(FeatureUnavailableError);
    await expect(togglePluginEnabled('p1', true)).rejects.toThrow(FeatureUnavailableError);
    await expect(startPluginHook('p1', 'on_custom_command')).rejects.toThrow(FeatureUnavailableError);
    await expect(cancelPlugin('exec-1')).rejects.toThrow(FeatureUnavailableError);
    await expect(pollExecutionStatus('exec-1')).rejects.toThrow(FeatureUnavailableError);
    for (const fn of Object.values(pluginBackend)) {
      if (typeof fn === 'function') expect(fn).not.toHaveBeenCalled();
    }
  });

  it('reaches the backend in a development build without any registry override', async () => {
    vi.stubEnv('DEV', true);
    pluginBackend.listInstalledPlugins.mockResolvedValue([]);
    await expect(refreshInstalledPlugins()).resolves.toEqual([]);
    expect(pluginBackend.listInstalledPlugins).toHaveBeenCalledTimes(1);
  });

  describe('backend gate parity (development build)', () => {
    beforeEach(() => {
      vi.stubEnv('DEV', true);
      pluginBackendGate.set({ checked: false, enabled: false, buildProfile: null });
    });

    it('records an open backend gate', async () => {
      pluginBackend.getPluginFeatureStatus.mockResolvedValue({ enabled: true, build_profile: 'development' });
      await checkPluginBackendGate();
      expect(get(pluginBackendGate)).toEqual({ checked: true, enabled: true, buildProfile: 'development' });
    });

    it('records a closed backend gate when the frontend is open (mismatch)', async () => {
      pluginBackend.getPluginFeatureStatus.mockResolvedValue({ enabled: false, build_profile: 'production' });
      await checkPluginBackendGate();
      expect(get(pluginBackendGate)).toEqual({ checked: true, enabled: false, buildProfile: 'production' });
    });

    it('fails closed when the status query fails or returns garbage', async () => {
      pluginBackend.getPluginFeatureStatus.mockRejectedValue(new Error('no command'));
      await checkPluginBackendGate();
      expect(get(pluginBackendGate)).toMatchObject({ checked: true, enabled: false });

      pluginBackend.getPluginFeatureStatus.mockResolvedValue({ enabled: 'yes' });
      await checkPluginBackendGate();
      expect(get(pluginBackendGate)).toMatchObject({ checked: true, enabled: false });
    });
  });

  describe('with enabled plugin feature context in test harness', () => {
    beforeEach(() => {
      vi.spyOn(featureRegistry, 'getFeaturePresentation').mockReturnValue({
        featureId: 'plugin_system',
        status: 'stable',
        badge: '',
        runnable: true,
        visible: true,
        warning: '',
        reason: '',
      });
    });

    it('inspectPlugin retains package_path and updates inspectionCandidate store', async () => {
      pluginBackend.inspectPluginPackage.mockResolvedValue({
        manifest: {
          id: 'test-plugin',
          name: 'Test Plugin',
          version: '1.0.0',
          permissions: ['plugin:log'],
          hooks: ['on_custom_command'],
        },
        package_digest: 'abcd1234efgh',
      });

      const res = await inspectPlugin('/path/to/my-plugin');
      expect(res.package_path).toBe('/path/to/my-plugin');
      expect(get(inspectionCandidate)).toEqual({
        manifest: {
          id: 'test-plugin',
          name: 'Test Plugin',
          version: '1.0.0',
          permissions: ['plugin:log'],
          hooks: ['on_custom_command'],
        },
        package_digest: 'abcd1234efgh',
        package_path: '/path/to/my-plugin',
      });
    });

    it('installPlugin invokes install backend, clears candidate, and refreshes list', async () => {
      pluginBackend.installPluginPackage.mockResolvedValue({
        plugin_id: 'test-plugin',
        version: '1.0.0',
        package_digest: 'abcd1234efgh',
      });
      pluginBackend.listInstalledPlugins.mockResolvedValue([
        {
          id: 'test-plugin',
          name: 'Test Plugin',
          version: '1.0.0',
          enabled: false,
        },
      ]);

      inspectionCandidate.set({ package_path: '/path/to/my-plugin' });
      await installPlugin('/path/to/my-plugin', 'abcd1234efgh');

      expect(pluginBackend.installPluginPackage).toHaveBeenCalledWith('/path/to/my-plugin', 'abcd1234efgh');
      expect(get(inspectionCandidate)).toBeNull();
      expect(get(installedPlugins)).toHaveLength(1);
    });

    it('grantConsent invokes grant consent backend and refreshes list', async () => {
      pluginBackend.grantPluginConsent.mockResolvedValue({
        plugin_id: 'test-plugin',
        consent_policy_version: 1,
      });
      pluginBackend.listInstalledPlugins.mockResolvedValue([
        {
          id: 'test-plugin',
          name: 'Test Plugin',
          version: '1.0.0',
          enabled: false,
          consent_policy_version: 1,
        },
      ]);

      await grantConsent('test-plugin', 'abcd1234efgh', ['plugin:log']);
      expect(pluginBackend.grantPluginConsent).toHaveBeenCalledWith('test-plugin', 'abcd1234efgh', ['plugin:log']);
      expect(get(installedPlugins)).toHaveLength(1);
    });

    it('startPluginHook generates UUID executionId, invokes backend, and tracks active executions', async () => {
      pluginBackend.startPluginExecution.mockResolvedValue({
        execution_id: 'mock-uuid',
        plugin_id: 'test-plugin',
        hook_name: 'on_custom_command',
        state: 'RUNNING',
      });

      await startPluginHook('test-plugin', 'on_custom_command', '{"test":true}');
      expect(pluginBackend.startPluginExecution).toHaveBeenCalledWith(
        'test-plugin',
        'on_custom_command',
        '{"test":true}',
        expect.any(String),
      );
      const executions = get(activeExecutions);
      expect(Object.keys(executions)).toHaveLength(1);
      const firstExec = Object.values(executions)[0];
      expect(firstExec.plugin_id).toBe('test-plugin');
      expect(firstExec.hook_name).toBe('on_custom_command');
      expect(firstExec.state).toBe('RUNNING');
    });

    it('prunes oldest terminal records in activeExecutions while keeping running entries intact', async () => {
      const seed = {
        'running-1': { execution_id: 'running-1', state: 'RUNNING' },
      };
      for (let i = 0; i < MAX_TERMINAL_ACTIVE_EXECUTIONS + 5; i += 1) {
        seed[`term-${i}`] = {
          execution_id: `term-${i}`,
          state: i % 2 === 0 ? 'COMPLETED' : 'FAILED',
        };
      }
      activeExecutions.set(seed);

      pluginBackend.getPluginExecutionStatus.mockResolvedValue({
        execution_id: 'term-newest',
        state: 'COMPLETED',
      });

      await pollExecutionStatus('term-newest');

      const executions = get(activeExecutions);
      expect(executions['running-1']).toEqual({ execution_id: 'running-1', state: 'RUNNING' });
      expect(executions['term-newest']).toEqual({ execution_id: 'term-newest', state: 'COMPLETED' });
      expect(executions['term-0']).toBeUndefined();
      expect(executions['term-5']).toBeUndefined();
      expect(executions['term-6']).toBeDefined();

      const terminalEntries = Object.values(executions).filter((entry) => entry.state !== 'RUNNING');
      expect(terminalEntries).toHaveLength(MAX_TERMINAL_ACTIVE_EXECUTIONS);
    });
  });
});
