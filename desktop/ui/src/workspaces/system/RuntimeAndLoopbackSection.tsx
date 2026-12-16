import { memo, useEffect, useState } from 'react';
import { Copy, Globe, Play, Radio, RotateCw, Server, Square } from 'lucide-react';
import {
  controlRuntime,
  copyOAuthOwnerCode,
  isTauriEnvironment,
  readRuntimeLogs,
  updateRuntimeConfig,
} from '@/lib/tauri';
import { useWorkbench } from '@/state/workbench';
import { StatusBadge } from '@/components/ui/Primitives';
import { UpbitConnection } from '../UpbitConnection';
import { DataRootControl } from '../DataRootControl';
import { runtimeStateLabel } from './systemWorkspaceModel';

interface RuntimeAndLoopbackSectionProps {
  onError: (message: string | null) => void;
}

export const RuntimeAndLoopbackSection = memo(function RuntimeAndLoopbackSection({
  onError,
}: RuntimeAndLoopbackSectionProps) {
  const {
    bootstrap,
    runtimeStatus,
    client,
    refreshBootstrap,
    connectStandalone,
    disconnectStandalone,
    pushToast,
  } = useWorkbench();

  const inTauri = isTauriEnvironment();

  // Standalone loopback connection form (for browser dev/diagnostics outside Tauri)
  const [standaloneUrl, setStandaloneUrl] = useState('http://127.0.0.1:8130');
  const [standaloneToken, setStandaloneToken] = useState('');

  // Tauri runtime config state
  const savedDomain = bootstrap?.domain ?? 'skybackcraft.store';
  const savedPort = bootstrap?.publicPort ?? 8130;
  const savedAuth = bootstrap?.authMode ?? 'oauth';
  const savedTrading = bootstrap?.tradingMcpEnabled ?? false;
  const [domain, setDomain] = useState(savedDomain);
  const [publicPort, setPublicPort] = useState(savedPort);
  const [authMode, setAuthMode] = useState(savedAuth);
  const [tradingMcpEnabled, setTradingMcpEnabled] = useState(savedTrading);
  const [logsText, setLogsText] = useState('');
  const [logPath, setLogPath] = useState('');
  const [hostBusy, setHostBusy] = useState(false);

  // A Keychain or data-root status refresh must not discard edits to the network settings.
  useEffect(() => {
    setDomain(savedDomain);
    setPublicPort(savedPort);
    setAuthMode(savedAuth);
    setTradingMcpEnabled(savedTrading);
  }, [savedDomain, savedPort, savedAuth, savedTrading]);

  const handleHostControl = async (action: 'start' | 'stop' | 'restart') => {
    setHostBusy(true);
    onError(null);
    try {
      await controlRuntime(action);
      await refreshBootstrap();
      pushToast(`런타임 ${action} 명령을 실행했습니다.`, 'ok');
    } catch (err) {
      onError(err instanceof Error ? err.message : `런타임 ${action} 실패`);
    } finally {
      setHostBusy(false);
    }
  };

  const handleSaveHostConfig = async () => {
    setHostBusy(true);
    onError(null);
    try {
      await updateRuntimeConfig({
        domain: domain.trim(),
        publicPort: Number(publicPort),
        authMode,
        tradingMcpEnabled,
        balancePrivacyMasked: true,
      });
      await refreshBootstrap();
      pushToast('런타임 구성을 저장했습니다. 네트워크/인증 변경 시 자동 재시작됩니다.', 'ok');
    } catch (err) {
      onError(err instanceof Error ? err.message : '런타임 구성 저장 실패');
    } finally {
      setHostBusy(false);
    }
  };

  const handleCopyOwnerCode = async () => {
    try {
      const res = await copyOAuthOwnerCode();
      pushToast(
        res.copied ? 'OAuth 오너 승인 코드를 클립보드에 복사했습니다.' : '복사할 코드가 없습니다.',
        res.copied ? 'ok' : 'warn',
      );
    } catch (err) {
      onError(err instanceof Error ? err.message : 'OAuth 코드 복사 실패');
    }
  };

  const handleReadLogs = async () => {
    setHostBusy(true);
    onError(null);
    try {
      const res = await readRuntimeLogs(65536);
      setLogsText(res.content);
      setLogPath(res.logPath);
    } catch (err) {
      onError(err instanceof Error ? err.message : '런타임 로그 조회 실패');
    } finally {
      setHostBusy(false);
    }
  };

  const tunnelStatus: { tone: 'ok' | 'muted'; label: string } = !inTauri
    ? { tone: 'muted', label: '루프백 진단 모드' }
    : runtimeStatus?.externalTunnelDetected
      ? { tone: 'ok', label: '터널 연결됨 (외부 데몬)' }
      : runtimeStatus?.tunnelRunning
        ? { tone: 'ok', label: '터널 실행 중' }
        : { tone: 'muted', label: '터널 미감지' };

  const desktopPort =
    typeof runtimeStatus?.desktopPort === 'number' && runtimeStatus.desktopPort > 0
      ? runtimeStatus.desktopPort
      : null;
  const controlChannelLabel = desktopPort
    ? `Desktop 루프백 127.0.0.1:${desktopPort}`
    : client?.getBaseUrl() || null;

  return (
    <section
      id="sys-host"
      aria-label="서버 · 터널"
      className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3"
    >
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2 font-semibold text-section">
          <Server className="w-4 h-4 text-[var(--primary)]" />
          <span>로컬 MCP 서버 · Tauri 호스트 · 터널</span>
        </div>
        <span title={inTauri ? (runtimeStatus?.state ?? undefined) : 'STANDALONE BROWSER'}>
          <StatusBadge
            tone={runtimeStatus?.state?.toLowerCase() === 'running' ? 'ok' : 'muted'}
            mono={false}
          >
            {inTauri ? runtimeStateLabel(runtimeStatus?.state) : '브라우저 단독 진단'}
          </StatusBadge>
        </span>
      </div>

      <div
        data-testid="system-connectivity-strip"
        className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] divide-y divide-[var(--border)] text-caption"
      >
        <div className="pb-2 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
            <Globe className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
            <span>Cloudflare 터널</span>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-1.5 min-w-0">
            <StatusBadge tone={tunnelStatus.tone} mono={false}>
              {tunnelStatus.label}
            </StatusBadge>
            {inTauri && runtimeStatus?.publicUrl ? (
              <span
                className="num text-caption text-[var(--muted-foreground)] truncate max-w-[240px]"
                title={runtimeStatus.publicUrl}
              >
                {runtimeStatus.publicUrl}
              </span>
            ) : null}
          </div>
        </div>

        <UpbitConnection hostBusy={hostBusy} setHostBusy={setHostBusy} />

        <div className="py-2 flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 text-[var(--muted-foreground)] font-medium">
            <Radio className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
            <span>전용 제어 채널</span>
          </div>
          {controlChannelLabel ? (
            <span className="num text-caption text-[var(--foreground)] break-all text-right">
              {controlChannelLabel}
            </span>
          ) : (
            <StatusBadge tone="muted" mono={false}>
              미연결
            </StatusBadge>
          )}
        </div>

        <DataRootControl hostBusy={hostBusy} setHostBusy={setHostBusy} />
      </div>

      {!inTauri ? (
        <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
          <div className="font-semibold text-[var(--warning)]">
            Tauri 데스크톱 호스트 외부에서 실행 중 (Standalone 진단 연결)
          </div>
          <div className="grid grid-cols-1 gap-2">
            <input
              type="text"
              value={standaloneUrl}
              onChange={(e) => setStandaloneUrl(e.target.value)}
              placeholder="http://127.0.0.1:8130"
              className="control-field h-8 px-2.5 num"
            />
            <input
              type="password"
              value={standaloneToken}
              onChange={(e) => setStandaloneToken(e.target.value)}
              placeholder="SERVICE_DESKTOP_ACCESS_TOKEN (64-hex)"
              className="control-field h-8 px-2.5 num"
            />
          </div>
          <div className="flex gap-2">
            <button
              type="button"
              onClick={() => connectStandalone(standaloneUrl, standaloneToken)}
              className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold"
            >
              로컬 루프백 연결
            </button>
            {client ? (
              <button
                type="button"
                onClick={disconnectStandalone}
                className="h-7 px-3 rounded border border-[var(--border)] bg-[var(--card)]"
              >
                연결 해제
              </button>
            ) : null}
          </div>
        </div>
      ) : (
        <>
          <div className="grid grid-cols-2 gap-2.5">
            <div>
              <label className="block text-[var(--muted-foreground)] mb-1">공개 도메인</label>
              <input
                type="text"
                value={domain}
                onChange={(e) => setDomain(e.target.value)}
                className="control-field w-full h-8 px-2 num"
              />
            </div>
            <div>
              <label className="block text-[var(--muted-foreground)] mb-1">공개 리스너 포트</label>
              <input
                type="number"
                min={1}
                max={65535}
                value={publicPort}
                onChange={(e) => setPublicPort(Number(e.target.value))}
                className="control-field w-full h-8 px-2 num"
              />
            </div>
            <div>
              <label className="block text-[var(--muted-foreground)] mb-1">인증 모드</label>
              <select
                value={authMode}
                onChange={(e) => setAuthMode(e.target.value)}
                className="control-field w-full h-8 px-2 num"
              >
                <option value="oauth">OAuth 2.1 + S256 PKCE</option>
                <option value="none">Local None (루프백 전용)</option>
              </select>
            </div>
            <div className="flex items-end pb-1">
              <label className="inline-flex items-center gap-1.5 cursor-pointer">
                <input
                  type="checkbox"
                  checked={tradingMcpEnabled}
                  onChange={(e) => setTradingMcpEnabled(e.target.checked)}
                  className="accent-[var(--primary)]"
                />
                <span>Trading MCP 노출 (스위치는 항상 OFF 기동)</span>
              </label>
            </div>
          </div>

          <div className="flex flex-wrap gap-1.5 pt-1">
            <button
              type="button"
              disabled={hostBusy}
              onClick={() => void handleSaveHostConfig()}
              className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium"
            >
              설정 저장
            </button>
            <button
              type="button"
              disabled={hostBusy}
              onClick={() => void handleHostControl('start')}
              className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] inline-flex items-center gap-1"
            >
              <Play className="w-3 h-3" /> 시작
            </button>
            <button
              type="button"
              disabled={hostBusy}
              onClick={() => void handleHostControl('restart')}
              className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] inline-flex items-center gap-1"
            >
              <RotateCw className="w-3 h-3" /> 재시작
            </button>
            <button
              type="button"
              disabled={hostBusy}
              onClick={() => void handleHostControl('stop')}
              className="h-7 px-2.5 rounded badge-err inline-flex items-center gap-1"
            >
              <Square className="w-3 h-3" /> 중지
            </button>
            <button
              type="button"
              onClick={() => void handleCopyOwnerCode()}
              className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] inline-flex items-center gap-1"
            >
              <Copy className="w-3 h-3" /> OAuth 코드 복사
            </button>
            <button
              type="button"
              disabled={hostBusy}
              onClick={() => void handleReadLogs()}
              className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)]"
            >
              로그 불러오기
            </button>
          </div>

          {logsText ? (
            <div className="space-y-1">
              <div className="num text-caption text-[var(--muted-foreground)]">{logPath}</div>
              <pre className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] num text-caption max-h-48 overflow-auto scroll-thin whitespace-pre-wrap">
                {logsText}
              </pre>
            </div>
          ) : null}
        </>
      )}
    </section>
  );
});
