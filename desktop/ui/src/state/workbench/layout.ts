export type RailMode = 'expanded' | 'collapsed';
export type WorkspaceId = 'home' | 'strategy' | 'paper' | 'live' | 'system' | 'websocket';

export const WORKSPACE_META: Record<WorkspaceId, { label: string; authorityLabel: string }> = {
  home: { label: '홈', authorityLabel: '실투자 · 모의투자 요약' },
  strategy: { label: '전략 · 백테스트', authorityLabel: 'AI 리서치 관제' },
  paper: { label: '모의투자', authorityLabel: '실시간 WS · REST 복구' },
  live: { label: '실투자', authorityLabel: 'UPBIT 실계좌 LIVE' },
  system: { label: '서버 · 시스템', authorityLabel: 'MCP · 연결 · 저장소' },
  websocket: { label: '웹소켓', authorityLabel: 'UPBIT 시세 · 계좌 스트림' },
};

export const RAIL_MODE_STORAGE_KEY = 'sky-backcraft.railMode';

export function readStoredRailMode(): RailMode | null {
  if (typeof window === 'undefined') return null;
  try {
    const raw = window.localStorage.getItem(RAIL_MODE_STORAGE_KEY);
    return raw === 'expanded' || raw === 'collapsed' ? raw : null;
  } catch {
    return null;
  }
}

export function writeStoredRailMode(mode: RailMode): void {
  if (typeof window === 'undefined') return;
  try {
    window.localStorage.setItem(RAIL_MODE_STORAGE_KEY, mode);
  } catch {
    // Ignore storage quota / security errors
  }
}
