import { useEffect, useState, type ReactNode } from 'react';

const sectionDomId = (id: string) => `settings-${id}`;

export interface SettingsNavProps {
  sections: ReadonlyArray<{ id: string; label: string }>;
}

/** Jump list that stays beside the settings and follows the section being read. */
export function SettingsNav({ sections }: SettingsNavProps) {
  const [current, setCurrent] = useState(sections[0]?.id);

  useEffect(() => {
    const first = document.getElementById(sectionDomId(sections[0]?.id ?? ''));
    const scroller = first?.closest('main');
    if (!scroller) return;

    const update = () => {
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

    scroller.addEventListener('scroll', update, { passive: true });
    return () => scroller.removeEventListener('scroll', update);
  }, [sections]);

  const jumpTo = (id: string) => {
    const reduceMotion = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
    const behavior = reduceMotion ? 'auto' : 'smooth';
    const target = document.getElementById(sectionDomId(id));
    if (id === sections[0]?.id) {
      // The first section sits right under the page title, so bring that back too.
      target?.closest('main')?.scrollTo({ top: 0, behavior });
    } else {
      target?.scrollIntoView({ behavior, block: 'start' });
    }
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
        <h2 className="section-title">{title}</h2>
        {actions}
      </div>
      <div className="surface-card settings-group">{children}</div>
    </section>
  );
}
