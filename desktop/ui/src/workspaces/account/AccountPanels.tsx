import type { ReactNode } from 'react';
import { MoneyValue, QtyValue } from '@/components/ui/Primitives';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import type {
  AutomationAccountCapitalSummaryView,
  AutomationAccountRiskProjection,
  AutomationExternalAccountFlowProjection,
  AutomationFreshness,
  AutomationLossReferenceBasis,
  AutomationRiskPolicy,
  DecimalString,
  DirectUpbitAccountReadDto,
} from '@/lib/contracts';
import type { LiveHoldingsFacts } from '@/lib/contracts/live-status';
import { formatAge, refreshedAgo, useNow } from '@/components/ui/RelativeTime';
import { formatClock, formatUtcDetail, parseDecimal } from '@/lib/decimal';
import type { CapitalView } from './capitalView';

const UNKNOWN = '확인 중';

/** The server's own fraction digits are kept: whole-won rounding would hide part of the amount. */
const placesOf = (value: string | null | undefined) => Math.min(8, value?.split('.')[1]?.length ?? 0);

export function Money({ value, signed = false }: { value: string | null | undefined; signed?: boolean }) {
  return (
    <MoneyValue
      value={value ?? null}
      decimals={placesOf(value)}
      signed={signed}
      colored={signed}
      unavailableText={UNKNOWN}
      className={value ? '' : 'text-[var(--unknown)]'}
    />
  );
}

export function Qty({ value, unit }: { value: string | null | undefined; unit?: string }) {
  return parseDecimal(value) === null ? (
    <span className="num text-[var(--unknown)]">{UNKNOWN}</span>
  ) : (
    <>
      <QtyValue value={value} />
      {unit ? <span className="ml-1 text-[var(--muted-foreground)] font-normal">{unit}</span> : null}
    </>
  );
}

export function Panel({
  title,
  note,
  action,
  children,
}: {
  title: string;
  note?: ReactNode;
  action?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section aria-label={title} className="rounded-md border border-[var(--border)] bg-[var(--card)]">
      <header className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 border-b border-[var(--border)]">
        <h2 className="text-section font-semibold">{title}</h2>
        {note ? <span className="text-caption text-[var(--muted-foreground)]">{note}</span> : null}
        {action ? <div className="ml-auto">{action}</div> : null}
      </header>
      <div className="px-3 py-2">{children}</div>
    </section>
  );
}

function Facts({ children }: { children: ReactNode }) {
  return <dl className="grid grid-cols-[repeat(auto-fit,minmax(11rem,1fr))] gap-x-6 gap-y-3 text-body">{children}</dl>;
}

function Fact({ label, hint, hintTitle, children }: { label: string; hint?: string; hintTitle?: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-caption text-[var(--muted-foreground)]">{label}</dt>
      <dd className="num font-semibold">{children}</dd>
      {hint ? <dd title={hintTitle} className="text-caption text-[var(--meta)] font-normal">{hint}</dd> : null}
    </div>
  );
}

/** A late read is labelled with its age (`null` here), never with a bare state word. */
const FRESHNESS: Record<AutomationFreshness, { kind: 'ok' | 'warn' | 'stale' | 'unknown'; label: string | null }> = {
  FRESH: { kind: 'ok', label: '최신' },
  DELAYED: { kind: 'warn', label: null },
  STALE: { kind: 'stale', label: null },
  UNAVAILABLE: { kind: 'unknown', label: '확인 불가' },
};

const SOURCE: Record<string, string> = {
  UPBIT_LIVE_READ: '업비트 계좌 읽기',
  UPBIT_PUBLIC_FEED: '업비트 공개 시세',
  DURABLE_MOCK_VENUE: '모의 거래소',
};

const BASIS: Record<AutomationLossReferenceBasis, string> = {
  UTC_DAY_BASELINE: '당일 시작 기준선',
  LIVE_ACTIVATION_OBSERVED: '실거래 활성화 시점 기준',
  UNAVAILABLE: '기준 없음',
};

