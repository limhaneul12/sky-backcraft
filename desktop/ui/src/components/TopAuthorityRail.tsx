import {
  Eye,
  EyeOff,
  Moon,
  OctagonAlert,
  PanelRight,
  Search,
  Sun,
  TrendingUp,
} from 'lucide-react';
import { realtimeChip } from '@/lib/connection';
import { WORKSPACE_META, useWorkbench } from '@/state/workbench';
import { StatusBadge } from './ui/Primitives';
import { RelativeTime, formatAge, useNow } from './ui/RelativeTime';
import { StatusGlyph, type StatusGlyphKind } from './ui/StatusGlyph';
import { useControlSnapshot, type ControlSnapshot } from './GlobalAuthorityBanner';

interface ChipView {
  glyph: StatusGlyphKind;
  label: string;
  className: string;
}

const NEUTRAL_CHIP = 'border border-[var(--border-strong)] bg-[var(--card)]';

function transmissionChip(
  control: ControlSnapshot,
  authExpired: boolean,
  connected: boolean,
  nowMs: number,
): ChipView {
  if (authExpired) return { glyph: 'unknown', label: '전송 상태 확인 불가', className: NEUTRAL_CHIP };
  if (!connected) return { glyph: 'unknown', label: '전송 상태 미연결', className: NEUTRAL_CHIP };
  if (control.emergencyLatched) {
    return { glyph: 'estop', label: '긴급 정지 걸림', className: 'authority-chip-estop' };
  }
  // A value that was never read stays "확인 중"/"조회 실패", never off. A value that was read and
  // can no longer be verified keeps its identity with its age: last known ON still says ON.
  if (control.liveSendEnabled !== null && control.sendUnverified) {
    const age =
      control.sendConfirmedAtMs !== null
        ? ` · 마지막 확인 ${formatAge(Math.max(0, Math.floor((nowMs - control.sendConfirmedAtMs) / 1000)))}`
        : '';
    const why = control.sendFreshness.kind === 'FAILED' ? '조회 실패' : '미갱신';
    return control.liveSendEnabled
      ? { glyph: 'live', label: `실주문 전송 켜짐${age} · ${why}`, className: 'authority-chip-live' }
      : { glyph: 'unknown', label: `전송 상태 미확인 · 마지막 확인 꺼짐${age.replace(' · 마지막 확인', '')} · ${why}`, className: NEUTRAL_CHIP };
  }
  if (control.sendFreshness.kind === 'FAILED') {
    return { glyph: 'unknown', label: '전송 상태 미확인 · 제어 조회 실패', className: NEUTRAL_CHIP };
  }
  if (control.liveSendEnabled === null) {
    return { glyph: 'unknown', label: '전송 상태 확인 중', className: NEUTRAL_CHIP };
  }
  return control.liveSendEnabled
    ? { glyph: 'live', label: '실주문 전송 켜짐', className: 'authority-chip-live' }
    : { glyph: 'off', label: '실주문 전송 꺼짐', className: NEUTRAL_CHIP };
}

