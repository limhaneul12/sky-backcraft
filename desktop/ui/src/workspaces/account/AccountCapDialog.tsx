import { useMemo, useState } from 'react';
import { McpToolError, type McpDesktopClient } from '@/lib/api';
import { OperatorCommandDialog } from '@/components/OperatorCommandDialog';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import type {
  AutomationAccountCapitalCapView,
  AutomationAccountCapitalSummaryView,
  AutomationCapitalWriteResponse,
} from '@/lib/contracts';
import { parseDecimal } from '@/lib/decimal';
import type { CommandFailure } from '@/lib/liveops/operatorCommands';
import { Money } from './AccountPanels';

export function classifyMcpGovernanceError(error: unknown): CommandFailure {
  if (error instanceof McpToolError) {
    const payload =
      error.payload && typeof error.payload === 'object' ? (error.payload as Record<string, unknown>) : null;
    const hint =
      payload?.hint && typeof payload.hint === 'object' ? (payload.hint as Record<string, unknown>) : null;
    const code =
      (typeof hint?.reason_code === 'string' && hint.reason_code) ||
      (typeof hint?.error_code === 'string' && hint.error_code) ||
      (typeof payload?.error_code === 'string' && payload.error_code) ||
      error.code;
    const isTransportFailure =
      code === 'NETWORK_ERROR' || code === 'TIMEOUT' || code === 'EMPTY_SSE_FRAME' || code === 'MCP_ERROR';
    if (!isTransportFailure) {
      return {
        kind: 'refused',
        code,
        text: error.message || '서버가 요청을 거절했습니다. 입력값과 현재 계좌 상태를 확인하십시오.',
        known: true,
      };
    }
    return { kind: 'unknown', code };
  }
  return { kind: 'unknown', code: null };
}

interface CapFieldValues {
  max_account_capital_krw: string;
  max_account_order_notional_krw: string;
  max_account_daily_notional_krw: string;
  max_account_asset_exposure_krw: string;
  max_account_daily_loss_krw: string;
  account_held_funds_krw: string;
}

const CAP_FIELDS: ReadonlyArray<{
  key: keyof CapFieldValues;
  label: string;
  hint: string;
  allowZero?: boolean;
}> = [
  {
    key: 'max_account_capital_krw',
    label: '계좌 총 자본 상한 (KRW)',
    hint: '활성 전략 배분 합계 + 계좌 보류 자금의 절대 상한입니다.',
  },
  {
    key: 'max_account_order_notional_krw',
    label: '주문당 최대 금액 (KRW)',
    hint: '전략 단일 주문 금액의 상한입니다.',
  },
  {
    key: 'max_account_daily_notional_krw',
    label: '일일 최대 거래대금 (KRW)',
    hint: '계좌 하루 누적 거래대금 상한입니다.',
  },
  {
    key: 'max_account_asset_exposure_krw',
    label: '종목당 최대 보유 노출 (KRW)',
    hint: '한 종목에 동시에 보유할 수 있는 최대 평가액입니다.',
  },
  {
    key: 'max_account_daily_loss_krw',
    label: '일일 최대 손실 한도 (KRW)',
    hint: '계좌 하루 허용 손실 한도입니다.',
  },
  {
    key: 'account_held_funds_krw',
    label: '계좌 보류 자금 (KRW)',
    hint: '전략에 배분하지 않고 계좌에 남겨 둘 예비 원화입니다 (0 이상).',
    allowZero: true,
  },
];

function initialFields(cap: AutomationAccountCapitalCapView | null | undefined): CapFieldValues {
  return {
    max_account_capital_krw: cap?.max_account_capital_krw ?? '',
    max_account_order_notional_krw: cap?.max_account_order_notional_krw ?? '',
    max_account_daily_notional_krw: cap?.max_account_daily_notional_krw ?? '',
    max_account_asset_exposure_krw: cap?.max_account_asset_exposure_krw ?? '',
    max_account_daily_loss_krw: cap?.max_account_daily_loss_krw ?? '',
    account_held_funds_krw: cap?.account_held_funds_krw ?? '0',
  };
}

function normalizeNumericInput(raw: string): string {
  return raw.replace(/[\s,]/g, '');
}

