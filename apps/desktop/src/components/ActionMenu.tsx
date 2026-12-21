import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';
import { ChevronDown } from 'lucide-react';

export interface ActionMenuItem {
  id: string;
  label: string;
  icon?: ReactNode;
  disabled?: boolean;
  onSelect: () => void;
}

export interface ActionMenuProps {
  label: string;
  icon?: ReactNode;
  items: ReadonlyArray<ActionMenuItem>;
  disabled?: boolean;
  className?: string;
}

const FOCUSGROUP_ATTR: Record<string, string> = {
  focusgroup: 'menu nomemory',
};

const POPOVER_ATTR: Record<string, string> = {
  popover: 'auto',
};

function supportsNativePopover(): boolean {
  return (
    typeof HTMLElement !== 'undefined' &&
    Object.prototype.hasOwnProperty.call(HTMLElement.prototype, 'popover')
  );
}

function supportsCssAnchorPositioning(): boolean {
  return (
    typeof CSS !== 'undefined' &&
    typeof CSS.supports === 'function' &&
    CSS.supports('position-area', 'block-end')
  );
}

function supportsNativeFocusgroup(): boolean {
  return typeof HTMLElement !== 'undefined' && 'focusGroup' in HTMLElement.prototype;
}

export function ActionMenu({
  label,
  icon,
  items,
  disabled = false,
  className = '',
}: ActionMenuProps) {
  const triggerId = useId();
  const menuId = useId();
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const groupRef = useRef<HTMLDivElement | null>(null);
  const enterOnOpenRef = useRef(false);

  const [open, setOpen] = useState(false);
  const [coords, setCoords] = useState<{ top: number; left: number } | null>(null);

  const nativePopover = supportsNativePopover();
  const nativeFocusgroup = supportsNativeFocusgroup();
  const nativeAnchor = supportsCssAnchorPositioning();

  const getEnabledItems = useCallback((): HTMLButtonElement[] => {
    const group = groupRef.current;
    if (!group) return [];
    return Array.from(group.querySelectorAll<HTMLButtonElement>('button')).filter(
      (btn) => !btn.disabled && btn.getAttribute('aria-disabled') !== 'true'
    );
  }, []);

  const focusItemAt = useCallback(
    (index: number) => {
      const enabled = getEnabledItems();
      if (enabled.length === 0) return;
      const clamped = ((index % enabled.length) + enabled.length) % enabled.length;
      enabled[clamped]?.focus({ preventScroll: true });
    },
    [getEnabledItems]
  );

  const closeMenu = useCallback(
    (restoreFocus: boolean) => {
      const pop = popoverRef.current as (HTMLDivElement & { hidePopover?: () => void }) | null;
      if (nativePopover && pop?.hidePopover && pop.matches(':popover-open')) {
        try {
          pop.hidePopover();
        } catch {
          setOpen(false);
        }
      } else {
        setOpen(false);
      }
      if (restoreFocus) {
        triggerRef.current?.focus({ preventScroll: true });
      }
    },
    [nativePopover]
  );

  const openMenu = useCallback(
    (enterFirstItem: boolean) => {
      if (disabled) return;
      enterOnOpenRef.current = enterFirstItem;
      const pop = popoverRef.current as
        | (HTMLDivElement & { showPopover?: (opts?: { source?: HTMLElement }) => void })
        | null;
      if (nativePopover && pop?.showPopover) {
        try {
          if (!pop.matches(':popover-open')) {
            pop.showPopover({ source: triggerRef.current ?? undefined });
          } else if (enterFirstItem) {
            focusItemAt(0);
          }
          return;
        } catch {
          // Fall back to React-managed open state.
        }
      }
      setOpen(true);
    },
    [disabled, focusItemAt, nativePopover]
  );

  const toggleMenu = useCallback(
    (enterFirstItem: boolean) => {
      if (open) {
        closeMenu(enterFirstItem);
      } else {
        openMenu(enterFirstItem);
      }
    },
    [closeMenu, open, openMenu]
  );

  useEffect(() => {
    const pop = popoverRef.current;
    if (!pop || !nativePopover) return;
    const handleToggle = (ev: Event) => {
      const toggleEv = ev as Event & { newState?: string };
      const nextOpen = toggleEv.newState === 'open' || pop.matches(':popover-open');
      setOpen(nextOpen);
      if (nextOpen && enterOnOpenRef.current) {
        enterOnOpenRef.current = false;
        requestAnimationFrame(() => focusItemAt(0));
      } else {
        enterOnOpenRef.current = false;
      }
    };
    pop.addEventListener('toggle', handleToggle);
    return () => pop.removeEventListener('toggle', handleToggle);
  }, [focusItemAt, nativePopover]);

  useEffect(() => {
    if (!open || nativePopover) return;
    if (enterOnOpenRef.current) {
      enterOnOpenRef.current = false;
      requestAnimationFrame(() => focusItemAt(0));
    }
    const onPointerDown = (ev: MouseEvent) => {
      const target = ev.target as Node;
      if (triggerRef.current?.contains(target) || popoverRef.current?.contains(target)) {
        return;
      }
      setOpen(false);
    };
    const onKeyDown = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') {
        ev.preventDefault();
        setOpen(false);
        triggerRef.current?.focus({ preventScroll: true });
      }
    };
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [focusItemAt, nativePopover, open]);

  useEffect(() => {
    if (!open) return;
    const onFocusIn = (ev: FocusEvent) => {
      const target = ev.target as Node | null;
      if (!target) return;
      if (triggerRef.current?.contains(target) || popoverRef.current?.contains(target)) {
        return;
      }
      closeMenu(false);
    };
    document.addEventListener('focusin', onFocusIn);
    return () => document.removeEventListener('focusin', onFocusIn);
  }, [closeMenu, open]);

  const reposition = useCallback(() => {
    if (nativeAnchor && nativePopover) {
      setCoords(null);
      return;
    }
    const trigger = triggerRef.current;
    const pop = popoverRef.current;
    if (!trigger) return;
    const rect = trigger.getBoundingClientRect();
    const popWidth = pop?.offsetWidth || 156;
    const popHeight = pop?.offsetHeight || 84;
    const viewportW = window.innerWidth || 1024;
    const viewportH = window.innerHeight || 768;
    const margin = 8;

    // Right-align with trigger when near right edge.
    const preferredLeft = rect.right - popWidth >= margin ? rect.right - popWidth : rect.left;
    const left = Math.min(Math.max(margin, preferredLeft), Math.max(margin, viewportW - popWidth - margin));

    const fitsBelow = rect.bottom + 6 + popHeight <= viewportH - margin;
    const top = fitsBelow ? rect.bottom + 6 : Math.max(margin, rect.top - popHeight - 6);
    setCoords({ top, left });
  }, [nativeAnchor, nativePopover]);

  useLayoutEffect(() => {
    if (!open) return;
    reposition();
    window.addEventListener('resize', reposition);
    window.addEventListener('scroll', reposition, true);
    return () => {
      window.removeEventListener('resize', reposition);
      window.removeEventListener('scroll', reposition, true);
    };
  }, [open, reposition]);

  const menu = (
    <div
      ref={popoverRef}
      id={menuId}
      {...(nativePopover ? POPOVER_ATTR : {})}
      hidden={nativePopover ? undefined : !open}
      style={
        !nativePopover
          ? {
              position: 'fixed',
              top: coords?.top ?? 0,
              left: coords?.left ?? 0,
              zIndex: 70,
              minWidth: '148px',
              padding: '4px',
              backgroundColor: 'var(--bg-surface)',
              color: 'var(--text-primary)',
              border: '1px solid var(--border-subtle)',
              borderRadius: 'var(--radius-control)',
              boxShadow: 'var(--shadow-liquid)',
            }
          : coords
            ? {
                top: coords.top,
                left: coords.left,
              }
            : undefined
      }
    >
      <div
        ref={groupRef}
        {...FOCUSGROUP_ATTR}
        role={nativeFocusgroup ? undefined : 'menu'}
        aria-labelledby={triggerId}
        onKeyDown={(ev) => {
          if (ev.key === 'Escape') {
            ev.preventDefault();
            ev.stopPropagation();
            closeMenu(true);
            return;
          }
          if (ev.key === 'Tab') {
            closeMenu(false);
            return;
          }
          if (nativeFocusgroup) return;
          if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(ev.key)) return;
          const enabled = getEnabledItems();
          if (enabled.length === 0) return;
          ev.preventDefault();
          ev.stopPropagation();
          if (ev.key === 'Home') {
            focusItemAt(0);
            return;
          }
          if (ev.key === 'End') {
            focusItemAt(enabled.length - 1);
            return;
          }
          const current = enabled.indexOf(document.activeElement as HTMLButtonElement);
          const delta = ev.key === 'ArrowUp' ? -1 : 1;
          const nextIdx = current < 0 ? 0 : current + delta;
          focusItemAt(nextIdx);
        }}
      >
        {items.map((item) => (
          <button
            key={item.id}
            type="button"
            role={nativeFocusgroup ? undefined : 'menuitem'}
            disabled={item.disabled}
            onClick={() => {
              closeMenu(false);
              item.onSelect();
            }}
            onPointerMove={(ev) => {
              const target = ev.currentTarget;
              if (
                typeof document.elementFromPoint === 'function' &&
                !target.contains(document.elementFromPoint(ev.clientX, ev.clientY))
              ) {
                return;
              }
              if (document.activeElement !== target) {
                target.focus({ preventScroll: true });
              }
            }}
            className="disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {item.icon}
            <span>{item.label}</span>
          </button>
        ))}
      </div>
    </div>
  );

  return (
    <div className={`relative inline-block ${className}`.trim()}>
      <button
        ref={triggerRef}
        id={triggerId}
        type="button"
        disabled={disabled}
        aria-haspopup="menu"
        aria-expanded={open}
        aria-controls={menuId}
        onClick={(ev) => {
          const fromKeyboard = ev.detail === 0;
          toggleMenu(fromKeyboard);
        }}
        onKeyDown={(ev) => {
          if (ev.key === 'ArrowDown') {
            ev.preventDefault();
            if (!open) {
              openMenu(true);
            } else {
              focusItemAt(0);
            }
          }
        }}
        className="btn-interactive inline-flex items-center gap-1.5 px-2.5 py-1.5 text-[12px] rounded-lg cursor-pointer disabled:opacity-50"
        style={{
          backgroundColor: open ? 'var(--bg-hover)' : 'var(--bg-surface)',
          border: '1px solid var(--border-subtle)',
          color: 'var(--text-primary)',
        }}
      >
        {icon}
        <span>{label}</span>
        <ChevronDown
          aria-hidden="true"
          className={`w-3.5 h-3.5 transition-transform duration-150 ${open ? 'rotate-180' : ''}`}
          style={{ color: 'var(--text-muted)' }}
        />
      </button>

      {/* Immediately after trigger so browsers add no implicit aria-details relationship.
          Without native popovers, the body keeps animated ancestors from re-anchoring the menu. */}
      {nativePopover ? menu : createPortal(menu, document.body)}
    </div>
  );
}
