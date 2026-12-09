import { useState } from 'react';
import { Check, Copy, FileJson2, ShieldCheck } from 'lucide-react';
import { useWorkbench, type EvidenceDecisionData } from '@/state/workbench';
import { CopyableChip, StatusBadge } from './ui/Primitives';
import { MASKED_PLACEHOLDER } from '@/lib/decimal';

const SECTION = 'space-y-1.5 pt-2 border-t border-[var(--border)]';
const SECTION_TITLE = 'text-caption font-medium text-[var(--muted-foreground)]';
const RAW_BLOCK =
  'p-2 rounded bg-[var(--background)] border border-[var(--border)] num text-caption leading-relaxed select-text whitespace-pre-wrap break-all max-h-48 overflow-auto scroll-thin';

/** Raw identifiers, enum values and paths of one decision. They appear only in this panel. */
function DecisionSections({ decision }: { decision: EvidenceDecisionData }) {
  const { conditionMappings, rawOutcomes, rawEvidences, policyRevision, identification } = decision;
  const { conditions: outcomeRows, ...outcomeSummary } = rawOutcomes;
  return (
    <>
      <section aria-label="표시 이름 ↔ 조건 원문" className={SECTION}>
        <h3 className={SECTION_TITLE}>표시 이름 ↔ 조건 원문</h3>
        {conditionMappings.length === 0 ? (
          <p className="text-caption text-[var(--muted-foreground)]">조건 기록 없음</p>
        ) : (
          <dl className="space-y-1 text-caption">
            {conditionMappings.map((row, index) => (
              <div key={`${row.astPath}-${index}`}>
                <dt>
                  {row.displayName}
                  <span className="text-[var(--muted-foreground)]"> · {row.roleLabel}</span>
                </dt>
                <dd className="num break-all select-text text-[var(--muted-foreground)]">{row.astPath}</dd>
              </div>
            ))}
          </dl>
        )}
      </section>

      <section aria-label="판정 원문" className={SECTION}>
        <h3 className={SECTION_TITLE}>판정 원문</h3>
        <pre className={RAW_BLOCK}>
          {[
            ...Object.entries(outcomeSummary).map(([key, value]) => `${key}: ${value ?? '—'}`),
            ...outcomeRows.map(
              (row) =>
                `${row.astPath}: ${row.outcome.status}${'reason' in row.outcome ? ` (${row.outcome.reason})` : ''}`,
            ),
          ].join('\n')}
        </pre>
      </section>

      <section aria-label="근거 원문" className={SECTION}>
        <h3 className={SECTION_TITLE}>근거 원문</h3>
        <pre className={RAW_BLOCK}>
          {[
            ...rawEvidences.conditions.map((row) => `${row.astPath}: ${JSON.stringify(row.evidence)}`),
            ...rawEvidences.reasons.map((reason) => `${reason.stage}/${reason.code}: ${reason.label_ko}`),
          ].join('\n') || '근거 없음'}
        </pre>
      </section>

      <section aria-label="정책 리비전" className={SECTION}>
        <h3 className={SECTION_TITLE}>정책 리비전</h3>
        {policyRevision.reference ? (
          <dl className="space-y-1 text-caption">
            {Object.entries(policyRevision.reference).map(([key, value]) => (
              <div key={key} className="flex items-center justify-between gap-2">
                <dt className="text-[var(--muted-foreground)] shrink-0">{key}</dt>
                <dd>
                  <CopyableChip value={String(value)} truncateChars={16} />
                </dd>
              </div>
            ))}
          </dl>
        ) : (
          <p className="text-caption text-[var(--muted-foreground)]">리비전 참조 없음</p>
        )}
        {policyRevision.revision ? (
          <details className="text-caption">
            <summary className="cursor-pointer">정책 정의 원문</summary>
            <pre className={RAW_BLOCK}>{JSON.stringify(policyRevision.revision, null, 2)}</pre>
          </details>
        ) : null}
      </section>

      <section aria-label="판단 식별" className={SECTION}>
        <h3 className={SECTION_TITLE}>판단 식별</h3>
        <dl className="space-y-1 text-caption">
          {Object.entries(identification).map(([key, value]) => (
            <div key={key} className="flex items-center justify-between gap-2">
              <dt className="text-[var(--muted-foreground)] shrink-0">{key}</dt>
              <dd>{value ? <CopyableChip value={value} truncateChars={20} /> : '—'}</dd>
            </div>
          ))}
        </dl>
      </section>
    </>
  );
}

