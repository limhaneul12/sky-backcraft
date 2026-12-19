import { useEffect, useMemo, useRef, useState } from 'react';
import type { PnlWaveformDay } from '@/lib/contracts';
import { formatKrw } from '@/lib/decimal';

const OVERLAP = 0.85; // under one row, so a day never ends on its neighbour's rule
const LABEL_W = 164; // right gutter: day and its result
const AXIS_H = 26;
const DAY_MINUTES = 1440;
const WEEKDAY = ['일', '월', '화', '수', '목', '금', '토'];

function dayLabel(dayKst: string, isToday: boolean): string {
  if (isToday) return '오늘';
  const [, month, day] = dayKst.split('-');
  // KST noon is 03:00 UTC of the same calendar day, so the UTC weekday is the KST weekday.
  const weekday = WEEKDAY[new Date(`${dayKst}T12:00:00+09:00`).getUTCDay()];
  return `${Number(month)}.${day} ${weekday ?? ''}`.trim();
}

const hm = (minute: number) => `${String(Math.floor(minute / 60)).padStart(2, '0')}:${String(minute % 60).padStart(2, '0')}`;

interface Hover {
  row: number;
  point: number;
}

/**
 * One curve per KST day, stacked oldest (top) to newest (bottom). Every day shares one vertical
 * scale, so a taller curve is a bigger result. The newest day is the only full-weight line.
 * Rows are the days the server returned: a day without data has no row.
 */