/** `age` adds how long ago it was, so an old value is not judged from the date alone. */
function Clock({ iso, age = false }: { iso: string | null; age?: boolean }) {
  const now = useNow(30_000);
  const ms = iso ? Date.parse(iso) : Number.NaN;
  return iso ? (
    <time dateTime={iso} title={formatUtcDetail(iso)} className="num">
      {formatClock(iso, { zone: true })}
      {age && !Number.isNaN(ms) ? ` (${formatAge(Math.max(0, Math.floor((now - ms) / 1000)))})` : ''}
    </time>
  ) : (
    <span className="text-[var(--unknown)]">{UNKNOWN}</span>
  );
}

/** Cash on the account as last stored, with the source, both clocks and the freshness it came with. */
export function CashPanel({ balance }: { balance: AutomationAccountRiskProjection['balance'] | null }) {
  const now = useNow(30_000);
  if (!balance) {
    return (
      <Panel title="계좌 원화">
        <StatusGlyph kind="unknown" label="이 세션의 계좌 읽기가 아직 없습니다" />
      </Panel>
    );
  }
  const fresh = FRESHNESS[balance.freshness] ?? FRESHNESS.UNAVAILABLE;
  const receivedMs = Date.parse(balance.received_at_utc ?? '');
  return (
    <Panel
      title="계좌 원화"
      note={
        <span className="inline-flex flex-wrap items-center gap-x-3">
          <StatusGlyph kind={fresh.kind} label={fresh.label ?? refreshedAgo(Number.isNaN(receivedMs) ? null : now - receivedMs)} />
          <span>{SOURCE[balance.source] ?? balance.source}</span>
          <span>
            기준 <Clock iso={balance.observed_at_utc} age />
          </span>
          <span>
            수신 <Clock iso={balance.received_at_utc} age />
          </span>
        </span>
      }
    >
      {/* A value that is not fresh stays readable but loses weight, as on 실거래. */}
      <div className={balance.freshness === 'FRESH' ? '' : 'opacity-70'}>
        <Facts>
          <Fact label="전체"><Money value={balance.quote_total} /></Fact>
          <Fact label="사용 가능"><Money value={balance.quote_free} /></Fact>
          <Fact label="거래소 주문 잠금"><Money value={balance.quote_exchange_locked} /></Fact>
          <Fact label="앱 예약" hint="아직 거래소에 나가지 않은 주문 몫"><Money value={balance.quote_local_reserved} /></Fact>
        </Facts>
      </div>
    </Panel>
  );
}

/** Direct Upbit balance view shown when Upbit keys are live and zero LIVE sessions exist yet. */
export function DirectCashPanel({ direct }: { direct: DirectUpbitAccountReadDto }) {
  return (
    <div className="space-y-3" data-testid="direct-upbit-account">
      <Panel
        title="계좌 원화"
        note={
          <span className="inline-flex flex-wrap items-center gap-x-3">
            <StatusGlyph kind="ok" label="업비트 연결됨" />
            <span>세션 시작 전 직접 조회</span>
            <span>
              기준 <Clock iso={direct.observed_at_utc} age />
            </span>
          </span>
        }
      >
        <Facts>
          <Fact label="전체"><Money value={direct.quote_total_krw} /></Fact>
          <Fact label="사용 가능"><Money value={direct.quote_free_krw} /></Fact>
          <Fact label="거래소 주문 잠금"><Money value={direct.quote_locked_krw} /></Fact>
        </Facts>
      </Panel>
      <Panel title="보유 코인">
        {direct.assets.length > 0 ? (
          <Facts>
            {direct.assets.map((asset) => (
              <Fact
                key={asset.currency}
                label={asset.currency}
                hint={`주문 잠금 ${asset.locked} · 평균매수가 ₩${asset.avg_buy_price_krw}`}
              >
                <Qty value={asset.total} unit={asset.currency} />
              </Fact>
            ))}
          </Facts>
        ) : (
          <p className="text-caption text-[var(--muted-foreground)]">
            보유 중인 코인이 없습니다 (원화 100% · 실거래 전용 계좌 조건 충족).
          </p>
        )}
      </Panel>
    </div>
  );
}

