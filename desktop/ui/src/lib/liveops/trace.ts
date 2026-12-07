import type {
  PolicyConditionOutcome,
  PolicyConditionReason,
  PolicyConditionRole,
  PolicyConditionTraceRow,
  ResolvedConditionRowDto,
} from '@/lib/contracts';

export type NormalizedOutcomeTone = 'ok' | 'err' | 'muted' | 'warn';

export interface NormalizedOutcome {
  status: PolicyConditionOutcome['status'];
  reason: PolicyConditionReason | null;
  label: string;
  detailLabel: string;
  tone: NormalizedOutcomeTone;
  isShortCircuited: boolean;
}

export interface FormattedEvidence {
  text: string;
  srText: string;
  kindLabel: string;
}

export interface ConditionRowModel {
  astPath: string;
  tier: 1 | 2;
  role: PolicyConditionRole;
  roleLabel: string;
  displayName: string;
  /** Present only for Tier 1 rows; null for Tier 2 fallback rows. */
  expression: string | null;
  outcome: NormalizedOutcome;
  evidence: FormattedEvidence;
  rawTrace: PolicyConditionTraceRow;
}

/**
 * Thin UI presentation adapter mapping a backend-resolved condition row DTO
 * (`POST /desktop/ui/live-ops-bundle`) into the view model consumed by
 * `DecisionDetail` and `EvidenceInspector`.
 */
export function adaptResolvedConditionRow(dto: ResolvedConditionRowDto): ConditionRowModel {
  return {
    astPath: dto.ast_path,
    tier: dto.tier,
    role: dto.role,
    roleLabel: dto.role_label,
    displayName: dto.display_name,
    expression: dto.tier === 1 && dto.expression ? dto.expression : null,
    outcome: {
      status: dto.outcome.status,
      reason: dto.outcome.reason,
      label: dto.outcome.label,
      detailLabel: dto.outcome.detail_label,
      tone: dto.outcome.tone,
      isShortCircuited: dto.outcome.is_short_circuited,
    },
    evidence: dto.evidence
      ? {
          text: dto.evidence.text,
          srText: dto.evidence.sr_text,
          kindLabel: dto.evidence.kind_label,
        }
      : {
          text: '—',
          srText: dto.outcome.is_short_circuited ? '평가 안 함, 앞 조건에서 결정' : '근거 값 없음',
          kindLabel: '근거 없음',
        },
    rawTrace: dto.raw_trace,
  };
}

export function adaptResolvedConditions(
  rows: readonly ResolvedConditionRowDto[] | null | undefined,
): ConditionRowModel[] {
  if (!rows || rows.length === 0) {
    return [];
  }
  return rows.map(adaptResolvedConditionRow);
}
