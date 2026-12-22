export interface InlineProgressBarProps {
  percent: number;
  alertLevel?: string;
  accentColor?: string;
  heightPx?: number;
  showTrack?: boolean;
}

export function InlineProgressBar({
  percent,
  alertLevel = 'normal',
  accentColor,
  heightPx = 5,
  showTrack = true,
}: InlineProgressBarProps) {
  const clamped = Math.max(0, Math.min(100, Number.isFinite(percent) ? percent : 0));

  let fillColor = accentColor ?? 'var(--accent-primary)';
  if (!accentColor) {
    if (alertLevel === 'exhausted' || alertLevel === 'critical' || clamped >= 95) {
      fillColor = 'var(--accent-rose)';
    } else if (alertLevel === 'warning' || clamped >= 80) {
      fillColor = 'var(--accent-amber)';
    }
  }

  return (
    <div
      className="w-full overflow-hidden rounded-full"
      style={{
        height: `${heightPx}px`,
        backgroundColor: showTrack ? 'var(--bg-hover)' : 'transparent',
        transition: 'background-color 180ms cubic-bezier(0.16, 1, 0.3, 1)',
      }}
    >
      <div
        className="progress-fill h-full w-full rounded-full"
        style={{
          transform: `scaleX(${clamped / 100})`,
          transformOrigin: 'left center',
          backgroundColor: fillColor,
          transition:
            'transform 520ms cubic-bezier(0.22, 1, 0.36, 1), background-color 280ms cubic-bezier(0.22, 1, 0.36, 1)',
        }}
      />
    </div>
  );
}
