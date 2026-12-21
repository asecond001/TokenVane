import { useLayoutEffect, useRef, useState } from 'react';
import { InlineProgressBar } from './InlineProgressBar';
import {
  providerAccentColor,
  providerDisplayName,
  quotaSeverityColor,
  remainingPercentFromUsed,
} from '../lib/format';
import { quotaLabel, quotaResetText, type QuotaGroup } from '../lib/quota';

/**
 * Remaining quota of every plan; scrolls when the plans do not all fit. Fills the height its flex
 * container leaves over. Shared by the tray popup and the floating window.
 */
export function QuotaList({
  groups,
  emptyText,
  floating = false,
  width = Infinity,
  onNaturalHeightChange,
}: {
  groups: QuotaGroup[];
  emptyText: string;
  /** Inside the translucent floating window: tighter, and without headers that need a solid background. */
  floating?: boolean;
  /** Window width; a narrow one leaves out the bars, a very narrow one also the reset times. */
  width?: number;
  /** Reports the measured height needed to show all rows without scrolling. */
  onNaturalHeightChange?: (height: number) => void;
}) {
  const showBars = width >= 290;
  const showResets = width >= 210;
  const showCount = width >= 250;
  const quotaColumns = `grid ${showResets ? 'grid-cols-[minmax(0,1fr)_48px_57px]' : 'grid-cols-[minmax(0,1fr)_40px]'} gap-2 items-center`;
  const count = groups.reduce((total, group) => total + group.windows.length, 0);
  const compact = floating || groups.length >= 3 || count >= 6;
  const headerRef = useRef<HTMLDivElement>(null);
  const viewport = useRef<HTMLElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const [scrollable, setScrollable] = useState(false);

  useLayoutEffect(() => {
    const list = viewport.current;
    const body = content.current;
    const header = headerRef.current;
    if (!list || !body) return;
    const measure = () => {
      setScrollable(list.scrollHeight > list.clientHeight + 1);
      if (onNaturalHeightChange) {
        const headerHeight = header?.offsetHeight ?? 0;
        const contentHeight = body.offsetHeight;
        if (headerHeight > 0 || contentHeight > 0) {
          // Include the top hairline border and a 2px buffer for fractional DPI rounding.
          onNaturalHeightChange(Math.ceil(headerHeight + contentHeight) + 3);
        }
      }
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(list);
    observer.observe(body);
    if (header) observer.observe(header);
    return () => observer.disconnect();
  }, [onNaturalHeightChange]);

  return (
    <>
      <div
        ref={headerRef}
        className={`${quotaColumns} shrink-0 ${floating ? 'pt-1.5' : 'pt-2.5 pb-1'} text-[10.5px] leading-[18px] text-[var(--text-secondary)]`}
      >
        <h2 className="flex items-center gap-1.5 whitespace-nowrap min-w-0">
          <span className="text-[12px] leading-[18px] font-semibold text-[var(--text-primary)]">订阅配额</span>
          {count > 0 && showCount && <span>{count} 项{scrollable && showBars && ' · 可滚动'}</span>}
        </h2>
        {count > 0 && (
          <>
            <span className="text-right">剩余</span>
            {showResets && <span className="text-right">距重置</span>}
          </>
        )}
      </div>
      <section
        aria-label="订阅配额"
        ref={viewport}
        tabIndex={scrollable ? 0 : undefined}
        className="flex-1 min-h-0 overflow-y-auto tabular-nums -mr-2 pr-2 focus-visible:outline-[var(--accent-primary)]"
      >
        <div ref={content}>
          {count === 0 && <p className="py-2 text-[11px] text-[var(--text-muted)]">{emptyText}</p>}
          {groups.map(({ key, providerId, planName, windows }) => (
            <div key={key} className={`border-t first:border-0 border-[var(--border-subtle)] ${compact ? 'py-[2px]' : 'py-1.5 first:pt-1'}`}>
              <div className={`flex items-center gap-1.5 text-[11.5px] leading-[18px] ${floating ? '' : 'sticky top-0 bg-[var(--bg-canvas)]'}`}>
                <span
                  className="w-2 h-2 rounded-full shrink-0"
                  style={{ backgroundColor: providerAccentColor(providerId) }}
                />
                <span className="font-semibold truncate">{providerDisplayName(providerId)}</span>
                <span className="text-[var(--text-secondary)] truncate" title={planName}>
                  {planName}
                </span>
              </div>
              {windows.map((win) => {
                const remaining = Number(remainingPercentFromUsed(win.used_percent).toFixed(1));
                const color = quotaSeverityColor(win.used_percent, win.alert_level);
                return (
                  <div key={win.window_id} className={`${quotaColumns} text-[11px] leading-[16px] ${compact ? 'min-h-[19px]' : 'min-h-[21px]'}`}>
                    <div className={showBars ? 'grid grid-cols-[105px_1fr] gap-2 items-center' : 'min-w-0'}>
                      <span className="text-[var(--text-secondary)] [overflow-wrap:anywhere]" title={win.label}>
                        {quotaLabel(win.label)}
                      </span>
                      <div
                        role="meter"
                        aria-label={`${providerDisplayName(providerId)} · ${planName} · ${win.label} 剩余`}
                        aria-valuenow={remaining}
                        aria-valuemin={0}
                        aria-valuemax={100}
                      >
                        {showBars && <InlineProgressBar percent={remaining} accentColor={color} heightPx={5} />}
                      </div>
                    </div>
                    <span className="text-right font-semibold" style={{ color: remaining <= 20 ? color : undefined }}>
                      {remaining}%
                    </span>
                    {showResets && (
                      <span className="text-right text-[var(--text-secondary)]">{quotaResetText(win)}</span>
                    )}
                  </div>
                );
              })}
            </div>
          ))}
        </div>
      </section>
    </>
  );
}
