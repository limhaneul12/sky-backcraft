import { useMemo, useState } from 'react';
import type { McpDesktopClient } from '@/lib/api';
import { OperatorCommandDialog } from '@/components/OperatorCommandDialog';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import type {
  AutomationAccountCapitalSummaryView,
  AutomationAdoptionWriteResponse,
  AutomationApprovalEvidenceStatus,
  AutomationRejectedAdoptionRequestItem,
} from '@/lib/contracts';
import { formatClock, parseDecimal } from '@/lib/decimal';
import { intervalLabel } from '@/lib/liveops/labels';
import { Money, Panel } from './AccountPanels';
import { classifyMcpGovernanceError } from './AccountCapDialog';

const BUTTON =
  'h-7 px-3 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] disabled:opacity-40 disabled:hover:border-[var(--border-strong)]';

const EVIDENCE_ROWS: ReadonlyArray<{
  key: keyof AutomationRejectedAdoptionRequestItem['local_evidence'];
  label: string;
}> = [
  { key: 'policy_revision', label: '정책 리비전' },
  { key: 'dataset', label: '데이터셋' },
  { key: 'in_sample_run', label: '표본 내 실행' },
  { key: 'out_of_sample_run', label: '표본 외 실행' },
  { key: 'research_suite', label: '연구 묶음' },
  { key: 'paper_session', label: '모의 세션' },
];

function evidenceBadge(status: AutomationApprovalEvidenceStatus): {
  kind: 'ok' | 'warn' | 'off';
  label: string;
} {
  switch (status) {
    case 'VERIFIED_LOCAL':
      return { kind: 'ok', label: '이 서버 검증됨' };
    case 'EXTERNAL_REFERENCE':
      return { kind: 'warn', label: '외부 참조' };
    case 'NOT_PROVIDED':
      return { kind: 'off', label: '미제출' };
  }
}

function normalizeAmount(raw: string): string {
  return raw.replace(/[\s,]/g, '');
}

/** Pending `DESKTOP_APPROVAL_REQUIRED` strategy approvals awaiting desktop owner review. */
export function PendingApprovalsPanel({
  items,
  onReview,
}: {
  items: AutomationRejectedAdoptionRequestItem[];
  onReview: (item: AutomationRejectedAdoptionRequestItem) => void;
}) {
  if (items.length === 0) return null;
  return (
    <Panel
      title="데스크톱 확인이 필요한 전략 승인"
      note="자율 시험 한도(자본 100,000원 · 손절 손실 20,000원)를 넘어 데스크톱 확인이 필요합니다"
    >
      <ul className="space-y-2" data-testid="pending-approvals">
        {items.map((item) => (
          <li
            key={item.request_id}
            className="flex flex-wrap items-center gap-x-4 gap-y-1.5 py-1 border-b last:border-b-0 border-[var(--border)]"
          >
            <span className="font-semibold num">
              {item.approval.market} · {intervalLabel(item.approval.decision_interval)}
            </span>
            <span className="text-caption text-[var(--muted-foreground)] num">
              자본 <Money value={item.approval.approved_capital_krw} /> · 손절 최대 손실{' '}
              {item.max_stop_loss_krw ? (
                <Money value={item.max_stop_loss_krw} />
              ) : (
                <span className="text-[var(--error)]">손절 미설정</span>
              )}
            </span>
            <span className="text-caption text-[var(--meta)] num">
              만료 {formatClock(item.approval.valid_until_utc, { zone: true })}
            </span>
            <span className="num text-caption text-[var(--meta)] select-all">
              {item.approval_id}
            </span>
            <button
              type="button"
              className={`${BUTTON} ml-auto`}
              onClick={() => onReview(item)}
            >
              승인 검토…
            </button>
          </li>
        ))}
      </ul>
    </Panel>
  );
}