export function TopAuthorityRail() {
  const {
    client,
    transportMode,
    workspace,
    theme,
    toggleTheme,
    balanceMasked,
    toggleBalanceMasked,
    inspectorOpen,
    setInspectorOpen,
    wsDrawerOpen,
    setWsDrawerOpen,
    setCommandPaletteOpen,
    setLiveSendModalOpen,
    setEstopModalOpen,
    realtimeStatus,
    streamHealth,
    lastStreamEventAtMs,
    authExpired,
  } = useWorkbench();

  const control = useControlSnapshot();
  const now = useNow();
  const chip = transmissionChip(control, authExpired, Boolean(client), now);
  const meta = WORKSPACE_META[workspace];

  const stream = realtimeChip({ hasClient: Boolean(client), authExpired, streamHealth, status: realtimeStatus });

  return (
    <header className="h-11 shrink-0 bg-[var(--sidebar)] border-b border-[var(--border)] px-3 flex items-center justify-between gap-2 select-none">
      {/* Left Brand + Transport Truth + Breadcrumb */}
      <div className="flex items-center gap-2 min-w-0 overflow-hidden">
        <div className="flex items-center gap-1.5 font-semibold text-section tracking-tight text-[var(--foreground)] shrink-0">
          <TrendingUp className="w-4 h-4 text-[var(--primary)]" strokeWidth={1.75} />
          <span>Sky Backcraft</span>
        </div>

        {transportMode === 'TAURI_CONNECTED' ? (
          <StatusBadge tone="muted" title="전용 127.0.0.1 Desktop 루프백 리스너 연결됨">
            DESKTOP LOOPBACK
          </StatusBadge>
        ) : transportMode === 'STANDALONE_CONNECTED' ? (
          <StatusBadge tone="muted" title="Standalone 로컬 루프백 연결됨">
            LOCAL LOOPBACK
          </StatusBadge>
        ) : (
          <StatusBadge tone="warn" title="Tauri 호스트 또는 Desktop 루프백 미연결">
            OFFLINE / DISCONNECTED
          </StatusBadge>
        )}

        <span className="text-[var(--border-strong)]">/</span>
        <span className="text-caption font-medium text-[var(--foreground)] truncate">{meta.label}</span>
      </div>

      {/* Center Command Palette Trigger */}
      <button
        type="button"
        onClick={() => setCommandPaletteOpen(true)}
        className="hidden md:flex items-center justify-between gap-3 h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-caption text-[var(--muted-foreground)] transition-colors w-56 min-w-0 shrink"
      >
        <span className="flex items-center gap-1.5 truncate">
          <Search className="w-3.5 h-3.5 shrink-0" strokeWidth={1.5} />
          <span>전략 · 세션 · 워크스페이스 이동</span>
        </span>
        <kbd className="num text-caption px-1 rounded border border-[var(--border)] bg-[var(--card)]">
          ⌘K
        </kbd>
      </button>

      {/* Right Authority & Safety Controls */}
      <div className="flex items-center gap-1.5 shrink-0">
        {/* Theme toggle */}
        <button
          type="button"
          onClick={toggleTheme}
          title={theme === 'dark' ? '라이트 테마로 전환' : '다크 테마로 전환'}
          aria-label="테마 전환"
          className="h-7 w-7 rounded border border-[var(--border-strong)] bg-[var(--card)] hover:border-[var(--primary)] flex items-center justify-center text-[var(--muted-foreground)] hover:text-[var(--foreground)] transition-colors"
        >
          {theme === 'dark' ? (
            <Sun className="w-3.5 h-3.5" strokeWidth={1.5} />
          ) : (
            <Moon className="w-3.5 h-3.5" strokeWidth={1.5} />
          )}
        </button>

        {/* Privacy Mask Toggle (default ON) */}
        <button
          type="button"
          onClick={toggleBalanceMasked}
          aria-pressed={balanceMasked}
          title="잔고 및 손익 금액 마스킹 전환 (기본 ON)"
          className="h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--card)] hover:border-[var(--primary)] text-caption flex items-center gap-1.5 transition-colors"
        >
          {balanceMasked ? (
            <EyeOff className="w-3.5 h-3.5 text-[var(--warn)]" strokeWidth={1.6} />
          ) : (
            <Eye className="w-3.5 h-3.5 text-[var(--muted-foreground)]" strokeWidth={1.6} />
          )}
          <span className="hidden sm:inline">{balanceMasked ? '금액 숨김' : '금액 표시'}</span>
        </button>

        {/* Realtime freshness; opens the health monitor */}
        <button
          type="button"
          onClick={() => setWsDrawerOpen((prev) => !prev)}
          aria-expanded={wsDrawerOpen}
          title="실시간 수신 모니터 열기/접기"
          className="h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--card)] hover:border-[var(--primary)] text-caption flex items-center gap-1.5 whitespace-nowrap"
        >
          <StatusGlyph kind={stream.glyph} label={stream.label} />
          {lastStreamEventAtMs !== null ? (
            <RelativeTime atMs={lastStreamEventAtMs} className="hidden xl:inline text-[var(--muted-foreground)]" />
          ) : null}
        </button>

        {/* Live order transmission chip */}
        <button
          type="button"
          data-testid="transmission-chip"
          disabled={authExpired}
          onClick={() => setLiveSendModalOpen(true)}
          title="실주문 전송 스위치 (프로세스 재시작 시 항상 꺼짐)"
          className={`h-7 px-2 rounded text-caption font-semibold whitespace-nowrap disabled:opacity-60 ${chip.className}`}
        >
          <StatusGlyph kind={chip.glyph} label={chip.label} inherit />
        </button>

        {/* Emergency stop */}
        <button
          type="button"
          disabled={authExpired}
          onClick={() => setEstopModalOpen(true)}
          title="긴급 정지 (⇧⌘.): 되돌릴 수 없음 · 이 버전에는 해제 방법이 없고, 걸리면 이 서버는 청산·손절을 포함해 어떤 주문도 보내지 않습니다"
          className="h-7 px-2 rounded border-2 border-[var(--authority-estop-bg)] bg-[var(--card)] text-caption font-semibold flex items-center gap-1 whitespace-nowrap disabled:opacity-60"
        >
          <OctagonAlert className="w-3.5 h-3.5" strokeWidth={1.75} />
          <span>{authExpired ? '긴급 정지 · 잠김' : '긴급 정지'}</span>
          <kbd aria-hidden="true" className="hidden xl:inline num font-normal text-caption text-[var(--muted-foreground)]">
            ⇧⌘.
          </kbd>
        </button>

        {/* Evidence Inspector Toggle */}
        <button
          type="button"
          onClick={() => setInspectorOpen((prev) => !prev)}
          aria-pressed={inspectorOpen}
          title="상세 원문 보기 (⌘I)"
          aria-label="상세 원문 보기"
          className={`h-7 w-7 rounded border flex items-center justify-center transition-colors ${
            inspectorOpen
              ? 'border-[var(--primary)] bg-[var(--primary)]/12 text-[var(--primary)]'
              : 'border-[var(--border)] bg-[var(--card)] text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
          }`}
        >
          <PanelRight className="w-3.5 h-3.5" strokeWidth={1.6} />
        </button>
      </div>
    </header>
  );
}
