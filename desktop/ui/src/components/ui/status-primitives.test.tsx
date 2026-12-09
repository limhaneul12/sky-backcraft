import { fireEvent, render, screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConfirmDialog } from './ConfirmDialog';
import { EvidenceLine } from './EvidenceLine';
import { deriveQueryStatus, QueryState } from './QueryState';
import { StatusBadge } from './StatusBadge';
import { StatusGlyph } from './StatusGlyph';

const EMPTY = { title: '등록된 전략이 없습니다', description: 'AI가 전략을 등록하면 이곳에 표시됩니다.' };

describe('deriveQueryStatus', () => {
  it('treats a failed read as an error before anything else', () => {
    expect(deriveQueryStatus({ isPending: false, isError: true, hasData: false, isEmpty: true })).toBe('error');
    expect(deriveQueryStatus({ isPending: false, isError: true, hasData: true, isEmpty: false })).toBe('error');
  });

  it('is loading only while no data is held, and empty only for data that is empty', () => {
    expect(deriveQueryStatus({ isPending: true, isError: false, hasData: false, isEmpty: true })).toBe('loading');
    expect(deriveQueryStatus({ isPending: true, isError: false, hasData: true, isEmpty: false })).toBe('ready');
    expect(deriveQueryStatus({ isPending: false, isError: false, hasData: true, isEmpty: true })).toBe('empty');
    expect(deriveQueryStatus({ isPending: false, isError: false, hasData: true, isEmpty: false })).toBe('ready');
  });
});

describe('QueryState', () => {
  afterEach(() => vi.useRealTimers());

  it('shows a loading label and skeleton, never the empty copy', () => {
    render(
      <QueryState status="loading" subject="전략 목록" empty={EMPTY}>
        <div>본문</div>
      </QueryState>,
    );
    expect(screen.getByRole('status', { name: '전략 목록 조회 중' })).toHaveAttribute('aria-busy', 'true');
    expect(screen.queryByText(EMPTY.title)).not.toBeInTheDocument();
    expect(screen.queryByText('본문')).not.toBeInTheDocument();
  });

  it('renders an error as an error, never as the empty copy, and retries on demand', () => {
    const onRetry = vi.fn();
    render(
      <QueryState status="error" subject="전략 목록" error={new Error('sqlite busy')} errorKind="server" onRetry={onRetry} empty={EMPTY}>
        <div>본문</div>
      </QueryState>,
    );
    const alert = screen.getByRole('alert');
    expect(within(alert).getByText(/불러오지 못했습니다/)).toBeInTheDocument();
    expect(within(alert).getByText(/서버 오류/)).toBeInTheDocument();
    expect(within(alert).getByText('sqlite busy')).toBeInTheDocument();
    expect(screen.queryByText(EMPTY.title)).not.toBeInTheDocument();
    expect(screen.queryByText('본문')).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '재조회' }));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });

  it('keeps cached data visible beside a strip with its age when a refresh fails', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-09T15:10:00Z'));
    render(
      <QueryState
        status="error"
        hasData
        subject="전략 목록"
        error="timeout"
        lastKnownAtMs={Date.parse('2026-12-09T15:07:00Z')}
        nextRetryAtMs={Date.parse('2026-12-09T15:10:30Z')}
        onRetry={() => {}}
        empty={EMPTY}
      >
        <div>이전 값 본문</div>
      </QueryState>,
    );
    expect(screen.getByText('이전 값 본문')).toBeInTheDocument();
    const strip = screen.getByTestId('query-stale-strip');
    expect(within(strip).getByText(/마지막 값 3분 전/)).toBeInTheDocument();
    expect(within(strip).getByText(/다음 자동 재시도 12-10 00:10:30/)).toBeInTheDocument();
    expect(screen.queryByText(EMPTY.title)).not.toBeInTheDocument();
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('shows the empty copy only for a confirmed empty read and children when ready', () => {
    const { rerender } = render(
      <QueryState status="empty" subject="전략 목록" empty={EMPTY}>
        <div>본문</div>
      </QueryState>,
    );
    expect(screen.getByText(EMPTY.title)).toBeInTheDocument();
    expect(screen.getByText(EMPTY.description)).toBeInTheDocument();
    rerender(
      <QueryState status="ready" subject="전략 목록" empty={EMPTY}>
        <div>본문</div>
      </QueryState>,
    );
    expect(screen.getByText('본문')).toBeInTheDocument();
    expect(screen.queryByText(EMPTY.title)).not.toBeInTheDocument();
  });
});