function Limit({ label, used, limit }: { label: string; used?: DecimalString | null; limit: string | null }) {
  return (
    <Fact label={label}>
      {used !== undefined ? (
        <>
          <Money value={used} /> <span className="text-[var(--muted-foreground)] font-normal">/</span> <Money value={limit} />
        </>
      ) : (
        <Money value={limit} />
      )}
    </Fact>
  );
}

export function CapitalPanel({
  risk,
  policy,
  capital,
  accountCapSummary,
  onConfigureCap,
  strategyName,
  sessionId,
  sessionLabel,
}: {
  risk: AutomationAccountRiskProjection | null;
  policy: AutomationRiskPolicy | null;
  capital: CapitalView | null;
  accountCapSummary?: AutomationAccountCapitalSummaryView | null;
  onConfigureCap?: () => void;
  /** The strategy the session runs, when the server names it. The session id is only a short secondary. */
  strategyName?: string | null;
  sessionId?: string | null;
  /** Market and interval of the session, when the bundle has them. */
  sessionLabel?: string | null;
}) {
  const shortId = sessionId ? `…${sessionId.slice(-6)}` : null;
  const sessionText = sessionLabel ?? (shortId ? `세션 ${shortId}` : null);
  const who = strategyName ?? sessionText ?? '이 세션';
  const whoHint = strategyName ? (sessionText ?? undefined) : undefined;
  const whoTitle = sessionId ? `세션 ${sessionId}` : undefined;
  const capAction = onConfigureCap ? (
    <button
      type="button"
      onClick={onConfigureCap}
      className="h-7 px-3 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] text-caption"
    >
      계좌 자본 상한 설정…
    </button>
  ) : undefined;
  const summaryCap = accountCapSummary?.account_cap ?? null;
  if (!risk || !policy) {
    return (
      <Panel title="자본과 한도" action={capAction}>
        {summaryCap ? (
          <Facts>
            <Fact label="계좌 총 한도"><Money value={summaryCap.max_account_capital_krw} /></Fact>
            <Fact label="배정 합계" hint="모든 활성 전략"><Money value={accountCapSummary?.total_active_allocated_krw ?? null} /></Fact>
            <Fact label="계좌 보류 자금"><Money value={summaryCap.account_held_funds_krw} /></Fact>
            <Fact label="일일 최대 손실"><Money value={summaryCap.max_account_daily_loss_krw} /></Fact>
          </Facts>
        ) : (
          <StatusGlyph kind="unknown" label="계좌 자본 상한이 아직 설정되지 않았습니다" />
        )}
      </Panel>
    );
  }
  const loss = risk.effective_loss;
  const effective = capital?.effective;
  const source = capital ? '자본 배정 기준 한도' : '세션 설정 기준 한도 · 자본 배정 기록 없음';
  return (
    <Panel title="자본과 한도" note={source} action={capAction}>
      {capital ? (
        <>
          <h3 className="text-caption font-semibold text-[var(--muted-foreground)] mb-1">자본</h3>
          <Facts>
            <Fact label="계좌 총 한도"><Money value={capital.accountCap?.maxCapital ?? summaryCap?.max_account_capital_krw} /></Fact>
            <Fact label="배정 합계" hint="모든 활성 전략"><Money value={capital.totalActiveAllocated ?? accountCapSummary?.total_active_allocated_krw} /></Fact>
            <Fact label={`${who} 배정`} hint={whoHint} hintTitle={whoTitle}><Money value={capital.allocated} /></Fact>
            <Fact label={`${who} 보유 자금`} hint={whoHint} hintTitle={whoTitle}><Money value={capital.strategyHeld} /></Fact>
            <Fact label={`${who} 미예약`} hint={whoHint} hintTitle={whoTitle}><Money value={capital.unreserved} /></Fact>
            <Fact label="계좌 보류 자금"><Money value={capital.accountCap?.heldFunds ?? summaryCap?.account_held_funds_krw} /></Fact>
          </Facts>
          {capital.validForNewRisk === false ? (
            <p className="mt-2 text-caption"><StatusGlyph kind="warn" label="이 배정으로는 새 위험을 열 수 없습니다" /></p>
          ) : null}
        </>
      ) : (
        <div className="space-y-2">
          {summaryCap ? (
            <Facts>
              <Fact label="계좌 총 한도"><Money value={summaryCap.max_account_capital_krw} /></Fact>
              <Fact label="배정 합계" hint="모든 활성 전략"><Money value={accountCapSummary?.total_active_allocated_krw ?? null} /></Fact>
              <Fact label="계좌 보류 자금"><Money value={summaryCap.account_held_funds_krw} /></Fact>
            </Facts>
          ) : null}
          <p className="text-body text-[var(--muted-foreground)]">
            이 세션에는 자본 배정 기록이 없습니다. 배정된 금액이 0원이라는 뜻이 아니라, 배정되지 않았다는 뜻입니다.
          </p>
        </div>
      )}
      <h3 className="text-caption font-semibold text-[var(--muted-foreground)] mt-3 mb-1">유효 한도</h3>
      <Facts>
        <Limit label="주문당" limit={effective?.perOrder ?? policy.max_order_notional_krw} />
        <Limit
          label="보유 노출 (현재 / 한도)"
          used={risk.risk.asset_exposure_krw}
          limit={effective?.exposure ?? policy.max_asset_exposure_krw}
        />
        <Limit
          label="일일 손실 (사용 / 한도)"
          used={loss.used_krw}
          limit={loss.limit_krw ?? effective?.accountDailyLoss ?? policy.max_daily_loss_krw}
        />
      </Facts>
      <p className="mt-1 text-caption text-[var(--meta)]">
        손실 기준 · {BASIS[loss.basis] ?? loss.basis}
        {loss.admission_blocked ? ' · 손실 기준을 확인하지 못해 새 진입이 막혀 있습니다' : ''}
      </p>
    </Panel>
  );
}

