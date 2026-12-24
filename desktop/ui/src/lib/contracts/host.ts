export interface RuntimeStatusDto {
  state: string;
  desktopPort?: number | null;
  /** Absolute `--data-root` the host passes to the backend (derived, not persisted). */
  dataRoot?: string | null;
  /** Chosen parent directory. Null means the default, omission means this host lacks the picker. */
  dataRootBase?: string | null;
  pid?: number | null;
  upbitCredentialsConfigured?: boolean;
  /** Local Keychain metadata only. Exchange read mode is reported separately by trading_control. */
  upbitCredentialState?: 'missing' | 'stored' | 'unavailable';
  sleepPrevented?: boolean;
  lastError?: string | null;
}

export interface DesktopBootstrapDto {
  desktopBaseUrl: string;
  desktopToken: string;
  publicPort: number;
  tradingMcpEnabled: boolean;
  balancePrivacyMasked: boolean;
  maxModelEvents: number;
  maxRunEvents: number;
  runtime: RuntimeStatusDto;
}

export interface AppConfigDto {
  publicPort: number;
  tradingMcpEnabled: boolean;
  balancePrivacyMasked: boolean;
  maxModelEvents?: number;
  maxRunEvents?: number;
}

export interface RuntimeLogsDto {
  content: string;
  logPath: string;
}
