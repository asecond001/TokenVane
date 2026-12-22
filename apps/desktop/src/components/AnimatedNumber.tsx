import { useEffect, useRef } from 'react';

export interface AnimatedNumberProps {
  value: number;
  formatter: (n: number) => string;
  className?: string;
}

const DURATION_MS = 420;

function easeOutQuint(t: number): number {
  return 1 - Math.pow(1 - Math.min(1, Math.max(0, t)), 5);
}

function shouldSkipAnimation(): boolean {
  if (typeof navigator !== 'undefined' && /jsdom/i.test(navigator.userAgent ?? '')) {
    return true;
  }
  if (typeof requestAnimationFrame !== 'function') {
    return true;
  }
  if (
    typeof document !== 'undefined' &&
    (document.hidden || document.documentElement.dataset.windowHidden === 'true')
  ) {
    return true;
  }
  if (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  ) {
    return true;
  }
  return false;
}

export function AnimatedNumber({ value, formatter, className }: AnimatedNumberProps) {
  const safeInitial = Number.isFinite(value) ? value : 0;
  const spanRef = useRef<HTMLSpanElement | null>(null);
  const currentRef = useRef<number>(safeInitial);
  const formatterRef = useRef(formatter);
  formatterRef.current = formatter;

  // Keep text in sync if formatter changes (e.g. currency toggle) without restarting tween.
  useEffect(() => {
    const el = spanRef.current;
    if (!el) return;
    el.textContent = Number.isFinite(value) ? formatter(currentRef.current) : formatter(value);
  }, [formatter, value]);

  useEffect(() => {
    if (!Number.isFinite(value)) {
      if (spanRef.current) {
        spanRef.current.textContent = formatterRef.current(value);
      }
      return;
    }

    const from = currentRef.current;
    const to = value;
    if (from === to) {
      if (spanRef.current) {
        spanRef.current.textContent = formatterRef.current(to);
      }
      return;
    }

    if (shouldSkipAnimation()) {
      currentRef.current = to;
      if (spanRef.current) {
        spanRef.current.textContent = formatterRef.current(to);
      }
      return;
    }

    let rafId = 0;
    let startTs: number | null = null;

    // Update the DOM text node directly per frame to avoid React reconciliation overhead.
    const tick = (now: number) => {
      if (startTs === null) {
        startTs = now;
      }
      const elapsed = now - startTs;
      const progress = Math.min(1, Math.max(0, elapsed / DURATION_MS));
      const eased = easeOutQuint(progress);
      const next = progress < 1 ? from + (to - from) * eased : to;

      currentRef.current = next;
      if (spanRef.current) {
        spanRef.current.textContent = formatterRef.current(next);
      }

      if (progress < 1) {
        rafId = requestAnimationFrame(tick);
      }
    };

    rafId = requestAnimationFrame(tick);
    return () => {
      cancelAnimationFrame(rafId);
    };
  }, [value]);

  const mergedClassName = className ? `tabular-nums ${className}` : 'tabular-nums';
  const renderedValue = Number.isFinite(value) ? currentRef.current : value;

  return (
    <span ref={spanRef} className={mergedClassName}>
      {formatter(renderedValue)}
    </span>
  );
}
