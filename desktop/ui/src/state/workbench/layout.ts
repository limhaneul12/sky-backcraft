export type RailMode = 'expanded' | 'collapsed';
export type WorkspaceId = 'now' | 'activity' | 'account' | 'research' | 'connection' | 'settings';

export const WORKSPACE_META: Record<WorkspaceId, { label: string; authorityLabel: string }> = {
  now: { label: '지금', authorityLabel: '상태 · 내가 할 일 · 손익' },
  activity: { label: '활동', authorityLabel: 'AI 판단 · 주문 · 체결' },
  account: { label: '계좌', authorityLabel: '자본 · 배정 · 한도' },
  research: { label: '연구', authorityLabel: '전략 · 백테스트 · 모의투자' },
  connection: { label: '연결', authorityLabel: '업비트 시세 · 계좌 스트림' },
  settings: { label: '설정', authorityLabel: '키 · 권한 · 저장소' },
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
