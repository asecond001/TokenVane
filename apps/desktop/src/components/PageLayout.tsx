import type { CSSProperties, ReactNode } from 'react';

export interface PageHeaderProps {
  title: string;
  /** Short facts about the page (date span, version), shown next to the title. */
  meta?: ReactNode;
  /** Actions aligned to the right edge. */
  children?: ReactNode;
}

export function PageHeader({ title, meta, children }: PageHeaderProps) {
  return (
    <section className="flex flex-wrap items-center justify-between gap-x-4 gap-y-3 pb-1">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1 min-w-0">
        <h1 className="page-title">{title}</h1>
        {meta && (
          <div
            className="flex flex-wrap items-baseline gap-x-2 text-[12px] tabular-nums"
            style={{ color: 'var(--text-muted)' }}
          >
            {meta}
          </div>
        )}
      </div>
      {children && <div className="flex flex-wrap items-center gap-2">{children}</div>}
    </section>
  );
}

/** One surface split into equal columns: the headline numbers of a page. */
export function StatStrip({ children }: { children: ReactNode }) {
  return <section className="surface-card stat-strip tabular-nums">{children}</section>;
}

export interface StatProps {
  label: ReactNode;
  value: ReactNode;
  /** Wraps when space is tight, so amounts are never cut off. */
  hint?: ReactNode;
  /** Full text of a hint that may be shortened to one line, such as a model id. */
  hintTitle?: string;
  hintStyle?: CSSProperties;
  valueStyle?: CSSProperties;
}

export function Stat({ label, value, hint, hintTitle, hintStyle, valueStyle }: StatProps) {
  return (
    <div className="stat">
      <div className="text-[12px]" style={{ color: 'var(--text-secondary)' }}>
        {label}
      </div>
      <div className="mt-1.5 stat-value break-words" style={valueStyle}>
        {value}
      </div>
      {hint && (
        <div
          className={`mt-1 text-[11.5px] ${hintTitle ? 'truncate' : ''}`}
          style={{ color: 'var(--text-muted)', ...hintStyle }}
          title={hintTitle}
        >
          {hint}
        </div>
      )}
    </div>
  );
}
