import type React from 'react';
import { formatClock } from '@/lib/decimal';
import { formatAge, useNow } from './RelativeTime';
import { StatusGlyph } from './StatusGlyph';

export type QueryStateStatus = 'loading' | 'error' | 'empty' | 'ready';

/** Cause of a failed read, when the projection or transport says. Unknown stays unnamed. */
export type QueryErrorKind = 'transport' | 'auth' | 'schema' | 'server';

const ERROR_KIND_LABEL: Record<QueryErrorKind, string> = {
  transport: '연결 실패',
  auth: '인증 실패',
  schema: '응답 형식 불일치',
  server: '서버 오류',
};

/**
 * The only way a read becomes "loading", "failed" or "empty". An error is never presented as
 * an empty list, and a refresh that fails keeps the last known data visible with its age.
 */
export function deriveQueryStatus(input: {
  isPending: boolean;
  isError: boolean;
  hasData: boolean;
  isEmpty: boolean;
}): QueryStateStatus {
  if (input.isError) return 'error';
  if (input.isPending && !input.hasData) return 'loading';
  if (input.hasData && input.isEmpty) return 'empty';
  return 'ready';
}

export interface QueryEmptyCopy {
  /** What this area is. */
  title: string;
  /** Why it is empty and what to do next. */
  description: string;
  action?: React.ReactNode;
}

function errorText(error: unknown): string | null {
  if (error === null || error === undefined) return null;
  if (error instanceof Error) return error.message || error.name;
  return String(error);
}

function SkeletonRows({ rows }: { rows: number }) {
  return (
    <div aria-hidden="true" className="space-y-2 p-3">
      {Array.from({ length: rows }, (_, index) => (
        <div key={index} className="flex items-center gap-3 h-6">
          <div className="h-3 w-1/5 rounded-sm bg-[var(--elevated)]" />
          <div className="h-3 flex-1 rounded-sm bg-[var(--elevated)]" />
          <div className="h-3 w-12 rounded-sm bg-[var(--elevated)]" />
        </div>
      ))}
    </div>
  );
}

function RetryButton({ onRetry, label }: { onRetry: () => void; label: string }) {
  return (
    <button
      type="button"
      onClick={onRetry}
      className="shrink-0 h-7 px-2.5 rounded border border-[var(--border-control)] bg-[var(--card)] text-body hover:border-[var(--primary)]"
    >
      {label}
    </button>
  );
}

/** Attention strip: tint surface, 3px left bar, shape and label. Not a fault. */
function StaleStrip({
  subject,
  lastKnownAtMs,
  error,
  errorKind,
  nextRetryAtMs,
  onRetry,
}: {
  subject: string;
  lastKnownAtMs?: number | null;
  error: unknown;
  errorKind?: QueryErrorKind;
  nextRetryAtMs?: number | null;
  onRetry?: () => void;
}) {
  const now = useNow();
  const age =
    lastKnownAtMs !== null && lastKnownAtMs !== undefined && Number.isFinite(lastKnownAtMs)
      ? formatAge(Math.max(0, Math.floor((now - lastKnownAtMs) / 1000)))
      : null;
  const raw = errorText(error);
  return (
    <div
      role="status"
      data-testid="query-stale-strip"
      className="flex items-center gap-3 px-3 py-2 bg-[var(--warn-tint)] text-body text-[var(--foreground)] shadow-[inset_3px_0_0_0_var(--warn)]"
    >
      <StatusGlyph
        kind="stale"
        label={age ? `지연 · ${subject} 마지막 값 ${age}` : `지연 · ${subject} 마지막 값`}
        className="font-semibold"
      />
      <span className="min-w-0 flex-1 truncate text-[var(--muted-foreground)]" title={raw ?? undefined}>
        {errorKind ? `${ERROR_KIND_LABEL[errorKind]} · ` : ''}
        새로 불러오지 못해 이전 값을 보여 드립니다
        {nextRetryAtMs ? ` · 다음 자동 재시도 ${formatClock(new Date(nextRetryAtMs).toISOString())}` : ''}
      </span>
      {onRetry ? <RetryButton onRetry={onRetry} label="재조회" /> : null}
    </div>
  );
}