describe('ConfirmDialog', () => {
  function renderDialog(props: Partial<React.ComponentProps<typeof ConfirmDialog>> = {}) {
    const onConfirm = vi.fn();
    const onClose = vi.fn();
    render(
      <ConfirmDialog
        open
        title="모의 세션 3건 삭제"
        count={3}
        confirmLabel="세션 3건 삭제"
        onConfirm={onConfirm}
        onClose={onClose}
        {...props}
      />,
    );
    return { onConfirm, onClose };
  }

  it('starts on cancel, names the outcome and says it cannot be undone', () => {
    renderDialog();
    expect(screen.getByRole('button', { name: '취소' })).toHaveFocus();
    expect(screen.getByRole('button', { name: '세션 3건 삭제' })).toBeInTheDocument();
    expect(screen.getByText('3건')).toBeInTheDocument();
    expect(screen.getByText('되돌릴 수 없습니다.')).toBeInTheDocument();
  });

  it('confirms only through the outcome button and cancels on Escape', () => {
    const { onConfirm, onClose } = renderDialog();
    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: '세션 3건 삭제' }));
    expect(onConfirm).toHaveBeenCalledTimes(1);
  });

  it('shows an unknown count as unknown, not as zero', () => {
    renderDialog({ count: null });
    expect(screen.getByText(/개수를 확인하지 못했습니다/)).toBeInTheDocument();
    expect(screen.queryByText('0건')).not.toBeInTheDocument();
  });
});

describe('EvidenceLine', () => {
  it('prints the observed and received clocks in KST with UTC on hover', () => {
    render(
      <EvidenceLine
        fields={[{ label: '세션', value: 'live-0001', mono: true }]}
        observedAt="2026-12-09T14:59:25Z"
        receivedAt="2026-12-09T14:59:26Z"
      />,
    );
    const line = screen.getByTestId('evidence-line');
    expect(within(line).getByText('12-09 23:59:25')).toBeInTheDocument();
    expect(within(line).getByText('12-09 23:59:26')).toBeInTheDocument();
    expect(within(line).getByTitle('2026-12-09 14:59:25 UTC')).toBeInTheDocument();
    expect(within(line).getByText('live-0001')).toBeInTheDocument();
  });

  it('renders a declared clock with no value as "기록 없음", and omits one nobody declared', () => {
    render(
      <EvidenceLine
        observedAt={null}
        fields={[
          { label: '세션', value: null },
          { label: '마지막 확정 봉', at: null },
        ]}
      />,
    );
    const line = screen.getByTestId('evidence-line');
    // An id field with no value says so; a declared clock with no value says "기록 없음".
    expect(line).toHaveTextContent('세션 —');
    expect(line).toHaveTextContent('마지막 확정 봉 기록 없음');
    expect(line).toHaveTextContent('관측 기록 없음');
    // The received clock was never declared on this screen, so it is not invented.
    expect(line).not.toHaveTextContent('수신');
  });

  it('appends the age of a clock when asked, and keeps field order', () => {
    const at = new Date(Date.now() - 90_000).toISOString();
    render(
      <EvidenceLine
        fields={[
          { label: '세션', value: 's1' },
          { label: '마지막 확정 봉', at, age: true },
          { label: '잔고 관측', at: null },
        ]}
        receivedAt={at}
      />,
    );
    const line = screen.getByTestId('evidence-line');
    expect(line.textContent).toMatch(/^세션 s1 ?· ?마지막 확정 봉 \d\d-\d\d \d\d:\d\d:\d\d \(1분 전\) ?· ?잔고 관측 기록 없음 ?· ?수신 /);
  });

  it('marks a last-known value as stale with a shape and a label', () => {
    render(<EvidenceLine stale observedAt="2026-12-09T14:59:25Z" />);
    expect(screen.getByText('마지막 값')).toBeInTheDocument();
    expect(screen.getByText('◌')).toHaveAttribute('aria-hidden', 'true');
  });
});

describe('StatusBadge and StatusGlyph', () => {
  it('keeps the tone class on the badge element and decorates with an aria-hidden shape', () => {
    render(<StatusBadge tone="unknown" glyph="unknown">미확인</StatusBadge>);
    const badge = screen.getByText('미확인');
    expect(badge).toHaveClass('badge-unknown');
    expect(within(badge).getByText('?')).toHaveAttribute('aria-hidden', 'true');
  });

  it('gives a blocked admission, a stale value and work in progress their own shapes', () => {
    render(
      <>
        <StatusGlyph kind="blocked" label="신규 진입 차단" />
        <StatusGlyph kind="stale" label="지연" />
        <StatusGlyph kind="progress" label="진행 중" />
      </>,
    );
    expect(screen.getByText('⊘')).toBeInTheDocument();
    expect(screen.getByText('◌')).toBeInTheDocument();
    expect(screen.getByText('◔')).toBeInTheDocument();
  });
});
