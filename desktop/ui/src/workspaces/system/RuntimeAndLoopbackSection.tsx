import { memo, useEffect, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Copy, Play, Radio, RotateCw, Server, Square, Terminal, Users } from 'lucide-react';
import {
  controlRuntime,
  isTauriEnvironment,
  readRuntimeLogs,
  updateRuntimeConfig,
} from '@/lib/tauri';
import type { McpLaneKind } from '@/lib/contracts';
import { useWorkbench } from '@/state/workbench';
import { StatusBadge, type BadgeTone } from '@/components/ui/Primitives';
import { runtimeStateLabel } from './systemWorkspaceModel';

function formatAgentDisplayName(clientName: string): string {
  const lower = clientName.toLowerCase();
  if (lower.includes('claude')) return 'Claude';
  if (lower.includes('codex')) return 'Codex';
  if (lower.includes('antigravity') || lower.includes('gemini')) return 'Gemini · Antigravity';
  if (lower.includes('heterarchy')) return 'Heterarchy';
  if (lower === 'backcraft-cli') return 'Backcraft CLI';
  return clientName;
}

function laneBadgeSpec(lane: McpLaneKind): { tone: BadgeTone; label: string } {
  switch (lane) {
    case 'TRADING_CONTROL':
      return { tone: 'warn', label: '전략 제어 (control)' };
    case 'TRADING_READ':
      return { tone: 'ok', label: '읽기 전용 (read)' };
    case 'LOCAL_PUBLIC':
      return { tone: 'muted', label: '기본 루프백' };
    case 'CLI':
      return { tone: 'info', label: '연구 · CLI 브리지' };
  }
}

