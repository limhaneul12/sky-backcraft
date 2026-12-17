import {
  PROFIT_FACTOR_BANDS,
  PROFIT_FACTOR_SCALE_MAX,
  profitFactorCue,
  ratioText,
} from './overviewFormat';

const BAND_SHADE = [14, 24, 34];
const BREAK_EVEN_PERCENT = 100 / PROFIT_FACTOR_SCALE_MAX;

/**
 * Profit factor as a bullet bar (a narrow bar on three qualitative bands, with the 1.0
 * break-even line), not a gauge. Scale 0 to 3.0; a larger value pins to the right edge and the
 * label still prints the real number. The text label carries the reading; the bar repeats it.
 */
export function ProfitFactorBullet({ value }: { value: string | null | undefined }) {
  const cue = profitFactorCue(value);
  const text = ratioText(value);
  if (!cue || text === null) return null;
  const clipped = cue.markerPercent >= 100;
  return (
    <div data-testid="profit-factor-bullet" data-band={cue.band} className="space-y-1">
      <div
        role="img"
        aria-label={`손익비 ${text}, ${cue.label}. 막대는 0에서 ${PROFIT_FACTOR_SCALE_MAX.toFixed(1)}까지이고 1.0이 본전선입니다${clipped ? '. 값이 눈금을 넘어 오른쪽 끝에 붙였습니다' : ''}`}
        className="relative h-4"
      >
        <div aria-hidden="true" className="absolute inset-x-0 top-0.5 flex h-3 overflow-hidden rounded-sm border border-[var(--border)]">
          {PROFIT_FACTOR_BANDS.map((band, index) => (
            <div
              key={band.key}
              className="h-full"
              style={{
                width: `${band.percent}%`,
                background: `color-mix(in srgb, var(--muted-foreground) ${BAND_SHADE[index]}%, transparent)`,
              }}
            />
          ))}
        </div>
        <div
          aria-hidden="true"
          className="absolute left-0 top-[7px] h-1.5 rounded-r-sm bg-[var(--foreground)] transition-[width] duration-200"
          style={{ width: `${cue.markerPercent}%` }}
        />
        <div
          aria-hidden="true"
          className="absolute top-0 h-4 w-0.5 -translate-x-1/2 bg-[var(--foreground)]"
          style={{ left: `${BREAK_EVEN_PERCENT}%` }}
        />
      </div>
      <div aria-hidden="true" className="relative flex text-caption leading-4 text-[var(--muted-foreground)]">
        {PROFIT_FACTOR_BANDS.map((band) => (
          <div key={band.key} className="min-w-0 px-0.5 text-center" style={{ width: `${band.percent}%` }}>
            <div className="text-[var(--foreground)]">{band.name}</div>
            <div className="num">{band.range}</div>
          </div>
        ))}
      </div>
      <p className="text-caption text-[var(--muted-foreground)]">
        <span className="num text-[var(--foreground)]">{text}</span>
        {clipped ? ' (눈금 밖)' : ''} · {cue.label} · 1.0이 본전선
      </p>
    </div>
  );
}