export function PnlWaveform({
  days,
  todayKst,
  masked,
  height,
}: {
  days: readonly PnlWaveformDay[];
  todayKst: string;
  masked: boolean;
  height: number;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [hover, setHover] = useState<Hover | null>(null);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const observer = new ResizeObserver(([entry]) => setWidth(Math.floor(entry?.contentRect.width ?? 0)));
    observer.observe(host);
    return () => observer.disconnect();
  }, []);

  const rows = useMemo(
    () => days.map((day) => ({ day, points: day.points.map((p) => ({ minute: p.minute, pnl: Number(p.pnl_krw) })) })),
    [days],
  );
  const maxAbs = useMemo(
    () => Math.max(1, ...rows.flatMap((row) => row.points.map((p) => Math.abs(p.pnl)))),
    [rows],
  );

  const plotW = Math.max(0, width - LABEL_W);
  // Rows share one scale and reach at most OVERLAP rows toward a neighbour. Nothing is filled, so a loss
  // hanging under its baseline is never hidden by the day in front. The room above the oldest day
  // and under the newest is taken from the data, in units of one row.
  const last = rows.length - 1;
  const up = (row: (typeof rows)[number]) => Math.max(0, ...row.points.map((p) => p.pnl)) / maxAbs;
  const down = (row: (typeof rows)[number]) => Math.max(0, ...row.points.map((p) => -p.pnl)) / maxAbs;
  const above = Math.max(0, ...rows.map((row, i) => OVERLAP * up(row) - i));
  const below = Math.max(0, ...rows.map((row, i) => OVERLAP * down(row) - (last - i)));
  const avail = height - AXIS_H - 8 - 18; // 18px keeps the oldest day's label clear of the header
  const pitch = Math.min(96, avail / Math.max(0.5, last + above + below));
  const amp = OVERLAP * pitch;
  const top = height - AXIS_H - 8 - below * pitch - last * pitch;
  const baseline = (row: number) => top + row * pitch;
  const x = (minute: number) => (minute / DAY_MINUTES) * plotW;
  const y = (row: number, pnl: number) => baseline(row) - (pnl / maxAbs) * amp;

  const onMove = (event: React.PointerEvent<SVGSVGElement>) => {
    const box = event.currentTarget.getBoundingClientRect();
    const px = event.clientX - box.left;
    const py = event.clientY - box.top;
    if (px > plotW || rows.length === 0) return setHover(null);
    // The row whose own curve passes closest under the pointer wins, so overlapping days stay reachable.
    let best: (Hover & { distance: number }) | null = null;
    rows.forEach((row, rowIndex) => {
      if (row.points.length === 0) return;
      const minute = (px / plotW) * DAY_MINUTES;
      let pointIndex = 0;
      for (let i = 1; i < row.points.length; i += 1) {
        if (Math.abs(row.points[i]!.minute - minute) < Math.abs(row.points[pointIndex]!.minute - minute)) pointIndex = i;
      }
      const point = row.points[pointIndex]!;
      if (Math.abs(x(point.minute) - px) > 24) return;
      const distance = Math.abs(y(rowIndex, point.pnl) - py);
      if (!best || distance < best.distance) best = { row: rowIndex, point: pointIndex, distance };
    });
    setHover(best ? { row: (best as Hover).row, point: (best as Hover).point } : null);
  };

  const hovered = hover ? rows[hover.row] : undefined;
  const hoveredPoint = hover && hovered ? hovered.points[hover.point] : undefined;

  return (
    <div ref={hostRef} className="relative w-full" style={{ height }} data-testid="pnl-waveform">
      {width > 0 ? (
        <svg
          width={width}
          height={height}
          role="img"
          aria-label={`일별 손익 곡선 ${rows.length}일. ${rows
            .map((row) => `${row.day.day_kst} ${formatKrw(row.day.pnl_krw, { signed: true, masked })}`)
            .join(', ')}`}
          onPointerMove={onMove}
          onPointerLeave={() => setHover(null)}
        >
          {rows.map((row, rowIndex) => {
            const isLast = rowIndex === last;
            const line = row.points.map((p, i) => `${i === 0 ? 'M' : 'L'}${x(p.minute).toFixed(1)} ${y(rowIndex, p.pnl).toFixed(1)}`).join(' ');
            const flat = row.day.fills.length === 0 && row.points.every((p) => p.pnl === row.points[0]?.pnl);
            return (
              <g key={row.day.day_kst}>
                <line x1={0} x2={plotW} y1={baseline(rowIndex)} y2={baseline(rowIndex)} stroke="var(--border)" strokeWidth={1} />
                {flat ? null : (
                <path
                  d={line}
                  fill="none"
                  stroke={isLast ? 'var(--foreground)' : 'var(--muted-foreground)'}
                  strokeWidth={isLast ? 2 : 1.25}
                  strokeLinejoin="round"
                  strokeLinecap="round"
                />
                )}
                {row.day.fills.map((fill) => {
                  // Nearest bucket: a fill sits on the curve at the time it happened.
                  const at = row.points.reduce<(typeof row.points)[number] | null>(
                    (near, p) => (near === null || Math.abs(p.minute - fill.minute) < Math.abs(near.minute - fill.minute) ? p : near),
                    null,
                  );
                  if (!at) return null;
                  return (
                    <circle
                      key={`${fill.time_utc}-${fill.side}`}
                      cx={x(at.minute)}
                      cy={y(rowIndex, at.pnl)}
                      r={4}
                      fill={fill.side === 'BUY' ? 'var(--dir-up)' : 'var(--dir-down)'}
                      stroke="var(--background)"
                      strokeWidth={1}
                    />
                  );
                })}
                <text
                  x={plotW + 14}
                  y={baseline(rowIndex) + 4}
                  fontSize={14}
                  fontWeight={isLast ? 600 : 400}
                  fill={isLast ? 'var(--foreground)' : 'var(--muted-foreground)'}
                >
                  {dayLabel(row.day.day_kst, row.day.day_kst === todayKst)}
                </text>
                <text
                  x={width}
                  y={baseline(rowIndex) + 4}
                  textAnchor="end"
                  fontSize={14}
                  fontWeight={isLast ? 600 : 400}
                  className="num"
                  fill={Number(row.day.pnl_krw) > 0 ? 'var(--dir-up)' : Number(row.day.pnl_krw) < 0 ? 'var(--dir-down)' : 'var(--muted-foreground)'}
                >
                  {flat ? '거래 없음' : formatKrw(row.day.pnl_krw, { signed: true, masked })}
                </text>
              </g>
            );
          })}
          {[0, 6, 12, 18, 24].map((hour) => (
            <text
              key={hour}
              x={x(hour * 60)}
              y={height - 6}
              fontSize={14}
              textAnchor={hour === 0 ? 'start' : hour === 24 ? 'end' : 'middle'}
              fill="var(--meta)"
              className="num"
            >
              {hour}시
            </text>
          ))}
          {hover && hoveredPoint ? (
            <g pointerEvents="none">
              <line x1={x(hoveredPoint.minute)} x2={x(hoveredPoint.minute)} y1={0} y2={height - AXIS_H} stroke="var(--border-strong)" strokeWidth={1} />
              <circle cx={x(hoveredPoint.minute)} cy={y(hover.row, hoveredPoint.pnl)} r={5} fill="var(--foreground)" stroke="var(--background)" strokeWidth={2} />
            </g>
          ) : null}
        </svg>
      ) : null}
      {hover && hovered && hoveredPoint ? (
        <div
          role="status"
          className="pointer-events-none absolute z-10 border border-[var(--border-strong)] bg-[var(--elevated)] px-2.5 py-1.5 text-body whitespace-nowrap"
          style={{
            left: Math.min(Math.max(0, x(hoveredPoint.minute) + 12), Math.max(0, plotW - 170)),
            top: Math.max(0, y(hover.row, hoveredPoint.pnl) - 46),
          }}
        >
          <span className="text-[var(--muted-foreground)]">
            {dayLabel(hovered.day.day_kst, hovered.day.day_kst === todayKst)} <span className="num">{hm(hoveredPoint.minute)}</span>
          </span>
          <span className="num ml-2 font-semibold">{formatKrw(String(hoveredPoint.pnl), { signed: true, masked })}</span>
        </div>
      ) : null}
    </div>
  );
}

/** The vertical scale in words, for the header beside the chart. */
export function waveformScale(days: readonly PnlWaveformDay[]): number {
  return Math.max(0, ...days.flatMap((day) => day.points.map((p) => Math.abs(Number(p.pnl_krw)))));
}