function formatRelativeUtc(iso: string | null | undefined): string {
  if (!iso) return '—';
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return iso;
  const diffSec = Math.max(0, Math.floor((Date.now() - ms) / 1000));
  if (diffSec < 10) return '방금 전';
  if (diffSec < 60) return `${diffSec}초 전`;
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}분 전`;
  const diffHr = Math.floor(diffMin / 60);
  return `${diffHr}시간 전`;
}

interface RuntimeAndLoopbackSectionProps {
  hostBusy: boolean;
  setHostBusy: (busy: boolean) => void;
  onError: (message: string | null) => void;
}

const STDIO_READ_CMD = 'backcraft mcp-stdio --role read';
const STDIO_CONTROL_CMD = 'backcraft mcp-stdio --role control';

export const RuntimeAndLoopbackSection = memo(function RuntimeAndLoopbackSection({
  hostBusy,
  setHostBusy,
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
  const savedPort = bootstrap?.publicPort ?? 8130;
  const savedTrading = bootstrap?.tradingMcpEnabled ?? false;
  const savedMaxModelEvents = bootstrap?.maxModelEvents ?? 100_000;
  const savedMaxRunEvents = bootstrap?.maxRunEvents ?? 400_000;
  const [publicPort, setPublicPort] = useState(savedPort);
  const [tradingMcpEnabled, setTradingMcpEnabled] = useState(savedTrading);
  const [maxModelEvents, setMaxModelEvents] = useState(savedMaxModelEvents);
  const [maxRunEvents, setMaxRunEvents] = useState(savedMaxRunEvents);
  const [logsText, setLogsText] = useState('');
  const [logPath, setLogPath] = useState('');

  // A Keychain or data-root status refresh must not discard edits to the loopback settings.
  useEffect(() => {
    setPublicPort(savedPort);
    setTradingMcpEnabled(savedTrading);
    setMaxModelEvents(savedMaxModelEvents);
    setMaxRunEvents(savedMaxRunEvents);
  }, [savedPort, savedTrading, savedMaxModelEvents, savedMaxRunEvents]);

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
    const nextPort = Number(publicPort);
    const nextMaxModelEvents = Number(maxModelEvents);
    const nextMaxRunEvents = Number(maxRunEvents);
    const restartFieldChanged =
      nextPort !== savedPort ||
      tradingMcpEnabled !== savedTrading ||
      nextMaxModelEvents !== savedMaxModelEvents ||
      nextMaxRunEvents !== savedMaxRunEvents;
    if (
      runtimeStatus?.state?.toLowerCase() === 'running' &&
      restartFieldChanged &&
      !window.confirm(
        '런타임 설정을 변경하면 로컬 서버가 즉시 재시작되어 실행 중인 백테스트 작업이 중단되고 실주문 전송(LIVE SEND)이 OFF로 초기화됩니다. 계속하시겠습니까?',
      )
    ) {
      return;
    }
    setHostBusy(true);
    onError(null);
    try {
      await updateRuntimeConfig({
        publicPort: nextPort,
        tradingMcpEnabled,
        balancePrivacyMasked: true,
        maxModelEvents: nextMaxModelEvents,
        maxRunEvents: nextMaxRunEvents,
      });
      await refreshBootstrap();
      pushToast('런타임 구성을 저장했습니다. 포트·MCP·한도 변경 시 자동 재시작됩니다.', 'ok');
    } catch (err) {
      onError(err instanceof Error ? err.message : '런타임 구성 저장 실패');
    } finally {
      setHostBusy(false);
    }
  };

  const handleCopyCommand = async (command: string, label: string) => {
    try {
      await navigator.clipboard.writeText(command);
      pushToast(`${label} 명령을 복사했습니다.`, 'ok');
    } catch {
      pushToast('클립보드에 복사하지 못했습니다.', 'warn');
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

  const mcpConnectionsQuery = useQuery({
    queryKey: ['desktop-mcp-connections', client?.getBaseUrl()],
    queryFn: async ({ signal }) => {
      if (!client) return null;
      try {
        return await client.fetchMcpConnections(signal);
      } catch {
        return null;
      }
    },
    enabled: Boolean(client),
    refetchInterval: 4_000,
    retry: false,
  });

  const mcpSnapshot = mcpConnectionsQuery.data ?? null;
  const connectedSessions = mcpSnapshot?.sessions ?? [];
  const cliActivity = mcpSnapshot?.cli_activity ?? null;

  const tradingActive = Boolean(savedTrading && runtimeStatus?.upbitCredentialsConfigured);
  const mcpStatus: { tone: 'ok' | 'muted'; label: string } = !inTauri
    ? { tone: 'muted', label: '루프백 진단 모드' }
    : tradingActive
      ? { tone: 'ok', label: '로컬 거래 MCP 활성 (.mcp-endpoint.json)' }
      : { tone: 'muted', label: '기본 루프백 (실시간 피드 상태 전용)' };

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
      aria-label="로컬 서버 · 에이전트 MCP"
      className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3"
    >
      <div className="flex items-center justify-between">
        <div className="flex items-center gap-2 font-semibold text-section">
          <Server className="w-4 h-4 text-[var(--primary)]" />
          <span>로컬 서버 · 에이전트 MCP</span>
        </div>
        <span>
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
            <Terminal className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
            <span>로컬 MCP 엔드포인트</span>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-1.5 min-w-0">
            <StatusBadge tone={mcpStatus.tone} mono={false}>
              {mcpStatus.label}
            </StatusBadge>
            {inTauri ? (
              <span className="num text-caption text-[var(--muted-foreground)]">
                http://127.0.0.1:{savedPort}/mcp
              </span>
            ) : null}
          </div>
        </div>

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
      </div>

      <div
        data-testid="mcp-connected-agents-panel"
        className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] space-y-2 text-caption"
      >
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 font-medium text-[var(--foreground)]">
            <Users className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
            <span>연결된 에이전트 현황</span>
          </div>
          <div className="flex items-center gap-1.5">
            <StatusBadge tone={connectedSessions.length > 0 ? 'ok' : 'muted'} mono={false}>
              {client ? `활성 ${connectedSessions.length}개` : '서버 미연결'}
            </StatusBadge>
            <button
              type="button"
              disabled={!client || mcpConnectionsQuery.isFetching}
              onClick={() => void mcpConnectionsQuery.refetch()}
              title="에이전트 연결 현황 새로고침"
              aria-label="에이전트 연결 현황 새로고침"
              className="h-6 px-1.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] disabled:opacity-50 inline-flex items-center"
            >
              <RotateCw className={`w-3 h-3 ${mcpConnectionsQuery.isFetching ? 'animate-spin' : ''}`} />
            </button>
          </div>
        </div>

        {connectedSessions.length > 0 ? (
          <div className="divide-y divide-[var(--border)] border-t border-[var(--border)]">
            {connectedSessions.map((sess) => {
              const badge = laneBadgeSpec(sess.lane);
              const displayName = formatAgentDisplayName(sess.client_name);
              const rawMeta =
                displayName !== sess.client_name
                  ? `${sess.client_name}${sess.client_version ? ` v${sess.client_version}` : ''}`
                  : sess.client_version
                    ? `v${sess.client_version}`
                    : null;
              return (
                <div
                  key={sess.session_tag}
                  className="py-1.5 flex flex-wrap items-center justify-between gap-x-3 gap-y-1"
                >
                  <div className="flex flex-wrap items-center gap-1.5 min-w-0">
                    <span className="font-semibold text-[var(--foreground)]">{displayName}</span>
                    {rawMeta ? (
                      <span className="num text-[var(--muted-foreground)] truncate max-w-[16rem]">
                        {rawMeta}
                      </span>
                    ) : null}
                    <span className="num text-[var(--muted-foreground)]">
                      {sess.session_tag.startsWith('pid-')
                        ? `PID ${sess.session_tag.slice(4)}`
                        : `#${sess.session_tag}`}
                    </span>
                    <StatusBadge tone={badge.tone} mono={false}>
                      {badge.label}
                    </StatusBadge>
                  </div>
                  <div className="flex flex-wrap items-center gap-2 text-[var(--muted-foreground)] num">
                    <span title={`마지막 메서드: ${sess.last_method}`}>
                      {sess.last_tool ? `도구 ${sess.last_tool}` : sess.last_method}
                    </span>
                    <span>{sess.tool_call_count}회</span>
                    <span title={`연결: ${sess.connected_at_utc} · 최근: ${sess.last_seen_at_utc}`}>
                      {formatRelativeUtc(sess.last_seen_at_utc)}
                    </span>
                  </div>
                </div>
              );
            })}
          </div>
        ) : (
          <div className="text-[var(--muted-foreground)] border-t border-[var(--border)] pt-1.5">
            {client
              ? '현재 활성 MCP 세션이 없습니다. Claude · Codex · Gemini가 첫 MCP 도구를 호출하면 실시간으로 표시됩니다.'
              : '로컬 서버에 연결되면 접속 중인 MCP 에이전트 목록이 표시됩니다.'}
          </div>
        )}

        {cliActivity ? (
          <div className="pt-1.5 border-t border-[var(--border)] flex flex-wrap items-center justify-between gap-2 text-[var(--muted-foreground)]">
            <div className="flex items-center gap-1.5">
              <Terminal className="w-3 h-3 shrink-0" />
              <span>CLI 레인 (연구 · 백테스트 · 모의투자)</span>
            </div>
            <div className="flex flex-wrap items-center gap-2 num">
              <span>누적 {cliActivity.total_tool_calls}회</span>
              {cliActivity.last_tool ? <span>최근 {cliActivity.last_tool}</span> : null}
              {cliActivity.last_seen_at_utc ? (
                <span title={cliActivity.last_seen_at_utc}>
                  {formatRelativeUtc(cliActivity.last_seen_at_utc)}
                </span>
              ) : null}
            </div>
          </div>
        ) : null}
      </div>

      {!inTauri ? (
        <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
          <div className="font-semibold text-[var(--warning)]">
            데스크톱 앱 밖에서 실행 중 (직접 연결 진단)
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
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <div>
              <label className="block text-[var(--muted-foreground)] mb-1">루프백 MCP 포트</label>
              <input
                type="number"
                min={1}
                max={65535}
                value={publicPort}
                onChange={(e) => setPublicPort(Number(e.target.value))}
                className="control-field w-full h-8 px-2 num"
              />
            </div>
            <div className="flex items-end pb-1">
              <label className="inline-flex items-center gap-1.5 cursor-pointer">
                <input
                  type="checkbox"
                  checked={tradingMcpEnabled}
                  onChange={(e) => setTradingMcpEnabled(e.target.checked)}
                  className="accent-[var(--primary)]"
                />
                <span>실계좌 로컬 MCP 활성화 (실주문 전송은 데스크톱 전용 ON)</span>
              </label>
            </div>
            <div>
              <label className="block text-[var(--muted-foreground)] mb-1">
                모델당 최대 이벤트 (100,000 ~ 1,000,000)
              </label>
              <input
                type="number"
                min={100000}
                max={1000000}
                step={50000}
                value={maxModelEvents}
                onChange={(e) => setMaxModelEvents(Number(e.target.value))}
                className="control-field w-full h-8 px-2 num"
              />
              <div className="text-caption text-[var(--muted-foreground)] mt-0.5 num">
                1분봉 기준 약 {(Number(maxModelEvents) / 18720).toFixed(1)}일
              </div>
            </div>
            <div>
              <label className="block text-[var(--muted-foreground)] mb-1">
                런당 최대 이벤트 (400,000 ~ 1,000,000, 모델 한도 이상)
              </label>
              <input
                type="number"
                min={400000}
                max={1000000}
                step={50000}
                value={maxRunEvents}
                onChange={(e) => setMaxRunEvents(Number(e.target.value))}
                className="control-field w-full h-8 px-2 num"
              />
              <div className="text-caption text-[var(--muted-foreground)] mt-0.5 num">
                기본값 400,000 · 다중 정책/스위트 합산 한도
              </div>
            </div>
          </div>

          <div className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] space-y-1.5 text-caption">
            <div className="text-[var(--muted-foreground)]">
              로컬 MCP 클라이언트 연결 (Codex · Gemini · Claude 등 · 토큰은 <code className="num">.mcp-endpoint.json</code>에서 자동 로드):
            </div>
            {[
              { label: '읽기 전용 역할', cmd: STDIO_READ_CMD },
              { label: '전략 제어 역할', cmd: STDIO_CONTROL_CMD },
            ].map(({ label, cmd }) => (
              <div key={cmd} className="flex items-center justify-between gap-2">
                <code className="num text-caption text-[var(--foreground)] truncate">{cmd}</code>
                <button
                  type="button"
                  onClick={() => void handleCopyCommand(cmd, label)}
                  title={`${label} 명령 복사`}
                  className="h-6 px-2 shrink-0 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] inline-flex items-center gap-1"
                >
                  <Copy className="w-3 h-3" /> {label}
                </button>
              </div>
            ))}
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