export function ApprovalConfirmDialog({
  client,
  item,
  accountCapitalSummary,
  onApproved,
  onClose,
}: {
  client: McpDesktopClient;
  item: AutomationRejectedAdoptionRequestItem;
  accountCapitalSummary: AutomationAccountCapitalSummaryView | null;
  onApproved: (response: AutomationAdoptionWriteResponse) => void;
  onClose: () => void;
}) {
  const [typedCapital, setTypedCapital] = useState('');
  const approval = item.approval;
  const stopBps = approval.approved_risk.hard_stop_loss_bps ?? null;

  const blockerText = useMemo(() => {
    if (!item.require_local_evidence) {
      return '로컬 증거 확인(require_local_evidence)이 꺼져 있는 요청은 데스크톱에서 등록할 수 없습니다. 로컬 증거 확인을 켠 요청만 확인하실 수 있습니다.';
    }
    if (stopBps === null) {
      return '하드 스탑로스(hard_stop_loss_bps)가 설정되지 않은 요청은 등록할 수 없습니다.';
    }
    return null;
  }, [item.require_local_evidence, stopBps]);

  const capitalMatches = useMemo(() => {
    const expected = parseDecimal(approval.approved_capital_krw);
    const typed = parseDecimal(normalizeAmount(typedCapital));
    return expected !== null && typed !== null && typed.equals(expected);
  }, [approval.approved_capital_krw, typedCapital]);

  const remainingCapAfter = useMemo(() => {
    const cap = accountCapitalSummary?.account_cap;
    if (!cap) return null;
    const maxCap = parseDecimal(cap.max_account_capital_krw);
    const active = parseDecimal(accountCapitalSummary.total_active_allocated_krw);
    const held = parseDecimal(cap.account_held_funds_krw);
    const req = parseDecimal(approval.approved_capital_krw);
    if (!maxCap || !active || !held || !req) return null;
    return maxCap.minus(active).minus(held).minus(req);
  }, [accountCapitalSummary, approval.approved_capital_krw]);

  const canConfirm = blockerText === null && capitalMatches;

  return (
    <OperatorCommandDialog
      title="전략 승인 확인 · 데스크톱 등록"
      description="자율 시험 한도를 넘어 보류된 승인입니다. 아래 여섯 항목을 확인하고 승인 자본을 다시 입력하십시오."
      irreversible="등록된 전략 승인은 불변 기록으로 저장됩니다."
      confirmLabel="승인 등록"
      idPrefix="desktop-approval"
      askReason={false}
      confirmDisabled={!canConfirm}
      classify={classifyMcpGovernanceError}
      facts={
        <div className="space-y-2" data-testid="approval-confirm-dialog">
          <dl className="grid grid-cols-1 sm:grid-cols-2 gap-x-4 gap-y-1.5 rounded border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-2 text-body">
            <div>
              <dt className="text-caption text-[var(--muted-foreground)]">1. 승인 자본</dt>
              <dd className="num font-semibold" data-testid="approval-fact-capital">
                <Money value={approval.approved_capital_krw} />
              </dd>
            </div>
            <div>
              <dt className="text-caption text-[var(--muted-foreground)]">2. 손절 기준 최대 손실액</dt>
              <dd className="num font-semibold" data-testid="approval-fact-max-loss">
                {item.max_stop_loss_krw && stopBps !== null ? (
                  <>
                    <Money value={item.max_stop_loss_krw} />{' '}
                    <span className="text-caption font-normal text-[var(--muted-foreground)]">
                      ({stopBps} bp · {(stopBps / 100).toFixed(2)}%)
                    </span>
                  </>
                ) : (
                  <span className="text-[var(--error)]">손절 미설정</span>
                )}
              </dd>
            </div>
            <div>
              <dt className="text-caption text-[var(--muted-foreground)]">3. 유효 기간 (만료일)</dt>
              <dd className="num text-caption font-semibold" data-testid="approval-fact-validity">
                {formatClock(approval.valid_from_utc, { zone: true })} ~{' '}
                {formatClock(approval.valid_until_utc, { zone: true })}
              </dd>
            </div>
            <div>
              <dt className="text-caption text-[var(--muted-foreground)]">4. 종목과 결정 주기</dt>
              <dd className="num font-semibold" data-testid="approval-fact-market">
                {approval.market} · {intervalLabel(approval.decision_interval)}{' '}
                <span className="text-caption font-normal text-[var(--meta)] select-all">
                  ({approval.policy_ref.policy_id}:{approval.policy_ref.revision_id})
                </span>
              </dd>
            </div>
          </dl>

          <div className="rounded border border-[var(--border)] px-2.5 py-1.5 space-y-1" data-testid="approval-fact-evidence">
            <h3 className="text-caption font-semibold text-[var(--muted-foreground)]">
              5. 인용한 증거가 이 서버에 있는지
            </h3>
            <ul className="grid grid-cols-1 sm:grid-cols-2 gap-x-4 gap-y-1 text-caption">
              {EVIDENCE_ROWS.map((row) => {
                const badge = evidenceBadge(item.local_evidence[row.key]);
                return (
                  <li key={row.key} className="flex items-center justify-between gap-2 min-w-0">
                    <span className="text-[var(--muted-foreground)] whitespace-nowrap shrink-0">
                      {row.label}
                    </span>
                    <StatusGlyph kind={badge.kind} label={badge.label} className="shrink-0" />
                  </li>
                );
              })}
            </ul>
          </div>

          <div
            className="rounded border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-1.5 text-body"
            data-testid="approval-fact-remaining-cap"
          >
            <div className="flex flex-wrap items-baseline justify-between gap-x-3 gap-y-0.5">
              <span className="text-caption text-[var(--muted-foreground)]">
                6. 등록 뒤 남는 계좌 상한 여유
              </span>
              <span className="num font-semibold">
                {remainingCapAfter !== null ? (
                  <Money value={remainingCapAfter.toFixed()} signed />
                ) : (
                  <span className="text-caption font-normal text-[var(--muted-foreground)]">
                    계좌 상한 미설정
                  </span>
                )}
              </span>
            </div>
            {remainingCapAfter !== null && remainingCapAfter.isNegative() ? (
              <p className="text-caption text-[var(--warn)] mt-0.5">
                현재 계좌 자본 상한을 초과합니다. 실제 배분 전 계좌 상한 조정이 필요합니다.
              </p>
            ) : remainingCapAfter === null ? (
              <p className="text-caption text-[var(--muted-foreground)] mt-0.5">
                배분 전에 계좌 자본 상한을 먼저 설정하십시오.
              </p>
            ) : null}
          </div>

          {approval.review_note ? (
            <div
              className="rounded border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-1.5 space-y-0.5"
              data-testid="agent-review-note"
            >
              <p className="text-caption font-semibold text-[var(--muted-foreground)]">
                에이전트가 쓴 글
              </p>
              <p className="text-caption whitespace-pre-wrap break-words">{approval.review_note}</p>
            </div>
          ) : null}

          {blockerText ? (
            <div
              role="alert"
              data-testid="approval-blocker"
              className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-2.5 py-1.5"
            >
              <StatusGlyph kind="error" label={blockerText} className="font-semibold [&>span:last-child]:whitespace-normal" />
            </div>
          ) : (
            <label className="block space-y-1">
              <span className="block text-caption font-semibold">
                승인 자본 금액을 직접 다시 입력해 주십시오 (예: {approval.approved_capital_krw})
              </span>
              <input
                type="text"
                inputMode="decimal"
                data-testid="confirm-capital-input"
                value={typedCapital}
                placeholder={approval.approved_capital_krw}
                onChange={(event) => setTypedCapital(event.target.value)}
                className="control-field num w-full px-2 py-1"
              />
            </label>
          )}
        </div>
      }
      prepare={async () => {
        if (blockerText) return { ok: false as const, text: blockerText };
        if (!capitalMatches) {
          return {
            ok: false as const,
            text: `승인 자본 금액(${approval.approved_capital_krw})을 정확히 다시 입력해 주십시오.`,
          };
        }
        return {
          ok: true as const,
          body: {
            approval,
            require_local_evidence: true,
          },
        };
      }}
      send={({ reason: _reason, ...payload }) => client.registerAdoptionApproval(payload)}
      renderDone={(response) => (
        <div data-testid="approval-confirm-done" className="space-y-1">
          <StatusGlyph
            kind="ok"
            label={
              response.receipt.outcome === 'REPLAYED'
                ? '이미 등록된 전략 승인입니다.'
                : '전략 승인을 등록했습니다.'
            }
            className="font-semibold"
          />
          <p className="text-caption text-[var(--muted-foreground)] num select-all">
            {item.approval_id}
          </p>
        </div>
      )}
      onDone={onApproved}
      onClose={onClose}
    />
  );
}
