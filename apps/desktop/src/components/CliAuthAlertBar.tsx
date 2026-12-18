import { useState } from 'react';
import { AlertTriangle, X } from 'lucide-react';
import type { ProviderConfig } from '../types/ipc';
import { providerDisplayName } from '../lib/format';
import {
  authPauseHeadline,
  authRecoveryActionLabel,
  getProviderAuthKind,
} from '../lib/providerAuth';

export interface CliAuthAlertBarProps {
  providers: ProviderConfig[];
  onRecoverAuth: (providerId: string) => void;
}

function formatAuthPauseReason(reason: string): string {
  const stripped = reason.replace(/^Compliance or configuration error:\s*/i, '').trim();
  return stripped || reason;
}

export function CliAuthAlertBar({ providers, onRecoverAuth }: CliAuthAlertBarProps) {
  const [dismissedReasons, setDismissedReasons] = useState<Record<string, string>>({});

  const pausedProviders = providers.filter((cfg) => {
    if (!cfg.enabled) return false;
    const reason = cfg.cli_auth_paused_reason?.trim();
    if (!reason) return false;
    if (getProviderAuthKind(cfg.provider_id) === null) return false;
    return dismissedReasons[cfg.provider_id] !== reason;
  });

  if (pausedProviders.length === 0) {
    return null;
  }

  return (
    <div className="space-y-1.5 px-6 pt-3">
      {pausedProviders.map((cfg) => {
        const reason = cfg.cli_auth_paused_reason?.trim() ?? '';
        const displayReason = formatAuthPauseReason(reason);
        const label = providerDisplayName(cfg.provider_id);
        const headline = authPauseHeadline(cfg.provider_id, label);
        const actionLabel = authRecoveryActionLabel(cfg.provider_id);

        return (
          <div
            key={cfg.provider_id}
            role="alert"
            className="flex items-center justify-between gap-3 px-3 py-2 rounded-md text-[12px]"
            style={{
              backgroundColor: 'color-mix(in srgb, var(--accent-amber) 12%, transparent)',
              border: '1px solid color-mix(in srgb, var(--accent-amber) 38%, transparent)',
              color: 'var(--text-primary)',
            }}
          >
            <div className="flex items-center gap-2 min-w-0">
              <AlertTriangle
                className="w-4 h-4 shrink-0"
                style={{ color: 'var(--accent-amber)' }}
              />
              <span className="font-medium shrink-0">{headline}</span>
              <span
                className="truncate text-[11.5px]"
                style={{ color: 'var(--text-secondary)' }}
                title={displayReason}
              >
                {displayReason}
              </span>
            </div>

            <div className="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                onClick={() => onRecoverAuth(cfg.provider_id)}
                className="px-2.5 py-1 rounded text-[11.5px] font-medium transition-opacity hover:opacity-90 cursor-pointer"
                style={{
                  backgroundColor: 'var(--accent-amber)',
                  color: '#141414',
                }}
              >
                {actionLabel}
              </button>
              <button
                type="button"
                aria-label="忽略提示"
                onClick={() =>
                  setDismissedReasons((prev) => ({
                    ...prev,
                    [cfg.provider_id]: reason,
                  }))
                }
                className="p-1 rounded transition-colors cursor-pointer"
                style={{ color: 'var(--text-muted)' }}
              >
                <X className="w-3.5 h-3.5" />
              </button>
            </div>
          </div>
        );
      })}
    </div>
  );
}
