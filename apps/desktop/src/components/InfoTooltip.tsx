import { useEffect, useId, useState, type ReactNode } from 'react';
import { Info } from 'lucide-react';

export function InfoTooltip({ label, children }: { label: string; children: ReactNode }) {
  const id = useId();
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (!open) return;
    const dismiss = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('keydown', dismiss);
    return () => document.removeEventListener('keydown', dismiss);
  }, [open]);

  return (
    <div
      className="relative inline-flex"
      onMouseEnter={() => setOpen(true)}
      onMouseLeave={() => setOpen(false)}
    >
      <button
        type="button"
        aria-label={label}
        aria-describedby={open ? id : undefined}
        className="inline-flex size-7 items-center justify-center rounded-full cursor-help text-[var(--text-muted)] hover:text-[var(--text-primary)] focus-visible:text-[var(--text-primary)]"
        onFocus={() => setOpen(true)}
        onBlur={() => setOpen(false)}
        onClick={() => setOpen(true)}
      >
        <Info size={14} aria-hidden="true" />
      </button>
      {open && (
        <div className="absolute top-full left-1/2 -translate-x-1/2 z-50 w-max max-w-[300px] pt-1">
          <div
            id={id}
            role="tooltip"
            className="liquid-popover popover-enter px-3 py-2 text-[12px] leading-relaxed text-[var(--text-primary)]"
          >
            {children}
          </div>
        </div>
      )}
    </div>
  );
}