/** Two numbers only: what the account holds and what the strategy bought. Unknown stays unknown. */
export function HoldingsPanel({ holdings }: { holdings: LiveHoldingsFacts | null }) {
  const symbol = holdings?.symbol ?? '';
  return (
    <Panel title={symbol ? `${symbol} 보유` : '보유'}>
      {holdings ? (
        <>
          <Facts>
            <Fact label="계좌 보유 수량" hint="주문 잠금 포함"><Qty value={holdings.account_total_quantity} unit={symbol} /></Fact>
            <Fact label="전략이 산 수량"><Qty value={holdings.strategy_bought_quantity} unit={symbol} /></Fact>
          </Facts>
          {holdings.unavailable_reason ? (
            <p className="mt-2 text-caption text-[var(--meta)]">{holdings.unavailable_reason}</p>
          ) : null}
        </>
      ) : (
        <StatusGlyph kind="unknown" label="보유 수량을 읽지 못했습니다" />
      )}
    </Panel>
  );
}

/** What the projection holds: totals of acknowledged flows. It carries no per-flow list. */
export function FlowTotals({ flow }: { flow: AutomationExternalAccountFlowProjection | null }) {
  if (!flow) {
    return <StatusGlyph kind="unknown" label="외부 입출금 인정 내역을 읽지 못했습니다" />;
  }
  const auto = flow.last_auto_acknowledgement;
  return (
    <>
      <Facts>
        <Fact label="인정한 입금" hint="입금과 들어온 코인의 평가액"><Money value={flow.acknowledged_deposits_krw} /></Fact>
        <Fact label="인정한 출금" hint="출금과 나간 코인의 평가액"><Money value={flow.acknowledged_withdrawals_krw} /></Fact>
        <Fact label="순 인정 변동"><Money value={flow.acknowledged_flow_krw} signed /></Fact>
        <Fact label="인정 횟수"><span>{flow.acknowledgement_count}건</span></Fact>
      </Facts>
      {auto ? (
        <p className="mt-2 text-caption text-[var(--muted-foreground)]">
          최근 자동 인정 입금 <Money value={auto.amount_krw} /> · 계좌 읽기 <Clock iso={auto.observed_at_utc} />
        </p>
      ) : null}
    </>
  );
}
