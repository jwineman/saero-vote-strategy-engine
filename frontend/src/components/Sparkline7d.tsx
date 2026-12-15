interface Sparkline7dProps {
  values: number[];
  width?: number;
  height?: number;
}

/**
 * Tufte-style inline sparkline with zero axes or chart-junk.
 * Encodes 7-day Net APR persistence for rapid visual spike vs. stability scanning.
 */
export function Sparkline7d({
  values,
  width = 76,
  height = 22,
}: Sparkline7dProps) {
  if (!values || values.length < 2) {
    return (
      <span className="inline-block text-[10px] text-slate-600 tabular-nums">
        —
      </span>
    );
  }

  const min = Math.min(...values);
  const max = Math.max(...values);
  const span = max - min || 1;
  const pad = 2;

  const points = values
    .map((v, i) => {
      const x = pad + (i / (values.length - 1)) * (width - pad * 2);
      const y = height - pad - ((v - min) / span) * (height - pad * 2);
      return `${x.toFixed(1)},${y.toFixed(1)}`;
    })
    .join(' ');

  const last = values[values.length - 1];
  const first = values[0];
  const stroke = last >= first ? '#10b981' : '#f59e0b';

  return (
    <svg
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className="inline-block overflow-visible align-middle"
      aria-label={`7-day Net APR trend: ${values.map((v) => `${v.toFixed(1)}%`).join(', ')}`}
    >
      <polyline
        fill="none"
        stroke={stroke}
        strokeWidth="1.5"
        strokeLinecap="round"
        strokeLinejoin="round"
        points={points}
      />
    </svg>
  );
}
