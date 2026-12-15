import { useEffect, useState } from 'react';
import { AlertTriangle, LogIn, X } from 'lucide-react';
import type { ProviderConfig } from '../types/ipc';

export interface CliAuthAlertBarProps {
  providers: ProviderConfig[];
  onReloginAntigravity: () => void;
  onReloginClaude?: () => void;
}

function authPauseHeadline(providerId: string): string {
  switch (providerId) {
    case 'antigravity':
      return 'Antigravity 登录已失效，配额同步已暂停';
    case 'claude_code':
      return 'Claude Code 授权待恢复，配额同步已暂停';
    default:
      return `${providerId} 授权待恢复，配额同步已暂停`;
  }
}

export function CliAuthAlertBar({
  providers,
  onReloginAntigravity,
  onReloginClaude,
}: CliAuthAlertBarProps) {
  const [dismissedReasons, setDismissedReasons] = useState<Record<string, string>>({});

  useEffect(() => {
    setDismissedReasons((prev) => {
      let changed = false;
      const next: Record<string, string> = {};
      for (const [pid, dismissedReason] of Object.entries(prev)) {
        const cfg = providers.find((p) => p.provider_id === pid);
        const activeReason = cfg?.cli_auth_paused_reason?.trim();
        if (activeReason && activeReason === dismissedReason) {
          next[pid] = dismissedReason;
        } else {
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [providers]);

  const pausedProviders = providers.filter((cfg) => {
    const reason = cfg.cli_auth_paused_reason?.trim();
    if (!reason) return false;
    if (cfg.provider_id !== 'antigravity' && cfg.provider_id !== 'claude_code') return false;
    return dismissedReasons[cfg.provider_id] !== reason;
  });

  if (pausedProviders.length === 0) {
    return null;
  }

  return (
    <div className="space-y-2 mb-4" data-testid="cli-auth-alert-bar">
      {pausedProviders.map((cfg) => {
        const reason = cfg.cli_auth_paused_reason?.trim() ?? '';
        const isAntigravity = cfg.provider_id === 'antigravity';
        const handleRelogin = isAntigravity
          ? onReloginAntigravity
          : onReloginClaude ?? onReloginAntigravity;

        return (
          <div
            key={cfg.provider_id}
            role="alert"
            className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5 rounded-lg text-[12px]"
            style={{
              backgroundColor: 'var(--bg-elevated)',
              border: '1px solid var(--accent-rose)',
              color: 'var(--text-primary)',
            }}
          >
            <div className="flex items-center gap-2 min-w-0">
              <AlertTriangle
                className="w-4 h-4 shrink-0"
                style={{ color: 'var(--accent-rose)' }}
              />
              <span className="font-medium">{authPauseHeadline(cfg.provider_id)}</span>
            </div>

            <div className="flex items-center gap-2 shrink-0">
              <button
                type="button"
                onClick={handleRelogin}
                className="btn-primary inline-flex items-center gap-1.5 px-2.5 py-1 rounded-md text-[11.5px] font-medium cursor-pointer"
                style={{
                  backgroundColor: 'var(--accent-primary)',
                  color: 'var(--accent-primary-fg)',
                }}
              >
                <LogIn className="w-3 h-3" />
                <span>重新登录</span>
              </button>
              <button
                type="button"
                aria-label={`关闭 ${cfg.provider_id} 登录提示`}
                onClick={() =>
                  setDismissedReasons((prev) => ({
                    ...prev,
                    [cfg.provider_id]: reason,
                  }))
                }
                className="btn-interactive p-1 rounded-md cursor-pointer"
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
