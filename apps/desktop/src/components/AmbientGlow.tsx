import type { NavPage } from '../stores/workspaceStore';

/**
 * Soft light in the accent color behind the workspace. It drifts to a new spot on each page and
 * then rests, so an idle window costs nothing to draw.
 */
export function AmbientGlow({ page }: { page: NavPage }) {
  return (
    <div aria-hidden="true" data-page={page} className="ambient-glow">
      <div className="ambient-orb ambient-orb-a" />
      <div className="ambient-orb ambient-orb-b" />
    </div>
  );
}