export function QueryState({
  status,
  subject,
  hasData = false,
  error,
  errorKind,
  lastKnownAtMs,
  nextRetryAtMs,
  onRetry,
  empty,
  skeletonRows = 4,
  children,
}: {
  status: QueryStateStatus;
  /** Name of the area, used in every label: "전략 목록", "OAuth 클라이언트". */
  subject: string;
  /** Data from an earlier read is still held. With `error` it is shown, not hidden. */
  hasData?: boolean;
  error?: unknown;
  errorKind?: QueryErrorKind;
  lastKnownAtMs?: number | null;
  nextRetryAtMs?: number | null;
  onRetry?: () => void;
  empty?: QueryEmptyCopy;
  skeletonRows?: number;
  /** The populated view. Rendered for `ready` and for a failed refresh that has data. */
  children?: React.ReactNode;
}) {
  if (status === 'loading') {
    return (
      <div
        role="status"
        aria-busy="true"
        aria-label={`${subject} 조회 중`}
        className="rounded-md border border-[var(--border)] bg-[var(--card)]"
      >
        <div className="px-3 pt-2.5">
          <StatusGlyph kind="progress" label={`${subject} 조회 중`} className="text-caption text-[var(--muted-foreground)]" />
        </div>
        <SkeletonRows rows={skeletonRows} />
      </div>
    );
  }

  if (status === 'error') {
    if (hasData) {
      return (
        <div className="space-y-2">
          <StaleStrip
            subject={subject}
            lastKnownAtMs={lastKnownAtMs}
            error={error}
            errorKind={errorKind}
            nextRetryAtMs={nextRetryAtMs}
            onRetry={onRetry}
          />
          {children}
        </div>
      );
    }
    const raw = errorText(error);
    return (
      <div
        role="alert"
        data-testid="query-error"
        className="rounded-md border border-[var(--error)] bg-[var(--err-tint)] p-3 space-y-2 shadow-[inset_3px_0_0_0_var(--error)]"
      >
        <div className="flex flex-wrap items-start justify-between gap-2">
          <StatusGlyph
            kind="error"
            label={`${subject} · 불러오지 못했습니다${errorKind ? ` · ${ERROR_KIND_LABEL[errorKind]}` : ''}`}
            className="text-section font-semibold text-[var(--foreground)] items-start [&>span:last-child]:overflow-visible [&>span:last-child]:whitespace-normal"
          />
          {onRetry ? <RetryButton onRetry={onRetry} label="재조회" /> : null}
        </div>
        <p className="text-body text-[var(--muted-foreground)]">
          서버에서 {subject} 값을 읽지 못했습니다. 비어 있다는 뜻이 아닙니다. 잠시 뒤 다시 조회해 보시고, 계속 실패하면 서버 연결을 확인해 주십시오.
          {nextRetryAtMs ? ` 다음 자동 재시도 ${formatClock(new Date(nextRetryAtMs).toISOString())}.` : ''}
        </p>
        {raw ? (
          <details className="text-caption text-[var(--meta)]">
            <summary className="cursor-pointer select-none">서버 원본 메시지</summary>
            <code className="mt-1 block num whitespace-pre-wrap [overflow-wrap:anywhere] select-text" title="원문 오류">
              {raw}
            </code>
          </details>
        ) : null}
      </div>
    );
  }

  if (status === 'empty') {
    const copy = empty ?? { title: `${subject} 없음`, description: '표시할 항목이 아직 없습니다.' };
    return (
      <div className="rounded-md border border-[var(--border)] bg-[var(--card)] px-4 py-6 text-center space-y-1">
        <div className="text-section font-semibold text-[var(--foreground)]">{copy.title}</div>
        <p className="text-body text-[var(--muted-foreground)] max-w-md mx-auto">{copy.description}</p>
        {copy.action ? <div className="pt-2">{copy.action}</div> : null}
      </div>
    );
  }

  return <>{children}</>;
}
