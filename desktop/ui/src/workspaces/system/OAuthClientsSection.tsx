import { memo, useLayoutEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { KeyRound, RefreshCw } from 'lucide-react';
import { useWorkbench } from '@/state/workbench';
import { retryStartupRead } from '@/state/startupRead';
import { StatusBadge } from '@/components/ui/Primitives';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';

type OAuthConfirm =
  | { kind: 'revoke-all' }
  | { kind: 'revoke-client'; clientId: string; label: string; pinned: boolean };

interface OAuthClientsSectionProps {
  dataRoot: string | null | undefined;
  onError: (message: string | null) => void;
}

export const OAuthClientsSection = memo(function OAuthClientsSection({
  dataRoot,
  onError,
}: OAuthClientsSectionProps) {
  const { client, inspectEvidence, pushToast } = useWorkbench();
  const queryClient = useQueryClient();

  const [oauthBusy, setOauthBusy] = useState(false);
  const [confirm, setConfirm] = useState<OAuthConfirm | null>(null);

  const activeScope = useRef({ client, dataRoot });
  const stillCurrent = () =>
    client !== null &&
    activeScope.current.client === client &&
    activeScope.current.dataRoot === dataRoot;

  useLayoutEffect(() => {
    activeScope.current = { client, dataRoot };
    setConfirm(null);
    setOauthBusy(false);
    return () => {
      activeScope.current = { client: null, dataRoot: null };
    };
  }, [client, dataRoot]);

  const oauthGrantsQuery = useQuery({
    queryKey: ['oauth-grants', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      return client.fetchOAuthGrants(signal);
    },
    enabled: Boolean(client),
    retry: retryStartupRead,
    retryDelay: 400,
  });

  const handleRevokeOAuth = async (clientId?: string, purgeClients = true) => {
    if (!client) return;
    setOauthBusy(true);
    onError(null);
    try {
      const res = await client.revokeOAuthGrants(clientId, purgeClients);
      if (!stillCurrent()) return;
      await queryClient.invalidateQueries({ queryKey: ['oauth-grants'] });
      if (!stillCurrent()) return;
      await oauthGrantsQuery.refetch();
      if (!stillCurrent()) return;
      inspectEvidence({
        kind: 'OAUTH REVOKE',
        title: clientId
          ? `클라이언트 ${purgeClients ? '삭제 및 ' : ''}회수: ${clientId}`
          : purgeClients
            ? '전체 OAuth 클라이언트 목록 비우기 및 토큰 회수'
            : '전체 OAuth 토큰 회수 (클라이언트 유지)',
        rawJson: res,
      });
      const revokedTokens =
        (res.revoked_access_tokens ?? 0) +
        (res.revoked_refresh_tokens ?? 0) +
        (res.revoked_persisted_refresh_grants ?? 0);
      const removedClients = res.removed_clients ?? 0;
      pushToast(
        clientId
          ? `클라이언트 ${removedClients > 0 ? '목록 삭제 완료' : '토큰 회수 완료'} (토큰 ${revokedTokens}개 폐기)`
          : purgeClients
            ? `OAuth 전체 정리 완료 — 클라이언트 ${removedClients}개 삭제 · 토큰 ${revokedTokens}개 폐기`
            : `모든 OAuth 토큰(${revokedTokens}개)을 즉시 회수했습니다.`,
        'ok',
      );
    } catch (err) {
      if (stillCurrent()) onError(err instanceof Error ? err.message : 'OAuth 회수 실패');
    } finally {
      if (stillCurrent()) setOauthBusy(false);
    }
  };

  const oauthClients = oauthGrantsQuery.data?.clients ?? [];
  const oauthStatus = deriveQueryStatus({
    isPending: oauthGrantsQuery.isPending && Boolean(client),
    isError: oauthGrantsQuery.isError,
    hasData: oauthGrantsQuery.data !== undefined,
    isEmpty: oauthClients.length === 0,
  });

  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending || !stillCurrent()) return;
    if (pending.kind === 'revoke-all') {
      await handleRevokeOAuth(undefined, true);
    } else {
      await handleRevokeOAuth(pending.clientId, true);
    }
    if (stillCurrent()) setConfirm(null);
  };

  const confirmCopy =
    confirm === null
      ? null
      : confirm.kind === 'revoke-all'
        ? {
            title: '모든 OAuth 토큰 회수와 클라이언트 목록 비우기',
            description:
              '발급된 모든 토큰을 폐기하고 동적 등록된 클라이언트(Codex, Probe 등)를 메모리와 SQLite에서 삭제합니다. 연결된 AI 에이전트는 다시 인증해야 합니다.',
            count: oauthGrantsQuery.data ? oauthClients.length : null,
            countUnit: '개 클라이언트',
            confirmLabel: '전체 회수 · 목록 비우기',
          }
        : {
            title: confirm.pinned ? '클라이언트 토큰 회수' : '클라이언트 회수와 삭제',
            description: confirm.label,
            count: 1,
            countUnit: '개 클라이언트',
            confirmLabel: confirm.pinned ? '토큰 회수' : '클라이언트 회수 · 삭제',
          };

  return (
    <section
      id="sys-oauth"
      aria-label="AI 연결 (MCP · OAuth)"
      className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-3"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 font-semibold text-section">
          <KeyRound className="w-4 h-4 text-[var(--primary)]" />
          <span>AI 연결 (MCP · OAuth) · 회수와 목록 정리</span>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={!client || oauthBusy}
            onClick={() => {
              void oauthGrantsQuery.refetch();
              pushToast('OAuth 클라이언트 목록을 새로고침했습니다.', 'info');
            }}
            className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)]"
            title="새로고침"
          >
            <RefreshCw className="w-3 h-3" />
          </button>
          <button
            type="button"
            disabled={!client || oauthBusy}
            onClick={() => void handleRevokeOAuth(undefined, false)}
            className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] disabled:opacity-40"
            title="등록된 클라이언트는 유지하고 발급된 토큰만 폐기합니다"
          >
            토큰만 끊기
          </button>
          <button
            type="button"
            disabled={!client || oauthBusy}
            onClick={() => setConfirm({ kind: 'revoke-all' })}
            className="h-6 px-2.5 rounded badge-err font-semibold disabled:opacity-40"
            title="모든 토큰을 폐기하고 동적 등록된(비고정) 클라이언트를 SQLite/메모리에서 완전히 삭제합니다"
          >
            {oauthBusy ? '정리 중…' : '전체 회수 · 목록 비우기'}
          </button>
        </div>
      </div>

      <p className="text-caption text-[var(--muted-foreground)] leading-relaxed">
        &ldquo;전체 회수 · 목록 비우기&rdquo;를 누르면 발급된 토큰을 폐기하고 동적 등록된 클라이언트(Codex, Probe 등)를 메모리와 SQLite에서 완전히 삭제합니다.
      </p>

      {oauthStatus === 'error' && oauthGrantsQuery.data ? (
        <QueryState
          status="error"
          hasData
          subject="OAuth 클라이언트 목록"
          error={oauthGrantsQuery.error}
          lastKnownAtMs={oauthGrantsQuery.dataUpdatedAt || null}
          onRetry={() => void oauthGrantsQuery.refetch()}
        />
      ) : null}

      <div className="rounded border border-[var(--border)] overflow-hidden max-h-96 overflow-y-auto scroll-thin">
        <table className="w-full text-left border-collapse">
          <thead className="bg-[var(--content)] border-b border-[var(--border)] text-[var(--muted-foreground)] sticky top-0">
            <tr>
              <th className="px-2.5 py-1.5 font-medium">클라이언트</th>
              <th className="px-2.5 py-1.5 font-medium">권한 (Scope)</th>
              <th className="px-2.5 py-1.5 text-right font-medium">회수 · 삭제</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-[var(--border)] num">
            {!client ? (
              <tr>
                <td colSpan={3} className="px-3 py-4 text-center font-sans text-[var(--muted-foreground)]">
                  Desktop 연결 필요
                </td>
              </tr>
            ) : oauthStatus === 'loading' || (oauthStatus === 'error' && !oauthGrantsQuery.data) ? (
              <tr>
                <td colSpan={3} className="p-2 font-sans">
                  <QueryState
                    status={oauthStatus}
                    subject="OAuth 클라이언트 목록"
                    error={oauthGrantsQuery.error}
                    onRetry={() => void oauthGrantsQuery.refetch()}
                    skeletonRows={2}
                  />
                </td>
              </tr>
            ) : oauthClients.length === 0 ? (
              <tr>
                <td colSpan={3} className="px-3 py-4 text-center font-sans text-[var(--muted-foreground)]">
                  등록된 OAuth 클라이언트가 없습니다.
                </td>
              </tr>
            ) : (
              oauthClients.map((c) => {
                const scopeStr =
                  c.active_scopes && c.active_scopes.length > 0
                    ? c.active_scopes.join(' ')
                    : c.scope || (c.scopes && c.scopes.length > 0 ? c.scopes.join(' ') : '토큰 없음');
                const hasControl = scopeStr.includes('trading:control');
                return (
                  <tr key={c.client_id}>
                    <td className="px-2.5 py-1.5 min-w-0">
                      <div className="flex items-center gap-1.5">
                        <span className="font-semibold text-[var(--foreground)] break-all">
                          {c.client_name ?? c.client_id}
                        </span>
                        {c.pinned ? <StatusBadge tone="muted">고정</StatusBadge> : null}
                      </div>
                      <div className="text-caption text-[var(--muted-foreground)] break-words">
                        {c.client_id} · access {c.active_access_tokens ?? 0} · refresh{' '}
                        {c.active_refresh_tokens ?? 0}
                      </div>
                    </td>
                    <td className="px-2.5 py-1.5">
                      <StatusBadge
                        tone={hasControl ? 'err' : scopeStr === '토큰 없음' ? 'muted' : 'info'}
                      >
                        {scopeStr}
                      </StatusBadge>
                    </td>
                    <td className="px-2.5 py-1.5 text-right font-sans shrink-0">
                      <button
                        type="button"
                        disabled={oauthBusy}
                        onClick={() =>
                          setConfirm({
                            kind: 'revoke-client',
                            clientId: c.client_id,
                            label: c.client_name ?? c.client_id,
                            pinned: Boolean(c.pinned),
                          })
                        }
                        className="px-2 py-0.5 rounded badge-err whitespace-nowrap disabled:opacity-40"
                      >
                        {c.pinned ? '토큰 회수' : '회수 · 삭제'}
                      </button>
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>

      {confirmCopy ? (
        <ConfirmDialog
          open
          title={confirmCopy.title}
          description={confirmCopy.description}
          count={confirmCopy.count}
          countUnit={confirmCopy.countUnit}
          confirmLabel={confirmCopy.confirmLabel}
          busy={oauthBusy}
          onConfirm={() => void runConfirmed()}
          onClose={() => setConfirm(null)}
        />
      ) : null}
    </section>
  );
});
