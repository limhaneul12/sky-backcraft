import { useQuery } from '@tanstack/react-query';
import type { PortfolioModeOverview } from '@/lib/contracts';
import { decimalSign, formatKrw, formatPrice } from '@/lib/decimal';
import { MoneyValue } from '@/components/ui/Primitives';
import { useWorkbench } from '@/state/workbench';
import { PnlWaveform, waveformScale } from './PnlWaveform';

const REFRESH_MS = 30_000;
// One 5-minute bucket: the curve cannot change sooner, and the read scans stored JSON on the
// single database thread that live order writes also use.
const WAVEFORM_REFRESH_MS = 300_000;
const CHART_HEIGHT = 420;
const kstDay = (iso: string) => new Date(Date.parse(iso) + 9 * 3_600_000).toISOString().slice(0, 10);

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

const SIGN_CLASS = { positive: 'text-[var(--dir-up)]', negative: 'text-[var(--dir-down)]', zero: '', unknown: '' } as const;

function BookRows({ label, code, book, failed }: { label: string; code: string; book: PortfolioModeOverview | undefined; failed: boolean }) {
  const trades = book?.trades;
  // A book with nothing in it, or not read yet, is one sentence, not four rows of zero or dashes.
  if (!book || (trades && trades.closed === 0 && book.sessions_running === 0)) {
    return (
      <div className="border-t border-[var(--border)] pt-3">
        <h3 className="flex items-center gap-2 text-section font-semibold">
          <span aria-hidden="true" className="inline-block h-3 w-3" style={{ background: code }} />
          {label}
        </h3>
        <p className="mt-1.5 text-[var(--muted-foreground)]">
          {book ? '끝난 거래와 실행 중인 세션이 없습니다.' : failed ? '장부를 읽지 못했습니다. 30초 뒤 다시 읽습니다.' : '불러오는 중입니다.'}
        </p>
      </div>
    );
  }
  return (
    <div className="border-t border-[var(--border)] pt-3">
      <h3 className="flex items-center gap-2 text-section font-semibold">
        <span aria-hidden="true" className="inline-block h-3 w-3" style={{ background: code }} />
        {label}
      </h3>
      <dl className="mt-1.5 grid grid-cols-[1fr_auto] gap-y-1 text-body">
        <dt className="text-[var(--muted-foreground)]">실현 손익</dt>
        <dd className="text-right">
          <MoneyValue value={book?.pnl.realized_krw ?? null} signed colored unavailableText="산출 불가" />
        </dd>
        <dt className="text-[var(--muted-foreground)]">끝난 거래</dt>
        <dd className="num text-right">{trades ? `${trades.closed}건 중 ${trades.wins}승` : '—'}</dd>
        <dt className="text-[var(--muted-foreground)]">손익비</dt>
        <dd className="num text-right">{trades?.profit_factor.value ? Number(trades.profit_factor.value).toFixed(2) : '—'}</dd>
        <dt className="text-[var(--muted-foreground)]">실행 중 세션</dt>
        <dd className="num text-right">{book ? `${book.sessions_running}개` : '—'}</dd>
      </dl>
    </div>
  );
}

/**
 * The money view of 지금: today's paper result, each day as one curve, and the AI's last trades.
 * Everything is read; live and paper stay separate books and are never added together.
 */
