import { Fragment, type ReactNode } from 'react';
import Decimal from 'decimal.js';
import { useQuery } from '@tanstack/react-query';
import type { AutomationFillView, AutomationSessionView, PortfolioModeOverview } from '@/lib/contracts';
import { decimalSign, formatClock, formatKrw, formatPrice, parseDecimal } from '@/lib/decimal';
import { labelOfOrderSide, labelOfSessionState } from '@/lib/liveops/labels';
import { MoneyValue, StatusBadge } from '@/components/ui/Primitives';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';
import { sessionStateTone } from '../activity/SessionPicker';
import { useNow } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { intervalLabel } from '../liveops/SessionHeader';
import { LiveCurve } from './LiveCurve';
import { attentionReason, sessionGroup } from './mode';
import { PnlWaveform, waveformScale } from './PnlWaveform';
import { heldStaleText, todayKstAt, WAVEFORM_REFRESH_MS } from './waveformRead';

const REFRESH_MS = 30_000;
const CHART_HEIGHT = 420;

/** KST `M.DD hh:mm`. */
function fillTime(iso: string): string {
  const kst = new Date(Date.parse(iso) + 9 * 3_600_000).toISOString();
  return `${Number(kst.slice(5, 7))}.${kst.slice(8, 10)} ${kst.slice(11, 16)}`;
}

/** The hero figure steps down as the amount gets longer, so it never leaves its column. */
function figureSize(value: string | undefined): string {
  const length = value ? formatKrw(value, { signed: true, includeSymbol: false }).length : 1;
  return length <= 6 ? 'text-figure' : length <= 9 ? 'text-[40px] leading-[48px]' : 'text-display';
}

/** Price times quantity as an exact decimal; `null` when either is not a number. */
function notional(price: string, quantity: string): Decimal | null {
  const p = parseDecimal(price);
  const q = parseDecimal(quantity);
  return p && q ? p.times(q) : null;
}

const SIGN_CLASS = { positive: 'text-[var(--dir-up)]', negative: 'text-[var(--dir-down)]', zero: '', unknown: '' } as const;

function BookHeading({ label, code }: { label: string; code: string }) {
  return (
    <h3 className="flex items-center gap-2 text-section font-semibold">
      <span aria-hidden="true" className="inline-block h-3 w-3" style={{ background: code }} />
      {label}
    </h3>
  );
}

/** A book that failed to read says so; one that was read and is empty says that, in one sentence. */
function BookRows({ label, code, book, failed }: { label: string; code: string; book: PortfolioModeOverview | undefined; failed: boolean }) {
  const trades = book?.trades;
  if (!book || (trades && trades.closed === 0 && book.sessions_running === 0)) {
    return (
      <div className="border-t border-[var(--border)] pt-3">
        <BookHeading label={label} code={code} />
        <p className="mt-1.5 text-[var(--muted-foreground)]">
          {book ? '끝난 거래와 실행 중인 세션이 없습니다.' : failed ? '장부를 읽지 못했습니다. 30초 뒤 다시 읽습니다.' : '불러오는 중입니다.'}
        </p>
      </div>
    );
  }
  return (
    <div className="border-t border-[var(--border)] pt-3">
      <BookHeading label={label} code={code} />
      <dl className="mt-1.5 grid grid-cols-[1fr_auto] gap-y-1 text-body">
        <dt className="text-[var(--muted-foreground)]">실현 손익</dt>
        <dd className="text-right">
          <MoneyValue value={book.pnl.realized_krw ?? null} signed colored unavailableText="산출 불가" />
        </dd>
        <dt className="text-[var(--muted-foreground)]">끝난 거래</dt>
        <dd className="num text-right">{trades ? `${trades.closed}건 중 ${trades.wins}승` : '—'}</dd>
        <dt className="text-[var(--muted-foreground)]">손익비</dt>
        <dd className="num text-right">{trades?.profit_factor.value ? Number(trades.profit_factor.value).toFixed(2) : '—'}</dd>
        <dt className="text-[var(--muted-foreground)]">실행 중 세션</dt>
        <dd className="num text-right">{book.sessions_running}개</dd>
      </dl>
    </div>
  );
}