export function AccountCapDialog({
  client,
  accountIdentity,
  summary,
  onSaved,
  onClose,
}: {
  client: McpDesktopClient;
  accountIdentity: string;
  summary: AutomationAccountCapitalSummaryView | null;
  onSaved: (response: AutomationCapitalWriteResponse) => void;
  onClose: () => void;
}) {
  const currentCap = summary?.account_cap ?? null;
  const [values, setValues] = useState<CapFieldValues>(() => initialFields(currentCap));
  const [note, setNote] = useState(currentCap?.operator_note ?? '');

  const validationError = useMemo(() => {
    for (const field of CAP_FIELDS) {
      const normalized = normalizeNumericInput(values[field.key]);
      const parsed = parseDecimal(normalized);
      if (parsed === null) {
        return `${field.label}에 올바른 숫자를 입력해 주십시오.`;
      }
      if (field.allowZero ? parsed.isNegative() : parsed.lte(0)) {
        return field.allowZero
          ? `${field.label}은(는) 0 이상이어야 합니다.`
          : `${field.label}은(는) 0보다 커야 합니다.`;
      }
    }
    const maxCap = parseDecimal(normalizeNumericInput(values.max_account_capital_krw));
    const held = parseDecimal(normalizeNumericInput(values.account_held_funds_krw));
    if (maxCap && held && held.gt(maxCap)) {
      return '계좌 보류 자금은 계좌 총 자본 상한을 넘을 수 없습니다.';
    }
    return null;
  }, [values]);

  return (
    <OperatorCommandDialog
      title="계좌 자본 상한 설정"
      description="실거래 계좌의 총 자본 상한과 리스크 한도 여섯 가지를 저장합니다. 에이전트는 이 상한을 스스로 만들거나 올릴 수 없습니다."
      irreversible="이 값이 에이전트가 동시에 배분해 운용할 수 있는 실제 계좌 한도가 됩니다. 저장 후에도 데스크톱에서 언제든지 다시 변경할 수 있습니다."
      confirmLabel="계좌 자본 상한 저장"
      idPrefix="account-cap"
      askReason={false}
      confirmDisabled={validationError !== null}
      classify={classifyMcpGovernanceError}
      facts={
        <div className="space-y-3" data-testid="account-cap-dialog">
          <div className="rounded border border-[var(--border)] bg-[var(--surface-2)] px-3 py-2 text-caption space-y-1">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-[var(--muted-foreground)]">대상 계좌</span>
              <span className="num select-all font-medium">{accountIdentity}</span>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-[var(--muted-foreground)]">현재 상한 버전</span>
              <span className="num font-medium">
                {currentCap ? `v${currentCap.version}` : '미설정 (최초 등록)'}
              </span>
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <span className="text-[var(--muted-foreground)]">현재 활성 전략 배분 합계</span>
              <span className="num font-medium">
                <Money value={summary?.total_active_allocated_krw ?? null} />
              </span>
            </div>
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            {CAP_FIELDS.map((field) => (
              <label key={field.key} className="block space-y-1">
                <span className="block text-caption font-semibold">{field.label}</span>
                <input
                  type="text"
                  inputMode="decimal"
                  name={field.key}
                  data-testid={`cap-input-${field.key}`}
                  value={values[field.key]}
                  placeholder={field.allowZero ? '0' : '예: 100000'}
                  onChange={(event) =>
                    setValues((prev) => ({ ...prev, [field.key]: event.target.value }))
                  }
                  className="control-field num w-full px-2 py-1.5"
                />
                <span className="block text-caption text-[var(--meta)]">{field.hint}</span>
              </label>
            ))}
          </div>

          <label className="block space-y-1">
            <span className="block text-caption font-semibold">운영 메모 (선택 · 기록에 남습니다)</span>
            <input
              type="text"
              maxLength={256}
              data-testid="cap-input-operator-note"
              value={note}
              placeholder="예: 초기 소액 운용 상한 설정"
              onChange={(event) => setNote(event.target.value)}
              className="control-field w-full px-2 py-1.5"
            />
          </label>

          {validationError ? (
            <p className="text-caption" data-testid="cap-validation-error">
              <StatusGlyph kind="warn" label={validationError} />
            </p>
          ) : null}
        </div>
      }
      prepare={async () => {
        if (validationError) return { ok: false as const, text: validationError };
        const latest = await client.accountCapitalCap(accountIdentity, 'LIVE');
        const expectedVersion = latest.account_cap?.version ?? 0;
        const trimmedNote = note.trim();
        return {
          ok: true as const,
          body: {
            account_identity: accountIdentity,
            mode: 'LIVE' as const,
            expected_version: expectedVersion,
            max_account_capital_krw: normalizeNumericInput(values.max_account_capital_krw),
            max_account_order_notional_krw: normalizeNumericInput(
              values.max_account_order_notional_krw,
            ),
            max_account_daily_notional_krw: normalizeNumericInput(
              values.max_account_daily_notional_krw,
            ),
            max_account_asset_exposure_krw: normalizeNumericInput(
              values.max_account_asset_exposure_krw,
            ),
            max_account_daily_loss_krw: normalizeNumericInput(values.max_account_daily_loss_krw),
            account_held_funds_krw: normalizeNumericInput(values.account_held_funds_krw),
            operator_note: trimmedNote === '' ? null : trimmedNote,
          },
        };
      }}
      send={({ reason: _reason, ...payload }) => client.setAccountCapitalCap(payload)}
      renderDone={(response) => (
        <div data-testid="account-cap-done" className="space-y-1.5">
          <StatusGlyph
            kind="ok"
            label={`계좌 자본 상한을 저장했습니다 (v${response.receipt.version}).`}
            className="font-semibold"
          />
          {response.account_cap ? (
            <p className="text-caption text-[var(--muted-foreground)] num">
              계좌 총 자본 상한 <Money value={response.account_cap.max_account_capital_krw} /> · 보류 자금{' '}
              <Money value={response.account_cap.account_held_funds_krw} />
            </p>
          ) : null}
        </div>
      )}
      onDone={onSaved}
      onClose={onClose}
    />
  );
}
