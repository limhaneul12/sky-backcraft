import { useState } from 'react';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import { McpToolError } from '@/lib/api/mcpProtocol';
import type { AckOffer } from '@/lib/liveops/accountFlowAck';
import { AccountFlowAckEntry } from './AccountFlowAcknowledge';
import { useAccountRead } from './useAccountRead';

const NOW = Date.parse('2026-12-17T05:00:00Z');
const stale = (cause: 'account-read-old' | 'projection-old' = 'account-read-old'): AckOffer => ({
  kind: 'stale',
  readAgeMs: 2_100_000,
  direction: 'deposit',
  cause,
});

function Harness({ client, refetch, offer = stale() }: { client: McpDesktopClient; refetch: () => Promise<unknown>; offer?: AckOffer }) {
  const read = useAccountRead(client, 'S1', refetch, () => NOW);
  return <AccountFlowAckEntry offer={offer} accountRead={read.state} onOpen={() => {}} onRefresh={() => void read.run()} />;
}

const clientOf = (readAccount: (body: { session_id: string }) => Promise<unknown>) => ({ readAccount }) as unknown as McpDesktopClient;
const click = () => fireEvent.click(screen.getByRole('button', { name: '새로 불러온 뒤 인정' }));

describe('the stale acknowledgement button takes a fresh account read', () => {
  it('calls the route for the active session, then refetches the bundle, then says it read the account', async () => {
    const order: string[] = [];
    const readAccount = vi.fn(async () => {
      order.push('read');
      return { observed_at_utc: '2026-12-17T04:59:30Z' };
    });
    const refetch = vi.fn(async () => void order.push('refetch'));
    render(<Harness client={clientOf(readAccount)} refetch={refetch} />);
    click();
    expect(screen.getByRole('button')).toHaveTextContent('계좌를 읽는 중');
    expect(screen.getByRole('button')).toBeDisabled();
    await waitFor(() => expect(screen.getByTestId('ack-read-still-stale')).toBeInTheDocument());
    expect(readAccount).toHaveBeenCalledWith({ session_id: 'S1' });
    expect(order).toEqual(['read', 'refetch']);
    // Fresh read, yet the offer is still stale: the remaining reason is stated, not a bare button.
    expect(screen.getByTestId('ack-read-still-stale')).toHaveTextContent('계좌를 새로 읽었습니다 · 읽은 지 30초');
    expect(screen.getByTestId('ack-read-still-stale')).toHaveTextContent('서버에 저장된 계좌 읽기가');
  });

  it('shows the success line beside the ready offer once the bundle carries the new read', async () => {
    const readAccount = vi.fn(async () => ({ observed_at_utc: '2026-12-17T04:59:55Z' }));
    function Switching() {
      const [offer, setOffer] = useState<AckOffer>(stale());
      const read = useAccountRead(clientOf(readAccount), 'S1', async () => setOffer({ kind: 'ready', direction: 'deposit', delta: '1000', assetDeltas: [], readAgeMs: 5000 }), () => NOW);
      return <AccountFlowAckEntry offer={offer} accountRead={read.state} onOpen={() => {}} onRefresh={() => void read.run()} />;
    }
    render(<Switching />);
    click();
    await waitFor(() => expect(screen.getByTestId('ack-read-ok')).toHaveTextContent('계좌를 새로 읽었습니다 · 읽은 지 5초'));
  });

  it.each([
    ['the refusal, with the server sentence', 422, { category: 'REFUSED', reason_code: 'LIVE_TRADING_DISABLED', message: '실거래 실행이 꺼져 있어 업비트 계좌를 새로 읽을 수 없습니다. 화면에는 마지막으로 저장된 조회가 표시됩니다.' }, '실거래 실행이 꺼져 있어 업비트 계좌를 새로 읽을 수 없습니다'],
    ['an unknown or non-LIVE session (category only)', 400, { category: 'INVALID_CONFIG', message: 'session not found' }, '없는 세션이거나 LIVE 세션이 아닙니다) · 서버 응답: session not found'],
    ['the rate limit (category only)', 429, { category: 'RATE_LIMITED', message: 'too many requests' }, '잠시 뒤 다시 시도하십시오'],
    ['a runtime that is not attached', 409, { category: 'CONFLICT', message: 'not attached' }, '거래 런타임이 이 앱에 연결되어 있지 않아'],
    ['a code this build does not know', 500, { category: 'SOMETHING_NEW', message: 'boom' }, '(SOMETHING_NEW) · 서버 응답: boom'],
  ])('shows %s inline and does not refetch', async (_name, httpStatus, error, text) => {
    const readAccount = vi.fn(async () => {
      throw new McpToolError('refused', { code: 'DESKTOP_HTTP_ERROR', httpStatus, payload: { error } });
    });
    const refetch = vi.fn(async () => {});
    render(<Harness client={clientOf(readAccount)} refetch={refetch} />);
    await act(async () => click());
    await waitFor(() => expect(screen.getByTestId('ack-read-failed')).toHaveTextContent(text));
    expect(refetch).not.toHaveBeenCalled();
    expect(screen.getByRole('button')).not.toBeDisabled();
  });

  it('says the outcome is unconfirmed when no answer came back', async () => {
    render(<Harness client={clientOf(async () => { throw new TypeError('network'); })} refetch={async () => {}} />);
    await act(async () => click());
    await waitFor(() => expect(screen.getByTestId('ack-read-failed')).toHaveTextContent('계좌를 읽었는지 확인하지 못했습니다'));
  });
});