export function NowHero() {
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
  const todayKst = data ? kstDay(data.as_of_utc) : '';
  const today = days.find((day) => day.day_kst === todayKst);
  const windowTotal = days.reduce((sum, day) => sum + Number(day.pnl_krw), 0);
  const fills = days
    .flatMap((day) => day.fills)
    .sort((a, b) => Date.parse(b.time_utc) - Date.parse(a.time_utc))
    .slice(0, 6);
  const newest = fills[0];

  return (
    <section
      aria-label="손익"
      data-testid="now-hero"
      className="grid grid-cols-[280px_minmax(0,1fr)] xl:grid-cols-[320px_minmax(0,1fr)_320px] border-b border-[var(--border)]"
    >
      <div className="px-6 py-5 flex flex-col gap-4">
        <div>
          <h2 className="text-section font-semibold">오늘 모의 손익</h2>
          <p className={`figure mt-1 whitespace-nowrap ${balanceMasked ? 'text-title' : figureSize(today?.pnl_krw)}`} data-testid="now-figure">
            {today && balanceMasked ? (
              // Hidden amounts stay small and neutral: six dots at figure size would shout.
              <span className="text-title font-normal text-[var(--muted-foreground)]" title="잔고 마스킹 활성화됨">
                {formatKrw(today.pnl_krw, { masked: true })}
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
          <p className="text-body text-[var(--muted-foreground)] mt-1">
            {waveform.isPending
              ? '불러오는 중입니다'
              : today
                ? `${days.length}일 합계 ${formatKrw(String(windowTotal), { signed: true, masked: balanceMasked })}`
                : '오늘 기록이 아직 없습니다'}
          </p>
          {data?.latest_equity_krw ? (
            <p className="text-body text-[var(--muted-foreground)]">
              모의 평가자산 <span className="num text-[var(--foreground)]">{formatKrw(data.latest_equity_krw, { masked: balanceMasked })}</span>
            </p>
          ) : null}
        </div>
        <BookRows label="모의 장부" code="var(--book-paper)" book={overview.data?.paper} failed={overview.isError} />
        <BookRows label="실거래 장부" code="var(--live-edge)" book={overview.data?.live} failed={overview.isError} />
      </div>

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
        {waveform.isError ? (
          <div role="alert" className="flex flex-col items-start justify-center gap-2" style={{ height: CHART_HEIGHT }}>
            <p>손익 곡선을 불러오지 못했습니다.</p>
            <p className="text-body text-[var(--muted-foreground)]">{(waveform.error as Error).message}</p>
            <button
              type="button"
              onClick={() => void waveform.refetch()}
              className="h-9 px-3 border border-[var(--border-control)] text-body font-semibold hover:border-[var(--primary)]"
            >
              다시 불러오기
            </button>
          </div>
        ) : days.length === 0 ? (
          <div className="flex items-center text-[var(--muted-foreground)]" style={{ height: CHART_HEIGHT }}>
            <p className="max-w-[40ch]">
              {waveform.isPending
                ? '손익 곡선을 불러오는 중입니다.'
                : '아직 손익 기록이 없습니다. 모의 세션이 돌기 시작하면 하루에 한 줄씩 쌓입니다.'}
            </p>
          </div>
        ) : (
          <PnlWaveform days={days} todayKst={todayKst} masked={balanceMasked} height={CHART_HEIGHT} />
        )}
        {data?.note_ko ? <p className="text-body text-[var(--muted-foreground)] mt-1">{data.note_ko}</p> : null}
      </div>

      <div className="px-6 py-5 col-span-2 xl:col-span-1 border-t xl:border-t-0 xl:border-l border-[var(--border)] flex flex-col">
        <h2 className="text-section font-semibold">AI 최근 거래</h2>
        {fills.length === 0 ? (
          <p className="mt-2 text-[var(--muted-foreground)]">
            {waveform.isPending ? '불러오는 중입니다.' : '최근 14일 동안 체결이 없습니다. AI가 진입 조건을 기다리고 있습니다.'}
          </p>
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
                <span className="num text-right">
                  {formatKrw(String(Number(fill.price) * Number(fill.quantity)), { masked: balanceMasked })}
                </span>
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
              // Every fill here is from the paper book, whose candle chart lives in 연구 > 모의투자.
              setFocusedSessionId(newest.session_id);
              setWorkspace('research');
            }}
            className="mt-auto self-start h-9 px-3 border border-[var(--border-control)] text-body font-semibold hover:border-[var(--primary)]"
          >
            모의투자 차트에서 보기
          </button>
        ) : null}
      </div>
    </section>
  );
}
