/**
 * Slides the highlight of a segmented control or the sidebar from the previously selected item to
 * the new one. The highlight is the selected item's `::before`; watching the selection attributes
 * covers every group without wiring each of them up, and costs nothing while nothing changes.
 */

const GROUP_SELECTOR = '.seg-group, [data-slide-group]';
const ITEM_SELECTOR = '.seg-pill, .nav-item';
const SLIDE_MS = 380;
const SLIDE_EASING = 'cubic-bezier(0.3, 1.2, 0.4, 1)';

function isSelected(item: HTMLElement): boolean {
  return item.dataset.active === 'true' || item.dataset.selected === 'true';
}

/** Transform that makes `to`'s box cover `from`'s box (origin at the top left corner). */
export function slideFromTransform(from: HTMLElement, to: HTMLElement): string | null {
  // Offsets, unlike client rects, ignore the hover and press transforms of the items.
  if (from.offsetParent !== to.offsetParent || !to.offsetWidth || !to.offsetHeight) return null;
  const dx = from.offsetLeft - to.offsetLeft;
  const dy = from.offsetTop - to.offsetTop;
  const sx = from.offsetWidth / to.offsetWidth;
  const sy = from.offsetHeight / to.offsetHeight;
  return `translate(${dx}px, ${dy}px) scale(${sx}, ${sy})`;
}

function handleMutations(records: MutationRecord[]): void {
  const changed = new Set<HTMLElement>();
  for (const { target } of records) {
    if (target instanceof HTMLElement && target.matches(ITEM_SELECTOR)) changed.add(target);
  }
  if (changed.size < 2) return;
  if (window.matchMedia?.('(prefers-reduced-motion: reduce)').matches) return;

  const groups = new Map<Element, { from?: HTMLElement; to?: HTMLElement }>();
  for (const item of changed) {
    const group = item.closest(GROUP_SELECTOR);
    if (!group) continue;
    const pair = groups.get(group) ?? {};
    if (isSelected(item)) pair.to = item;
    else pair.from = item;
    groups.set(group, pair);
  }
  for (const { from, to } of groups.values()) {
    if (!from || !to || typeof to.animate !== 'function') continue;
    const transform = slideFromTransform(from, to);
    if (!transform) continue;
    to.animate([{ transform }, { transform: 'none' }], {
      duration: SLIDE_MS,
      easing: SLIDE_EASING,
      pseudoElement: '::before',
    });
  }
}

export function installSlidingSelection(root: Node = document.body): () => void {
  if (typeof MutationObserver === 'undefined') return () => {};
  const observer = new MutationObserver(handleMutations);
  observer.observe(root, {
    subtree: true,
    attributes: true,
    attributeFilter: ['data-active', 'data-selected'],
  });
  return () => observer.disconnect();
}
