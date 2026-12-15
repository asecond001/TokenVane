import { type FormEvent, useCallback, useEffect, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { useQueryClient } from '@tanstack/react-query';
import { Check, Copy, ExternalLink, KeyRound, RefreshCw, X } from 'lucide-react';
import { ipc } from '../lib/ipc';
import { TRAY_SUMMARY_QUERY_KEY } from '../lib/queryKeys';
import type { CliLoginSessionStatus } from '../types/ipc';

export interface AntigravityLoginModalProps {
  open: boolean;
  onClose: () => void;
}

type ModalPhase = 'starting' | 'awaiting_code' | 'submitting' | 'failed';

export function AntigravityLoginModal({ open, onClose }: AntigravityLoginModalProps) {
  const queryClient = useQueryClient();
  const requestSeqRef = useRef(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  const [phase, setPhase] = useState<ModalPhase>('starting');
  const [session, setSession] = useState<CliLoginSessionStatus | null>(null);
  const [codeInput, setCodeInput] = useState('');
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);
  const [nowMs, setNowMs] = useState(() => Date.now());

  const invalidateAfterLogin = useCallback(async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['bootstrap'] }),
      queryClient.invalidateQueries({ queryKey: ['provider-configs'] }),
      queryClient.invalidateQueries({ queryKey: ['subscriptions'] }),
      queryClient.invalidateQueries({ queryKey: ['observed-rate-limits'] }),
      queryClient.invalidateQueries({ queryKey: ['observed_rate_limits'] }),
      queryClient.invalidateQueries({ queryKey: ['provider-balances'] }),
      queryClient.invalidateQueries({ queryKey: ['overview'] }),
      queryClient.invalidateQueries({ queryKey: [TRAY_SUMMARY_QUERY_KEY] }),
    ]);
  }, [queryClient]);

  const startLoginSession = useCallback(async () => {
    const seq = ++requestSeqRef.current;
    setPhase('starting');
    setSession(null);
    setCodeInput('');
    setErrorMsg(null);
    setCopied(false);
    setNowMs(Date.now());

    try {
      const next = await ipc.startAntigravityCliLogin();
      if (seq !== requestSeqRef.current) return;

      if (next.state === 'succeeded') {
        await invalidateAfterLogin();
        onClose();
        return;
      }

      if (next.state === 'failed') {
        setSession(next);
        setPhase('failed');
        setErrorMsg(next.error ?? '无法启动 Antigravity 浏览器登录');
        return;
      }

      setSession(next);
      setPhase('awaiting_code');
      setNowMs(Date.now());
    } catch (err: unknown) {
      if (seq !== requestSeqRef.current) return;
      setPhase('failed');
      setErrorMsg(err instanceof Error ? err.message : String(err));
    }
  }, [invalidateAfterLogin, onClose]);

  const handleCancel = useCallback(() => {
    requestSeqRef.current += 1;
    void ipc.cancelAntigravityCliLogin().catch(() => {});
    onClose();
  }, [onClose]);

  useEffect(() => {
    if (!open) {
      requestSeqRef.current += 1;
      return;
    }
    void startLoginSession();
  }, [open, startLoginSession]);

  useEffect(() => {
    if (!open || phase !== 'awaiting_code') return;
    inputRef.current?.focus();
    const timer = window.setInterval(() => {
      setNowMs(Date.now());
    }, 1000);
    return () => window.clearInterval(timer);
  }, [open, phase]);

  useEffect(() => {
    if (!open) return;
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        handleCancel();
      }
    };
    document.addEventListener('keydown', handleKey);
    return () => document.removeEventListener('keydown', handleKey);
  }, [open, handleCancel]);

  if (!open) {
    return null;
  }

  const remainingSecs =
    session?.expires_at_ms !== null && session?.expires_at_ms !== undefined
      ? Math.max(0, Math.ceil((session.expires_at_ms - nowMs) / 1000))
      : null;
  const expired = remainingSecs !== null && remainingSecs <= 0;
  const canSubmit =
    phase === 'awaiting_code' &&
    Boolean(session?.session_id) &&
    codeInput.trim().length > 0 &&
    !expired;

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    if (!canSubmit || !session) return;

    const seq = ++requestSeqRef.current;
    setPhase('submitting');
    setErrorMsg(null);
    try {
      const res = await ipc.submitAntigravityCliLoginCode(session.session_id, codeInput);
      if (seq !== requestSeqRef.current) return;

      if (res.state === 'succeeded') {
        await invalidateAfterLogin();
        onClose();
        return;
      }

      setSession(res);
      setPhase('failed');
      setErrorMsg(res.error ?? '授权码校验失败，请重新打开浏览器再次登录');
    } catch (err: unknown) {
      if (seq !== requestSeqRef.current) return;
      setPhase('awaiting_code');
      setErrorMsg(err instanceof Error ? err.message : String(err));
    }
  };

  const handleCopyUrl = async () => {
    if (!session?.auth_url || typeof navigator === 'undefined' || !navigator.clipboard?.writeText) {
      return;
    }
    try {
      await navigator.clipboard.writeText(session.auth_url);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1800);
    } catch {
      // Ignore clipboard failures in restricted test environments
    }
  };

  const countdownColor =
    expired || (remainingSecs !== null && remainingSecs <= 10)
      ? 'var(--accent-rose)'
      : 'var(--text-secondary)';

  const content = (
    <div
      className="fixed inset-0 z-[80] flex items-center justify-center p-4"
      style={{ backgroundColor: 'rgba(0, 0, 0, 0.45)' }}
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) handleCancel();
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Antigravity 重新登录"
        className="liquid-popover flex flex-col w-[440px] max-w-full"
      >
        <div
          className="flex items-center justify-between px-4 py-3"
          style={{ borderBottom: '1px solid var(--border-hairline)' }}
        >
          <div className="flex items-center gap-2">
            <KeyRound className="w-4 h-4" style={{ color: 'var(--accent-primary)' }} />
            <span className="text-[13px] font-semibold">Antigravity 浏览器授权</span>
          </div>
          <button
            type="button"
            aria-label="关闭登录弹窗"
            onClick={handleCancel}
            className="btn-interactive p-1 rounded-md cursor-pointer"
            style={{ color: 'var(--text-muted)' }}
          >
            <X className="w-3.5 h-3.5" />
          </button>
        </div>

        <form onSubmit={(e) => void handleSubmit(e)} className="p-4 space-y-3.5">
          <div className="flex items-center justify-between gap-2 text-[12px]">
            <span style={{ color: 'var(--text-secondary)' }}>
              {phase === 'starting'
                ? '正在准备浏览器登录会话…'
                : phase === 'submitting'
                  ? '正在验证授权码…'
                  : session?.message ?? '完成浏览器登录后粘贴授权码'}
            </span>
            {remainingSecs !== null && (
              <span
                className="tabular-nums font-medium shrink-0"
                style={{ color: countdownColor }}
              >
                {expired ? '会话已超时' : `剩余 ${remainingSecs}s`}
              </span>
            )}
          </div>

          <div>
            <label
              htmlFor="antigravity-auth-code"
              className="block text-[11.5px] mb-1"
              style={{ color: 'var(--text-secondary)' }}
            >
              授权码
            </label>
            <input
              ref={inputRef}
              id="antigravity-auth-code"
              type="text"
              value={codeInput}
              onChange={(e) => setCodeInput(e.target.value)}
              placeholder="粘贴浏览器登录后获取的授权码"
              disabled={phase === 'starting' || phase === 'submitting'}
              className="w-full px-2.5 py-1.5 text-[12px] rounded-lg outline-none tabular-nums"
              style={{
                backgroundColor: 'var(--bg-input)',
                border: '1px solid var(--border-subtle)',
                color: 'var(--text-primary)',
              }}
            />
          </div>

          {(errorMsg || expired) && (
            <div
              role="alert"
              className="px-3 py-2 rounded-lg text-[11.5px]"
              style={{
                backgroundColor: 'var(--bg-elevated)',
                border: '1px solid var(--accent-rose)',
                color: 'var(--accent-rose)',
              }}
            >
              {errorMsg ?? '登录会话已超时，请点击重新打开浏览器再次登录'}
            </div>
          )}

          <div
            className="pt-3 flex flex-wrap items-center gap-2"
            style={{ borderTop: '1px solid var(--border-hairline)' }}
          >
            <button
              type="submit"
              disabled={!canSubmit}
              className="btn-primary inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-[12px] font-medium cursor-pointer disabled:opacity-50"
              style={{
                backgroundColor: 'var(--accent-primary)',
                color: 'var(--accent-primary-fg)',
              }}
            >
              {phase === 'submitting' ? (
                <RefreshCw className="w-3.5 h-3.5 animate-spin" />
              ) : (
                <Check className="w-3.5 h-3.5" />
              )}
              <span>{phase === 'submitting' ? '提交中…' : '提交授权码'}</span>
            </button>

            <button
              type="button"
              disabled={phase === 'starting' || phase === 'submitting'}
              onClick={() => void startLoginSession()}
              className="btn-interactive bg-[var(--bg-elevated)] inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] cursor-pointer disabled:opacity-50"
              style={{
                border: '1px solid var(--border-subtle)',
                color: 'var(--text-primary)',
              }}
            >
              <ExternalLink className="w-3.5 h-3.5" />
              <span>重新打开浏览器</span>
            </button>

            {session?.auth_url && (
              <button
                type="button"
                onClick={() => void handleCopyUrl()}
                className="btn-interactive bg-[var(--bg-elevated)] inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[12px] cursor-pointer"
                style={{
                  border: '1px solid var(--border-subtle)',
                  color: 'var(--text-secondary)',
                }}
              >
                {copied ? <Check className="w-3.5 h-3.5" /> : <Copy className="w-3.5 h-3.5" />}
                <span>{copied ? '已复制' : '复制链接'}</span>
              </button>
            )}

            <button
              type="button"
              onClick={handleCancel}
              className="btn-interactive bg-[var(--bg-elevated)] px-3 py-1.5 rounded-lg text-[12px] cursor-pointer ml-auto"
              style={{
                border: '1px solid var(--border-subtle)',
                color: 'var(--text-secondary)',
              }}
            >
              取消
            </button>
          </div>
        </form>
      </div>
    </div>
  );

  if (typeof document === 'undefined') {
    return content;
  }
  return createPortal(content, document.body);
}
