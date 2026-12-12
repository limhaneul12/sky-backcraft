import type {
  AppConfigDto,
  DesktopBootstrapDto,
  RuntimeLogsDto,
  RuntimeStatusDto,
} from './contracts';

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export type TransportMode = 'TAURI_CONNECTED' | 'STANDALONE_CONNECTED' | 'OFFLINE_DISCONNECTED';

export function isTauriEnvironment(): boolean {
  return typeof window !== 'undefined' && typeof window.__TAURI_INTERNALS__ !== 'undefined';
}

async function tauriInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  if (!isTauriEnvironment()) {
    throw new Error(`Tauri host unavailable: cannot invoke "${command}" outside desktop shell.`);
  }
  const core = await import('@tauri-apps/api/core');
  return core.invoke<T>(command, args);
}

export async function getDesktopBootstrap(): Promise<DesktopBootstrapDto> {
  return tauriInvoke<DesktopBootstrapDto>('get_desktop_bootstrap');
}

export async function getRuntimeStatus(): Promise<RuntimeStatusDto> {
  return tauriInvoke<RuntimeStatusDto>('get_runtime_status');
}

export async function updateRuntimeConfig(config: AppConfigDto): Promise<RuntimeStatusDto> {
  return tauriInvoke<RuntimeStatusDto>('update_runtime_config', { config });
}

export async function controlRuntime(action: 'start' | 'stop' | 'restart'): Promise<RuntimeStatusDto> {
  return tauriInvoke<RuntimeStatusDto>('control_runtime', { action });
}

/** The native host owns both secure input and confirmation. Never pass key material through IPC. */
export async function manageUpbitCredentials(action: 'save' | 'delete'): Promise<RuntimeStatusDto> {
  return tauriInvoke<RuntimeStatusDto>('manage_upbit_credentials', { action });
}

/** Only the native picker supplies a directory. No path is accepted from the webview. */
export async function manageDataRoot(action: 'choose' | 'reset'): Promise<RuntimeStatusDto> {
  return tauriInvoke<RuntimeStatusDto>('manage_data_root', { action });
}

export async function copyOAuthOwnerCode(): Promise<{ copied: boolean }> {
  return tauriInvoke<{ copied: boolean }>('copy_oauth_owner_code');
}

export async function readRuntimeLogs(maxBytes = 65536): Promise<RuntimeLogsDto> {
  return tauriInvoke<RuntimeLogsDto>('read_runtime_logs', { maxBytes });
}

export interface DesktopConnectionConfig {
  baseUrl: string;
  token: string;
}

export function normalizeBaseUrl(raw: string): string {
  return raw.trim().replace(/\/+$/, '');
}