/** What 홈 already read about the LIVE account; nothing here is fetched by the hero itself. */
export interface LiveHeroData {
  /** `null` while the roster is unknown. */
  sessions: readonly AutomationSessionView[] | null;
  /** The roster read failed; `sessions` may still hold the last good list. */
  rosterFailure?: { error: unknown; retry: () => void } | null;
  /** Strategy names by session id, from the roster of the last live read; a session without one says so. */
  strategyNames?: ReadonlyMap<string, string>;
  /** Fills of the session being watched, newest last as the server sent them. */
  fills: readonly AutomationFillView[];
  /** The watched session's market and interval, so the fills say whose they are. */
  fillsOf: string | null;
}

function SectionHeader({
  title,
  badge,
  linkLabel,
  onOpen,
}: {
  title: string;
  badge: ReactNode;
  linkLabel: string;
  onOpen: () => void;
}) {
  return (
    <div className="px-6 h-11 flex items-center gap-2.5 bg-[var(--card)] border-b border-[var(--border)]">
      <h2 className="text-section font-semibold">{title}</h2>
      {badge}
      <button
        type="button"
        onClick={onOpen}
        className="ml-auto h-7 px-2.5 rounded border border-[var(--border-control)] hover:border-[var(--primary)] text-caption font-semibold"
      >
        {linkLabel}
      </button>
    </div>
  );
}

/** Group names on 홈; the ended ones are only counted. */
const GROUP_LABEL = { attention: '확인 필요', running: '운용 중' } as const;

/**
 * 실거래: the LIVE sessions, those that need a look first, then the running ones, then only a count
 * of the ended. Every figure is the server's. `curve` is where a daily realized-P&L panel goes once
 * the server serves one; until then nothing takes its place.
 */
