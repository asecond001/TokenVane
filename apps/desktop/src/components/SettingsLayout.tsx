import { useEffect, useRef, useState, type ReactNode } from 'react';

const sectionDomId = (id: string) => `settings-${id}`;

export interface SettingsNavProps {
  sections: ReadonlyArray<{ id: string; label: string }>;
}

/** Jump list that stays beside the settings and follows the section being read. */
export function SettingsNav({ sections }: SettingsNavProps) {
  const [current, setCurrent] = useState(sections[0]?.id);
  // After a jump the chosen section stays marked until the user scrolls again: near the end of
  // the page it may not reach the top, and would otherwise lose the mark to a neighbour.
  const pinnedRef = useRef(false);

  useEffect(() => {
    const first = document.getElementById(sectionDomId(sections[0]?.id ?? ''));
    const scroller = first?.closest('main');
    if (!scroller) return;

    let rafId: number | null = null;
    let pendingTrailing = false;

    const unpin = () => {
      if (pinnedRef.current) {
        pinnedRef.current = false;
        if (rafId !== null && typeof cancelAnimationFrame === 'function') {
          cancelAnimationFrame(rafId);
          rafId = null;
          pendingTrailing = false;
        }
      }
    };
    const updateNow = () => {
      if (pinnedRef.current) return;
      const line = scroller.getBoundingClientRect().top + 96;
      const atEnd =
        scroller.scrollTop > 0 &&
        scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 2;
      let next = sections[0]?.id;
      for (const section of sections) {
        const top = document.getElementById(sectionDomId(section.id))?.getBoundingClientRect().top;
        if (atEnd || (top !== undefined && top <= line)) {
          next = section.id;
        }
      }
      setCurrent(next);
    };

    // Leading + trailing rAF throttle: immediate on first scroll, capped at 1 layout read per frame.
    const onScroll = () => {
      if (pinnedRef.current) return;
      if (typeof requestAnimationFrame !== 'function') {
        updateNow();
        return;
      }
      if (rafId === null) {
        updateNow();
        rafId = requestAnimationFrame(() => {
          rafId = null;
          if (pendingTrailing) {
            pendingTrailing = false;
            updateNow();
          }
        });
      } else {
        pendingTrailing = true;
      }
    };

    const userInputs = ['wheel', 'touchmove', 'pointerdown', 'keydown'] as const;
    for (const type of userInputs) scroller.addEventListener(type, unpin, { passive: true });
    scroller.addEventListener('scroll', onScroll, { passive: true });
    return () => {
      if (rafId !== null && typeof cancelAnimationFrame === 'function') {
        cancelAnimationFrame(rafId);
      }
      for (const type of userInputs) scroller.removeEventListener(type, unpin);
      scroller.removeEventListener('scroll', onScroll);
    };
  }, [sections]);

  const jumpTo = (id: string) => {
    pinnedRef.current = true;
    setCurrent(id);
    const reduceMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    const behavior = reduceMotion ? 'auto' : 'smooth';
    const target = document.getElementById(sectionDomId(id));
    if (id === sections[0]?.id) {
      // The first section sits right under the page title, so bring that back too.
      target?.closest('main')?.scrollTo({ top: 0, behavior });
    } else {
      target?.scrollIntoView({ behavior, block: 'start' });
    }
    // Tab continues with the controls of the chosen section.
    target?.querySelector('h2')?.focus({ preventScroll: true });
  };

  return (
    <nav aria-label="设置分类" data-slide-group className="settings-nav">
      {sections.map((section) => (
        <button
          key={section.id}
          type="button"
          aria-current={current === section.id ? 'true' : undefined}
          data-selected={current === section.id ? 'true' : undefined}
          onClick={() => jumpTo(section.id)}
          className="row-interactive nav-item w-full px-3 py-1.5 text-left text-[12.5px] cursor-pointer"
          style={{
            color: current === section.id ? 'var(--accent-tonal-text)' : 'var(--text-secondary)',
            fontWeight: current === section.id ? 500 : 400,
          }}
        >
          {section.label}
        </button>
      ))}
    </nav>
  );
}

export interface SettingsSectionProps {
  id: string;
  title: string;
  actions?: ReactNode;
  children: ReactNode;
}

export function SettingsSection({ id, title, actions, children }: SettingsSectionProps) {
  return (
    <section id={sectionDomId(id)} className="scroll-mt-4">
      <div className="flex flex-wrap items-center justify-between gap-3 mb-2.5 px-0.5">
        <h2 tabIndex={-1} className="section-title">{title}</h2>
        {actions}
      </div>
      <div className="surface-card settings-group">{children}</div>
    </section>
  );
}