export function EvidenceInspector() {
  const { inspectorOpen, evidence, balanceMasked } = useWorkbench();
  const [copiedJson, setCopiedJson] = useState(false);

  if (!inspectorOpen) {
    return null;
  }

  const jsonText = evidence ? JSON.stringify(evidence.rawJson, null, 2) : '';

  const handleCopyJson = async () => {
    if (!jsonText) return;
    try {
      await navigator.clipboard.writeText(jsonText);
      setCopiedJson(true);
      setTimeout(() => setCopiedJson(false), 1500);
    } catch {
      // Clipboard unavailable
    }
  };

  return (
    <aside
      aria-label="상세 원문 보기"
      className="w-72 shrink-0 bg-[var(--card)] border-l border-[var(--border)] flex flex-col overflow-hidden text-caption"
    >
      <div className="shrink-0 px-3 py-2 border-b border-[var(--border)] bg-[var(--content)] flex items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
          <FileJson2 className="w-3.5 h-3.5 text-[var(--primary)]" strokeWidth={1.6} />
          <span>상세 원문 보기 (⌘I)</span>
        </div>
        <StatusBadge tone="muted">{evidence?.kind ?? '선택 없음'}</StatusBadge>
      </div>

      {!evidence ? (
        <div className="flex-1 p-4 text-[var(--muted-foreground)] leading-relaxed space-y-2">
          <p>
            전략, 백테스트, 모의투자 또는 실투자 항목을 선택하면 상세 메타데이터와 원본 JSON을
            확인할 수 있습니다.
          </p>
          <p className="text-caption num">단축키: ⌘I (열기/닫기)</p>
        </div>
      ) : (
        <div className="flex-1 overflow-y-auto scroll-thin p-3 space-y-3">
          <div className="space-y-0.5">
            <div className="font-semibold text-[var(--foreground)] break-words">{evidence.title}</div>
            {evidence.subtitle ? (
              <div className="text-caption text-[var(--muted-foreground)] num break-all">
                {evidence.subtitle}
              </div>
            ) : null}
          </div>

          {evidence.decision ? <DecisionSections decision={evidence.decision} /> : null}

          {evidence.f08Status ? (
            <details className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] overflow-hidden min-w-0">
              <summary className="flex items-center justify-between gap-2 cursor-pointer select-none list-none">
                <span className="flex items-center gap-1 text-[var(--muted-foreground)] shrink-0">
                  <ShieldCheck className="w-3.5 h-3.5" strokeWidth={1.6} />
                  <span>회계 일관성 점검</span>
                </span>
                <StatusBadge
                  tone={
                    evidence.f08Status.status === 'PASS'
                      ? 'ok'
                      : evidence.f08Status.status === 'FAIL'
                        ? 'err'
                        : 'muted'
                  }
                >
                  {evidence.f08Status.status === 'PASS'
                    ? '정상'
                    : evidence.f08Status.status === 'FAIL'
                      ? '이상'
                      : evidence.f08Status.status}
                </StatusBadge>
              </summary>
              <div className="mt-2 pt-2 border-t border-[var(--border)] text-caption text-[var(--muted-foreground)] leading-snug break-all">
                {evidence.f08Status.detail ?? '원장 회계 일관성 검증 결과입니다.'}
              </div>
            </details>
          ) : null}

          {evidence.immutableIds && evidence.immutableIds.length > 0 ? (
            <div className="space-y-1.5">
              <div className="text-caption font-medium text-[var(--muted-foreground)]">불변 식별자</div>
              <div className="space-y-1">
                {evidence.immutableIds.map((item) => (
                  <div
                    key={`${item.label}-${item.value}`}
                    className="flex items-center justify-between gap-2 text-caption"
                  >
                    <span className="text-[var(--muted-foreground)] shrink-0">{item.label}</span>
                    <CopyableChip value={item.value} truncateChars={20} />
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          {evidence.digests && evidence.digests.length > 0 ? (
            <div className="space-y-1.5 pt-2 border-t border-[var(--border)]">
              <div className="text-caption font-medium text-[var(--muted-foreground)]">
                SHA-256 다이제스트
              </div>
              <div className="space-y-1">
                {evidence.digests.map((item) => (
                  <div
                    key={`${item.label}-${item.value}`}
                    className="flex items-center justify-between gap-2 text-caption"
                  >
                    <span className="text-[var(--muted-foreground)] shrink-0">{item.label}</span>
                    <CopyableChip value={item.value} truncateChars={16} />
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          {evidence.costBreakdown && evidence.costBreakdown.length > 0 ? (
            <div className="space-y-1 pt-2 border-t border-[var(--border)]">
              <div className="text-caption font-medium text-[var(--muted-foreground)]">비용 · 회계</div>
              <div className="p-2 rounded bg-[var(--background)] border border-[var(--border)] space-y-1 text-caption">
                {evidence.costBreakdown.map((row) => (
                  <div key={row.label} className="flex items-center justify-between gap-2">
                    <span className="text-[var(--muted-foreground)]">{row.label}</span>
                    <span className="num text-[var(--foreground)]">
                      {row.masked && balanceMasked ? MASKED_PLACEHOLDER : row.value}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          ) : null}

          <div className="pt-2 border-t border-[var(--border)] space-y-1.5">
            <div className="flex items-center justify-between">
              <span className="text-caption font-medium text-[var(--muted-foreground)]">원본 JSON</span>
              <button
                type="button"
                onClick={() => void handleCopyJson()}
                className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] text-caption"
              >
                {copiedJson ? (
                  <>
                    <Check className="w-3 h-3 text-[var(--success)]" strokeWidth={1.75} />
                    <span>복사됨</span>
                  </>
                ) : (
                  <>
                    <Copy className="w-3 h-3" strokeWidth={1.5} />
                    <span>JSON 복사</span>
                  </>
                )}
              </button>
            </div>
            <pre className="p-2.5 rounded bg-[var(--background)] border border-[var(--border)] num text-caption leading-relaxed overflow-x-auto max-h-72 scroll-thin select-text whitespace-pre-wrap break-all">
              {jsonText}
            </pre>
          </div>
        </div>
      )}
    </aside>
  );
}