function LiveSection({
  data,
  book,
  bookFailure,
  curve = null,
}: {
  data: LiveHeroData;
  book: PortfolioModeOverview | undefined;
  bookFailure: { error: unknown; retry: () => void } | null;
  curve?: ReactNode;
}) {
  const { balanceMasked, setWorkspace, setFocusedSessionId } = useWorkbench();
  const sessions = data.sessions;
  const failure = data.rosterFailure ?? null;
  const open = (sessionId: string) => {
    setFocusedSessionId(sessionId);
    setWorkspace('activity');
  };
  const header = (
    <SectionHeader
      title="실거래"
      badge={<StatusBadge tone="warn">LIVE · 실계좌</StatusBadge>}
      linkLabel="실거래에서 보기"
      onOpen={() => setWorkspace('activity')}
    />
  );
  const newestFirst = [...(sessions ?? [])].sort((a, b) => b.created_at_utc.localeCompare(a.created_at_utc));
  const groups = (['attention', 'running'] as const).map((group) => ({ group, rows: newestFirst.filter((s) => sessionGroup(s) === group) }));
  const endedCount = newestFirst.filter((s) => sessionGroup(s) === 'ended').length;
  const shown = groups.reduce((sum, g) => sum + g.rows.length, 0);
  const fills = [...data.fills]
    .sort((a, b) => Date.parse(b.observed_at_utc) - Date.parse(a.observed_at_utc))
    .slice(0, 6);
  const trades = book?.trades;
  const status = sessions === null ? (failure ? 'error' : 'loading') : failure ? 'error' : 'ready';
  const endedNote = endedCount > 0 ? `종료된 세션 ${endedCount}개는 실거래에서 봅니다.` : null;

  let body: ReactNode;
  if (sessions !== null && sessions.length === 0) {
    body = <p className="text-[var(--muted-foreground)]">실거래 세션이 없습니다. AI가 세션을 시작하면 이곳에 세션과 체결이 나타납니다.</p>;
  } else if (sessions !== null) {
    body = (
      <div className={`grid gap-x-6 ${curve ? 'xl:grid-cols-[minmax(0,5fr)_minmax(0,5fr)_minmax(0,3fr)] grid-cols-[minmax(0,3fr)_minmax(0,2fr)]' : shown > 0 ? 'grid-cols-[minmax(0,3fr)_minmax(0,2fr)]' : ''}`}>
        <div className="min-w-0">
          {shown === 0 ? (
            <p className="text-[var(--muted-foreground)]">지금 운용 중이거나 확인이 필요한 세션이 없습니다.</p>
          ) : (
            <table aria-label="실거래 세션" className="w-full text-left">
              <thead className="text-caption text-[var(--muted-foreground)]">
                <tr className="h-7 border-b border-[var(--border)]">
                  <th className="pr-3 font-medium">세션 (마켓 · 봉)</th>
                  <th className="pr-3 font-medium">전략</th>
                  <th className="pr-3 font-medium">상태</th>
                  <th className="pr-3 font-medium xl:hidden">시작 (KST)</th>
                  <th className="font-medium text-right">체결</th>
                </tr>
              </thead>
              {groups
                .filter((g) => g.rows.length > 0)
                .map(({ group, rows }) => (
                  <tbody key={group} aria-label={GROUP_LABEL[group]}>
                    <tr>
                      <th scope="rowgroup" colSpan={5} className="pt-2.5 pb-1 text-left text-caption font-medium text-[var(--muted-foreground)]">
                        {GROUP_LABEL[group]} <span className="num">{rows.length}</span>
                      </th>
                    </tr>
                    {rows.map((session) => {
                      const name = data.strategyNames?.get(session.session_id) ?? null;
                      const reason = group === 'attention';
                      return (
                        <Fragment key={session.session_id}>
                          <tr onClick={() => open(session.session_id)} className={`h-10 border-t border-[var(--border)] cursor-pointer hover:bg-[var(--elevated)] ${reason ? 'border-b-0' : ''}`}>
                            <td className="pr-3 whitespace-nowrap">
                              <button type="button" onClick={() => open(session.session_id)} className="font-semibold hover:text-[var(--primary)]">
                                {session.market} <span className="text-caption font-normal text-[var(--muted-foreground)]">{intervalLabel(session.decision_interval)}</span>
                              </button>
                            </td>
                            <td className="pr-3 max-w-[16rem] xl:max-w-[10rem]">
                              {name ? <span className="block truncate" title={name}>{name}</span> : <span className="text-[var(--meta)]">이름 미확인</span>}
                            </td>
                            <td className="pr-3">
                              <StatusBadge tone={sessionStateTone(session.state)} mono={false}>
                                {labelOfSessionState(session.state)}
                              </StatusBadge>
                            </td>
                            <td className="pr-3 num whitespace-nowrap text-[var(--muted-foreground)] xl:hidden">{formatClock(session.created_at_utc)}</td>
                            <td className="num text-right whitespace-nowrap">{session.fill_count}건</td>
                          </tr>
                          {reason ? (
                            <tr>
                              <td colSpan={5} className="pb-2 text-caption text-[var(--muted-foreground)]">
                                {attentionReason(session)}
                              </td>
                            </tr>
                          ) : null}
                        </Fragment>
                      );
                    })}
                  </tbody>
                ))}
            </table>
          )}
          <div className="mt-2 space-y-0.5 text-caption text-[var(--muted-foreground)]">
            {endedNote ? <p>{endedNote}</p> : null}
            {trades ? (
              <p>
                실거래 전체 누적 실현 손익 <MoneyValue value={book?.pnl.realized_krw ?? null} signed colored unavailableText="산출 불가" /> · 끝난 거래{' '}
                <span className="num">{trades.closed}건 중 {trades.wins}승</span>
              </p>
            ) : null}
          </div>
          {bookFailure && !trades ? (
            <div className="mt-2">
              <QueryState status="error" subject="실거래 장부" error={bookFailure.error} onRetry={bookFailure.retry} />
            </div>
          ) : null}
        </div>
        {curve ? <div className="col-span-2 xl:col-span-1 mt-4 xl:mt-0 min-w-0">{curve}</div> : null}
        {shown > 0 ? (
          <div className="pl-6 border-l border-[var(--border)] min-w-0">
            <h3 className="text-section font-semibold">
              최근 체결
              {data.fillsOf ? <span className="ml-2 text-caption font-normal text-[var(--muted-foreground)]">{data.fillsOf}</span> : null}
            </h3>
            {fills.length === 0 ? (
              <p className="mt-1.5 text-[var(--muted-foreground)]">
                {data.fillsOf ? `${data.fillsOf} 세션의 체결이 아직 없습니다.` : '운용 중인 세션이 없어 보여 줄 체결이 없습니다.'}
              </p>
            ) : (
              <ul className="mt-1.5">
                {fills.map((fill) => (
                  <li
                    key={fill.trade_uuid}
                    className="grid grid-cols-[auto_1fr_auto] items-baseline gap-x-3 py-1.5 border-t border-[var(--border)]"
                  >
                    <span className={`px-1.5 text-body font-semibold ${labelOfOrderSide(fill.side) === '매수' ? 'chip-dir-buy' : 'chip-dir-sell'}`}>
                      {labelOfOrderSide(fill.side)}
                    </span>
                    <span>{fill.market}</span>
                    <span className="num text-right">{formatKrw(fill.funds_krw, { masked: balanceMasked })}</span>
                    <span className="num col-start-2 col-span-2 text-caption text-[var(--muted-foreground)]">
                      {formatClock(fill.observed_at_utc)} · 단가 {formatPrice(fill.price_krw, { masked: balanceMasked })}
                    </span>
                  </li>
                ))}
              </ul>
            )}
          </div>
        ) : null}
      </div>
    );
  }

  return (
    <section aria-label="실거래 현황" data-testid="now-live" className="border-b border-[var(--border)]">
      {header}
      <div className="px-6 py-4">
        <QueryState
          status={status}
          subject="실거래 세션 목록"
          hasData={sessions !== null}
          error={failure?.error}
          onRetry={failure?.retry}
          skeletonRows={2}
        >
          {body}
        </QueryState>
      </div>
    </section>
  );
}

