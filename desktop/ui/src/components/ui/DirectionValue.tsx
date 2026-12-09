import { decimalSign, formatKrw, formatPercentFromRatio, type DecimalInput } from '@/lib/decimal';

/**
 * A signed gain or loss in the direction register: red up, blue down (never green and red, which
 * would read as good and bad). Colour is never alone: an arrow (↑ ↓, never ▲ ▼, which belong to
 * status) and the sign carry the direction too. Under privacy the amount is masked and the percent stays, because a ratio does not
 * reveal the balance.
 *
 * A missing amount and a missing percent render as "—" (unknown is not zero).
 */
export function DirectionValue({
  amount,
  ratio,
  masked = false,
  decimals = 0,
  className = '',
}: {
  amount?: DecimalInput;
  /** A ratio such as "0.0123", shown as +1.23%. */
  ratio?: DecimalInput;
  masked?: boolean;
  decimals?: number;
  className?: string;
}) {
  const amountSign = decimalSign(amount ?? null);
  const sign = amountSign !== 'unknown' ? amountSign : decimalSign(ratio ?? null);
  if (sign === 'unknown') {
    return (
      <span className={`num text-[var(--meta)] ${className}`} title="미수신">
        —
      </span>
    );
  }
  const tone =
    sign === 'positive' ? 'text-[var(--dir-up)]' : sign === 'negative' ? 'text-[var(--dir-down)]' : 'text-[var(--muted-foreground)]';
  const arrow = sign === 'positive' ? '↑' : sign === 'negative' ? '↓' : '';
  const parts: string[] = [];
  if (amountSign !== 'unknown') parts.push(formatKrw(amount, { signed: true, masked, decimals }));
  if (decimalSign(ratio ?? null) !== 'unknown') {
    const percent = formatPercentFromRatio(ratio, { signed: true });
    parts.push(amountSign !== 'unknown' ? `(${percent})` : percent);
  }
  return (
    <span className={`num ${tone} ${className}`} data-direction={sign}>
      {arrow ? (
        <span aria-hidden="true" className="mr-0.5">
          {arrow}
        </span>
      ) : null}
      {parts.join(' ')}
    </span>
  );
}
