export interface RuntimeStatusDto {
  state: string;
  publicUrl?: string | null;
  desktopPort?: number | null;
  /** Absolute `--data-root` the host passes to the backend for the current auth mode (derived, not persisted). */
  dataRoot?: string | null;
  /** Chosen parent directory. Null means the default, omission means this host lacks the picker. */
  dataRootBase?: string | null;
  pid?: number | null;
  tunnelRunning: boolean;
  externalTunnelDetected?: boolean;
  upbitCredentialsConfigured?: boolean;
  /** Local Keychain metadata only. Exchange read mode is reported separately by trading_control. */
  upbitCredentialState?: 'missing' | 'stored' | 'unavailable';
  oauthOwnerCodeAvailable: boolean;
  lastError?: string | null;
}

export interface DesktopBootstrapDto {
  desktopBaseUrl: string;
  desktopToken: string;
  publicPort: number;
  domain: string;
  authMode: string;
  tradingMcpEnabled: boolean;
  balancePrivacyMasked: boolean;
  runtime: RuntimeStatusDto;
}

export interface AppConfigDto {
  domain: string;
  publicPort: number;
  authMode: string;
  tradingMcpEnabled: boolean;
  balancePrivacyMasked: boolean;
}

export interface RuntimeLogsDto {
  content: string;
  logPath: string;
}
