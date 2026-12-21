import { useState } from 'react';
import { keepPreviousData, useQuery } from '@tanstack/react-query';
import { measureBrightness, veilOpacity } from '../lib/backdropVeil';
import { ipc } from '../lib/ipc';
import { useWorkspaceStore } from '../stores/workspaceStore';
import type { AppPreferences } from '../types/ipc';

/** The user's background picture as a URL; null when there is none, undefined while it loads. */
export function useBackgroundImage(
  preferences: AppPreferences | null | undefined
): string | null | undefined {
  const path = preferences?.bg_mode === 'image' ? preferences.bg_image_path : null;
  const { data, isError } = useQuery({
    queryKey: ['bg-image-data-url', path],
    queryFn: () => ipc.getBackgroundImageDataUrl(),
    enabled: Boolean(path),
    staleTime: Number.POSITIVE_INFINITY,
    placeholderData: keepPreviousData,
  });
  return path && !isError ? data : null;
}

/** The user's picture behind the workspace, veiled in the canvas color so text stays readable. */
export function WorkspaceBackdrop({ src }: { src: string }) {
  const theme = useWorkspaceStore((state) => state.resolvedTheme);
  const [brightness, setBrightness] = useState<number[] | null>(null);
  return (
    <div aria-hidden="true" data-testid="workspace-backdrop" className="workspace-backdrop">
      <img
        src={src}
        alt=""
        draggable={false}
        onLoad={(event) => setBrightness(measureBrightness(event.currentTarget))}
        style={{ opacity: brightness ? 1 : 0 }}
      />
      <div style={{ opacity: veilOpacity(brightness ?? [], theme) }} />
    </div>
  );
}
