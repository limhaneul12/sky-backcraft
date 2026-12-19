import type {
  BoolExpr,
  NumericExpr,
  PolicyIndicator,
  PolicyRule,
  PolicyTarget,
} from '@/lib/contracts';

/** Terms an owner reads in a rule; any other op prints as its own code rather than a guess. */
const TERM_KO: Record<string, string> = {
  ACTUAL_WEIGHT: '현재 비중',
  ACTUAL_QTY: '보유 수량',
  HELD_BARS: '보유 봉 수',
  HELD_SECONDS: '보유 초',
  ENTRY_PRICE: '진입가',
  AVG_ENTRY_PRICE: '평균 진입가',
  UNREALIZED_RETURN_BPS: '미실현 수익률(bp)',
  TRAILING_DRAWDOWN_BPS: '고점 대비 낙폭(bp)',
  COST_RETURN_BPS: '비용 반영 수익률(bp)',
  NET_UNREALIZED_PNL_KRW: '순 미실현 손익(원)',
  LAST_FILL_PRICE: '마지막 체결가',
};

const COMPARE_SYMBOL = { GT: '>', GTE: '≥', LT: '<', LTE: '≤', EQ: '=' } as const;
const BINARY_SYMBOL = { ADD: '+', SUB: '−', MUL: '×', DIV: '÷' } as const;

export function describeIndicator(item: PolicyIndicator): string {
  const k = item.indicator;
  const args = Object.entries(k)
    .filter(([key]) => key !== 'kind')
    .map(([, value]) => String(value));
  const interval = item.source_interval ? ` @${item.source_interval}` : '';
  return `${k.kind}${args.length > 0 ? `(${args.join(', ')})` : ''}${interval}`;
}

export function describeNumeric(expr: NumericExpr, indicators: ReadonlyMap<string, string>): string {
  const sub = (e: NumericExpr) => describeNumeric(e, indicators);
  switch (expr.op) {
    case 'CONSTANT':
      return String(expr.value);
    case 'INDICATOR':
      return indicators.get(expr.id) ?? expr.id;
    case 'STATE':
      return `상태 ${expr.id}`;
    case 'ADD':
    case 'SUB':
    case 'MUL':
    case 'DIV':
      return `(${sub(expr.left)} ${BINARY_SYMBOL[expr.op]} ${sub(expr.right)})`;
    case 'MIN':
    case 'MAX':
      return `${expr.op === 'MIN' ? '최소' : '최대'}(${sub(expr.left)}, ${sub(expr.right)})`;
    case 'ABS':
      return `|${sub(expr.value)}|`;
    case 'CLAMP':
      return `범위(${sub(expr.value)}, ${sub(expr.min)}, ${sub(expr.max)})`;
    case 'IF':
      return `(${describeBool(expr.condition, indicators)} 이면 ${sub(expr.then_value)}, 아니면 ${sub(expr.else_value)})`;
    default:
      return TERM_KO[expr.op] ?? expr.op;
  }
}

export function describeBool(expr: BoolExpr, indicators: ReadonlyMap<string, string>): string {
  const num = (e: NumericExpr) => describeNumeric(e, indicators);
  switch (expr.op) {
    case 'COMPARE':
      return `${num(expr.left)} ${COMPARE_SYMBOL[expr.comparison]} ${num(expr.right)}`;
    case 'AND':
    case 'OR': {
      const parts = expr.conditions.map((c) => describeBool(c, indicators));
      return parts.length === 1 ? (parts[0] ?? '') : parts.map((p) => `(${p})`).join(expr.op === 'AND' ? ' 그리고 ' : ' 또는 ');
    }
    case 'NOT':
      return `아님 (${describeBool(expr.condition, indicators)})`;
    case 'CROSSES_ABOVE':
      return `${num(expr.left)} 이(가) ${num(expr.right)} 을(를) 위로 돌파`;
    case 'CROSSES_BELOW':
      return `${num(expr.left)} 이(가) ${num(expr.right)} 을(를) 아래로 돌파`;
    case 'POSITION_IS':
      return `포지션이 ${expr.state === 'LONG' ? '보유' : '현금'}`;
  }
}

export function describeTarget(target: PolicyTarget, indicators: ReadonlyMap<string, string>): string {
  return target.kind === 'HOLD' ? '관망(HOLD)' : `목표 비중 = ${describeNumeric(target.value, indicators)}`;
}

export function indicatorLabels(indicators: readonly PolicyIndicator[]): Map<string, string> {
  return new Map(indicators.map((item) => [item.id, describeIndicator(item)]));
}

export function describeRule(rule: PolicyRule, labels: ReadonlyMap<string, string>) {
  return {
    id: rule.id,
    when: describeBool(rule.condition, labels),
    then: describeTarget(rule.target, labels),
  };
}

/** `policy-revision-<64 hex>` becomes `policy-revision-3fa9c1d2…`; the full id stays in the hover text. */
export function shortId(id: string): string {
  const cut = id.lastIndexOf('-') + 1;
  return id.length - cut > 12 ? `${id.slice(0, cut + 8)}…` : id;
}