/**
 * The money view of 지금: today's paper result, each day as one curve, and the AI's last trades.
 * Everything is read; live and paper stay separate books and are never added together. A read that
 * failed is shown as failed, and empty wording appears only after a read that succeeded and was empty.
 */
export function NowHero({ live }: { live: LiveHeroData }) {
  const { client, authExpired, balanceMasked, setWorkspace, setFocusedSessionId } = useWorkbench();
  const enabled = Boolean(client) && !authExpired;
  const waveform = useQuery({
    queryKey: ['pnl-waveform', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.fetchPnlWaveform({ days: 14 }, signal);
    },
    enabled,
    refetchInterval: WAVEFORM_REFRESH_MS,
    retry: false,
  });
  // Same key as the books below, so the two share one read.
  const overview = useQuery({
    queryKey: ['portfolio-overview', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.portfolioOverview(signal);
    },
    enabled,
    refetchInterval: REFRESH_MS,
    retry: false,
  });

  const data = waveform.data;
  const days = data?.days ?? [];
  const nowMs = useNow();
  const todayKst = todayKstAt(nowMs);
  const heldStale = heldStaleText(waveform, Boolean(data), nowMs);
  const today = days.find((day) => day.day_kst === todayKst);
  const windowTotal = days.reduce((sum, day) => sum.plus(parseDecimal(day.pnl_krw) ?? 0), new Decimal(0));
  const fills = days
    .flatMap((day) => day.fills)
    .sort((a, b) => Date.parse(b.time_utc) - Date.parse(a.time_utc))
    .slice(0, 6);
  const newest = fills[0];
  const curveStatus = deriveQueryStatus({ isPending: waveform.isPending, isError: waveform.isError, hasData: Boolean(data), isEmpty: days.length === 0 });
  const paperBook = overview.data?.paper;
  const paperBookEmpty = Boolean(paperBook && paperBook.trades.closed === 0 && paperBook.sessions_running === 0);
  const retryWaveform = () => void waveform.refetch();
  const retryOverview = () => void overview.refetch();
  const paperHeader = (
    <SectionHeader
      title="모의투자"
      badge={<StatusBadge tone="info">VIRTUAL · 실주문 없음</StatusBadge>}
      linkLabel="모의투자에서 보기"
      onOpen={() => setWorkspace('paper')}
    />
  );
  const book = <BookRows label="모의 장부" code="var(--book-paper)" book={paperBook} failed={overview.isError} />;

  let paper: ReactNode;
  if (curveStatus === 'loading') {
    paper = (
      <div className="px-6 py-4">
        <QueryState status="loading" subject="모의 손익" skeletonRows={3} />
      </div>
    );
  } else if (curveStatus === 'empty' && paperBookEmpty) {
    // Read, and nothing in it: one statement for the whole section instead of one per panel.
    paper = (
      <p className="px-6 py-4 text-[var(--muted-foreground)]">
        모의 기록이 아직 없습니다. 모의 세션이 돌기 시작하면 하루에 한 줄씩 손익이 쌓이고, AI의 거래가 여기에 나타납니다.
      </p>
    );
  } else if (curveStatus === 'empty') {
    paper = (
      <div className="grid grid-cols-[280px_minmax(0,1fr)]">
        <div className="px-6 py-4">{book}</div>
        <p className="px-6 py-4 border-l border-[var(--border)] text-[var(--muted-foreground)]">손익 곡선에 그릴 모의 체결이 아직 없습니다.</p>
      </div>
    );
  } else {
    const failedBare = curveStatus === 'error' && !data;
    paper = (
      <div className="grid grid-cols-[280px_minmax(0,1fr)] xl:grid-cols-[320px_minmax(0,1fr)_320px]">
        <div className="px-6 py-5 flex flex-col gap-4">
          <div>
            <h2 className="text-section font-semibold">오늘 모의 손익</h2>
            <p className={`figure mt-1 whitespace-nowrap ${heldStale ? 'opacity-50' : ''} ${balanceMasked || failedBare || (today && decimalSign(today.pnl_krw) === 'zero') ? 'text-title' : figureSize(today?.pnl_krw)}`} data-testid="now-figure">
              {today && balanceMasked ? (
                // Hidden amounts stay small and neutral: six dots at figure size would shout.
                <span className="text-title font-normal text-[var(--muted-foreground)]" title="잔고 마스킹 활성화됨">
                  {formatKrw(today.pnl_krw, { masked: true })}
                </span>
              ) : today && decimalSign(today.pnl_krw) === 'zero' ? (
                // A zero at display size reads as the letter O; it stays small, slashed and neutral.
                <span className="font-sans font-medium [font-stretch:100%] tracking-normal text-[var(--muted-foreground)] [font-variant-numeric:slashed-zero_tabular-nums]" title={today.pnl_krw}>
                  {formatKrw(today.pnl_krw)}
                </span>
              ) : today ? (
                // Red up, blue down, as everywhere else; the sign is the carrier that is not colour.
                <span className={SIGN_CLASS[decimalSign(today.pnl_krw)]} title={today.pnl_krw}>
                  {formatKrw(today.pnl_krw, { signed: true, includeSymbol: false })}
                  <span className="text-title font-normal tracking-normal ml-1">원</span>
                </span>
              ) : (
                <span className="text-[var(--muted-foreground)]">—</span>
              )}
            </p>
            {heldStale ? (
              <p className="mt-1 text-body">
                <StatusGlyph kind="stale" label={heldStale} />
              </p>
            ) : null}
            {heldStale && !today ? null : (
              <p className={`text-body text-[var(--muted-foreground)] mt-1 ${heldStale ? 'opacity-60' : ''}`}>
                {failedBare ? '읽지 못했습니다' : today && decimalSign(today.pnl_krw) === 'zero' ? `오늘 변동이 없습니다 · ${days.length}일 합계 ${formatKrw(windowTotal, { signed: true, masked: balanceMasked })}` : today ? `${days.length}일 합계 ${formatKrw(windowTotal, { signed: true, masked: balanceMasked })}` : '오늘 기록이 아직 없습니다'}
              </p>
            )}
            {data?.latest_equity_krw ? (
              <p className={`text-body text-[var(--muted-foreground)] ${heldStale ? 'opacity-60' : ''}`}>
                모의 평가자산 <span className="num text-[var(--foreground)]">{formatKrw(data.latest_equity_krw, { masked: balanceMasked })}</span>
              </p>
            ) : null}
          </div>
          {book}
        </div>

        {failedBare ? (
          <div className="px-6 py-5 border-l border-[var(--border)] min-w-0 xl:col-span-2">
            <QueryState status="error" subject="모의 손익 곡선" error={waveform.error} onRetry={retryWaveform} />
          </div>
        ) : (
          <>
            <div className="px-6 py-5 border-l border-[var(--border)] min-w-0">
              <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
                <h2 className="text-section font-semibold">일별 손익</h2>
                <p className="text-body text-[var(--muted-foreground)]">
                  모의 장부 · 하루에 한 줄, 아래가 최근
                  {days.length > 0 ? (
                    <>
                      {' '}
                      · 가장 큰 움직임 <span className="num">{formatKrw(String(waveformScale(days)), { masked: balanceMasked })}</span>
                    </>
                  ) : null}
                </p>
                <p className="ml-auto flex items-center gap-3 text-body text-[var(--muted-foreground)]">
                  <span className="flex items-center gap-1.5">
                    <span aria-hidden="true" className="inline-block h-2 w-2 rounded-full bg-[var(--dir-up)]" />
                    매수
                  </span>
                  <span className="flex items-center gap-1.5">
                    <span aria-hidden="true" className="inline-block h-2 w-2 rounded-full bg-[var(--dir-down)]" />
                    매도
                  </span>
                </p>
              </div>
              <QueryState status={curveStatus} subject="모의 손익 곡선" hasData error={waveform.error} onRetry={retryWaveform}>
                <PnlWaveform days={days} todayKst={todayKst} masked={balanceMasked} height={CHART_HEIGHT} />
              </QueryState>
              {data?.note_ko ? <p className="text-body text-[var(--muted-foreground)] mt-1">{data.note_ko}</p> : null}
            </div>

            <div className="px-6 py-5 col-span-2 xl:col-span-1 border-t xl:border-t-0 xl:border-l border-[var(--border)] flex flex-col">
              <h2 className="text-section font-semibold">AI 최근 모의 거래</h2>
              {fills.length === 0 ? (
                <p className="mt-2 text-[var(--muted-foreground)]">최근 14일 동안 모의 체결이 없습니다.</p>
              ) : (
                <ul className="mt-2 grid grid-cols-2 gap-x-10 xl:block">
                  {fills.map((fill) => (
                    <li
                      key={`${fill.time_utc}-${fill.side}-${fill.session_id}`}
                      className="grid grid-cols-[auto_1fr_auto] items-baseline gap-x-3 py-2 border-t border-[var(--border)] xl:first:border-t-0"
                    >
                      <span className={`px-1.5 text-body font-semibold ${fill.side === 'BUY' ? 'chip-dir-buy' : 'chip-dir-sell'}`}>
                        {fill.side === 'BUY' ? '매수' : '매도'}
                      </span>
                      <span>{fill.market}</span>
                      {/* What the trade moved, not the unit price: seven near-identical BTC quotes say nothing. */}
                      <span className="num text-right">{formatKrw(notional(fill.price, fill.quantity), { masked: balanceMasked })}</span>
                      <span className="num col-start-2 col-span-2 text-body text-[var(--muted-foreground)]">
                        {fillTime(fill.time_utc)} · 단가 {formatPrice(fill.price)}
                      </span>
                    </li>
                  ))}
                </ul>
              )}
              {newest ? (
                <button
                  type="button"
                  onClick={() => {
                    // Every fill here is from the paper book, whose candle chart lives in 모의투자.
                    setFocusedSessionId(newest.session_id);
                    setWorkspace('paper');
                  }}
                  className="mt-auto self-start h-9 px-3 border border-[var(--border-control)] text-body font-semibold hover:border-[var(--primary)]"
                >
                  모의투자 차트에서 보기
                </button>
              ) : null}
            </div>
          </>
        )}
      </div>
    );
  }

  return (
    <div data-testid="now-hero">
      <LiveSection
        data={live}
        book={overview.data?.live}
        bookFailure={overview.isError ? { error: overview.error, retry: retryOverview } : null}
        curve={<LiveCurve />}
      />
      {paperHeader}
      <section aria-label="모의투자 손익" className="border-b border-[var(--border)]">
        {paper}
      </section>
    </div>
  );
}
