import { useCallback, useEffect, useRef, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { CheckCircle2, ExternalLink, KeyRound, Loader2, RefreshCw, X } from 'lucide-react';
import type { CliLoginSessionStatus } from '../types/ipc';
import { ipc } from '../lib/ipc';
import { providerDisplayName } from '../lib/format';
import { API_KEY_FIELD_META, getProviderAuthKind } from '../lib/providerAuth';

export interface ProviderAuthModalProps {
  providerId: string | null;
  onClose: () => void;
}

const POLL_INTERVAL_MS = 1200;

export function ProviderAuthModal({ providerId, onClose }: ProviderAuthModalProps) {
  const queryClient = useQueryClient();
  const authKind = providerId ? getProviderAuthKind(providerId) : null;

  const [session, setSession] = useState<CliLoginSessionStatus | null>(null);
  const [codeInput, setCodeInput] = useState('');
  const [showCodeFallback, setShowCodeFallback] = useState(false);
  const [cliBusy, setCliBusy] = useState(false);
  const [cliError, setCliError] = useState<string | null>(null);
  const [attemptSeq, setAttemptSeq] = useState(0);

  const [apiKeyInput, setApiKeyInput] = useState('');
  const [savingKey, setSavingKey] = useState(false);
  const [keyError, setKeyError] = useState<string | null>(null);
  const [keyVerified, setKeyVerified] = useState(false);

  const activeSessionRef = useRef<{ providerId: string; state: string } | null>(null);
  const modalOpEpochRef = useRef(0);
  const inFlightPollRef = useRef<Promise<CliLoginSessionStatus | null> | null>(null);

  const invalidateAuthQueries = useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ['bootstrap'] });
    void queryClient.invalidateQueries({ queryKey: ['provider_configs'] });
    void queryClient.invalidateQueries({ queryKey: ['provider-configs'] });
    void queryClient.invalidateQueries({ queryKey: ['provider_balances'] });
    void queryClient.invalidateQueries({ queryKey: ['provider-balances'] });
    void queryClient.invalidateQueries({ queryKey: ['quota_plans'] });
    void queryClient.invalidateQueries({ queryKey: ['quota-plans'] });
    void queryClient.invalidateQueries({ queryKey: ['accounts'] });
    void queryClient.invalidateQueries({ queryKey: ['usage'] });
  }, [queryClient]);

  useEffect(() => {
    if (!providerId) {
      activeSessionRef.current = null;
      return;
    }
    if (session) {
      activeSessionRef.current = { providerId, state: session.state };
    }
  }, [providerId, session]);

  const cancelPendingCliSession = useCallback((pid: string | null) => {
    if (!pid) return;
    const current = activeSessionRef.current;
    if (
      current &&
      current.providerId === pid &&
      current.state !== 'succeeded' &&
      current.state !== 'failed'
    ) {
      activeSessionRef.current = null;
      void ipc.cancelProviderCliLogin(pid).catch(() => {});
    }
  }, []);

  const handleClose = useCallback(() => {
    modalOpEpochRef.current += 1;
    if (authKind === 'cli') {
      cancelPendingCliSession(providerId);
    }
    onClose();
  }, [authKind, cancelPendingCliSession, onClose, providerId]);

  useEffect(() => {
    if (!providerId || !authKind) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        handleClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [providerId, authKind, handleClose]);

  // Reset modal local state whenever target provider or retry sequence changes
  useEffect(() => {
    const opEpoch = ++modalOpEpochRef.current;
    inFlightPollRef.current = null;
    setCodeInput('');
    setShowCodeFallback(false);
    setCliError(null);
    setApiKeyInput('');
    setSavingKey(false);
    setKeyError(null);
    setKeyVerified(false);

    if (!providerId || authKind !== 'cli') {
      setSession(null);
      setCliBusy(false);
      return;
    }

    let cancelled = false;
    setSession({
      provider_id: providerId,
      session_id: '',
      state: 'starting',
      auth_url: null,
      supports_code_input: providerId === 'antigravity' || providerId === 'claude_code',
      expires_at_ms: null,
      message: `正在启动 ${providerDisplayName(providerId)} 登录流程…`,
      error: null,
    });
    activeSessionRef.current = { providerId, state: 'starting' };
    setCliBusy(true);

    void ipc
      .startProviderCliLogin(providerId)
      .then((next) => {
        if (cancelled || modalOpEpochRef.current !== opEpoch) return;
        setSession(next);
        activeSessionRef.current = { providerId, state: next.state };
        if (next.state === 'failed') {
          setCliError(next.error ?? next.message ?? 'CLI 登录失败');
        } else if (next.state === 'succeeded') {
          invalidateAuthQueries();
        }
      })
      .catch((err) => {
        if (cancelled || modalOpEpochRef.current !== opEpoch) return;
        const message = err instanceof Error ? err.message : String(err);
        setCliError(message);
        setSession((prev) =>
          prev
            ? { ...prev, state: 'failed', error: message }
            : {
                provider_id: providerId,
                session_id: '',
                state: 'failed',
                auth_url: null,
                supports_code_input: false,
                expires_at_ms: null,
                message: null,
                error: message,
              }
        );
        activeSessionRef.current = { providerId, state: 'failed' };
      })
      .finally(() => {
        if (!cancelled && modalOpEpochRef.current === opEpoch) {
          setCliBusy(false);
        }
      });

    return () => {
      cancelled = true;
      modalOpEpochRef.current += 1;
      cancelPendingCliSession(providerId);
    };
  }, [providerId, authKind, attemptSeq, invalidateAuthQueries, cancelPendingCliSession]);

  // Sequential polling while starting, awaiting browser callback, or waiting with optional code fallback
  useEffect(() => {
    if (!providerId || authKind !== 'cli' || !session?.session_id) return;
    if (
      session.state !== 'starting' &&
      session.state !== 'awaiting_browser' &&
      session.state !== 'awaiting_code'
    ) {
      return;
    }

    let cancelled = false;
    let timerId: ReturnType<typeof setTimeout> | null = null;
    const sessionId = session.session_id;
    const pollEpoch = modalOpEpochRef.current;

    const tick = () => {
      timerId = setTimeout(async () => {
        if (cancelled || modalOpEpochRef.current !== pollEpoch) return;
        const pollPromise = ipc.pollProviderCliLogin(providerId, sessionId);
        const tracked = pollPromise.then(
          (res) => res,
          () => null
        );
        inFlightPollRef.current = tracked;
        try {
          const next = await pollPromise;
          if (inFlightPollRef.current === tracked) {
            inFlightPollRef.current = null;
          }
          if (cancelled || modalOpEpochRef.current !== pollEpoch) return;
          setSession((prev) => ({
            ...next,
            message: next.message ?? prev?.message ?? null,
          }));
          activeSessionRef.current = { providerId, state: next.state };
          if (next.state === 'failed') {
            setCliError(next.error ?? next.message ?? 'CLI 登录失败');
            return;
          }
          if (next.state === 'succeeded') {
            invalidateAuthQueries();
            return;
          }
          if (
            next.state === 'starting' ||
            next.state === 'awaiting_browser' ||
            next.state === 'awaiting_code'
          ) {
            tick();
          }
        } catch (err) {
          if (inFlightPollRef.current === tracked) {
            inFlightPollRef.current = null;
          }
          if (cancelled || modalOpEpochRef.current !== pollEpoch) return;
          const message = err instanceof Error ? err.message : String(err);
          setCliError(message);
          setSession((prev) => (prev ? { ...prev, state: 'failed', error: message } : prev));
          activeSessionRef.current = { providerId, state: 'failed' };
        }
      }, POLL_INTERVAL_MS);
    };

    tick();

    return () => {
      cancelled = true;
      if (timerId !== null) {
        clearTimeout(timerId);
      }
    };
  }, [providerId, authKind, session?.session_id, session?.state, invalidateAuthQueries]);

  if (!providerId || !authKind) {
    return null;
  }

  const label = providerDisplayName(providerId);

  const handleOpenBrowser = async () => {
    if (!providerId) return;
    const opEpoch = modalOpEpochRef.current;
    setCliError(null);
    try {
      await ipc.openProviderCliLoginUrl(providerId);
    } catch (err) {
      if (modalOpEpochRef.current !== opEpoch) return;
      setCliError(err instanceof Error ? err.message : String(err));
    }
  };

  const handleSubmitCode = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!providerId || !session?.session_id || !codeInput.trim() || cliBusy) return;

    const prevState = session.state;
    const pendingPoll = inFlightPollRef.current;
    const submitEpoch = ++modalOpEpochRef.current;
    setCliBusy(true);
    setCliError(null);
    setSession((prev) => (prev ? { ...prev, state: 'submitting' } : prev));
    try {
      if (pendingPoll) {
        const pollResult = await pendingPoll;
        if (modalOpEpochRef.current !== submitEpoch) return;
        if (pollResult && (pollResult.state === 'succeeded' || pollResult.state === 'failed')) {
          setSession((prev) => ({
            ...pollResult,
            message: pollResult.message ?? prev?.message ?? null,
          }));
          activeSessionRef.current = { providerId, state: pollResult.state };
          if (pollResult.state === 'succeeded') {
            invalidateAuthQueries();
          } else {
            setCliError(pollResult.error ?? pollResult.message ?? 'CLI 登录失败');
          }
          return;
        }
      }

      const next = await ipc.submitProviderCliLoginCode(
        providerId,
        session.session_id,
        codeInput.trim()
      );
      if (modalOpEpochRef.current !== submitEpoch) return;
      setSession(next);
      activeSessionRef.current = { providerId, state: next.state };
      if (next.state === 'succeeded') {
        invalidateAuthQueries();
      } else if (next.state === 'failed') {
        setCliError(next.error ?? next.message ?? '授权码校验失败');
      }
    } catch (err) {
      if (modalOpEpochRef.current !== submitEpoch) return;
      const message = err instanceof Error ? err.message : String(err);
      setCliError(message);
      setSession((prev) => (prev ? { ...prev, state: prevState } : prev));
    } finally {
      if (modalOpEpochRef.current === submitEpoch) {
        setCliBusy(false);
      }
    }
  };

  const handleSubmitApiKey = async (event: React.FormEvent) => {
    event.preventDefault();
    const trimmed = apiKeyInput.trim();
    if (!trimmed || savingKey) return;

    const saveEpoch = ++modalOpEpochRef.current;
    setSavingKey(true);
    setKeyError(null);
    try {
      await ipc.setProviderApiKey(providerId, trimmed, true);
      invalidateAuthQueries();
      if (modalOpEpochRef.current !== saveEpoch) return;
      setKeyVerified(true);
    } catch (err) {
      invalidateAuthQueries();
      if (modalOpEpochRef.current !== saveEpoch) return;
      setKeyError(err instanceof Error ? err.message : String(err));
    } finally {
      if (modalOpEpochRef.current === saveEpoch) {
        setSavingKey(false);
      }
    }
  };

  const showCliCodeInput =
    authKind === 'cli' &&
    session?.state !== 'succeeded' &&
    session?.state !== 'failed' &&
    (session?.state === 'awaiting_code' ||
      session?.state === 'submitting' ||
      (providerId === 'claude_code' && showCodeFallback && Boolean(session?.session_id)));

  const fieldMeta = API_KEY_FIELD_META[providerId] ?? {
    label: `${label} API Key`,
    placeholder: '粘贴官方 API Key',
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ backgroundColor: 'rgba(0, 0, 0, 0.56)' }}
      onClick={handleClose}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="provider-auth-modal-title"
        className="w-full max-w-md rounded-lg shadow-xl overflow-hidden"
        style={{
          backgroundColor: 'var(--bg-surface)',
          border: '1px solid var(--border-subtle)',
          color: 'var(--text-primary)',
        }}
        onClick={(e) => e.stopPropagation()}
      >
        <div
          className="flex items-center justify-between px-4 py-3"
          style={{ borderBottom: '1px solid var(--border-hairline)' }}
        >
          <div className="flex items-center gap-2">
            {authKind === 'api_key' && (
              <KeyRound className="w-4 h-4" style={{ color: 'var(--accent-blue)' }} />
            )}
            <h2 id="provider-auth-modal-title" className="text-[13.5px] font-semibold">
              {authKind === 'api_key' ? `${label} 密钥更新` : `${label} 登录`}
            </h2>
          </div>
          <button
            type="button"
            aria-label="关闭窗口"
            onClick={handleClose}
            className="p-1 rounded transition-colors cursor-pointer"
            style={{ color: 'var(--text-muted)' }}
          >
            <X className="w-4 h-4" />
          </button>
        </div>

        <div className="p-4 space-y-3 text-[12.5px]">
          {authKind === 'cli' ? (
            <>
              <div
                className="px-3 py-2.5 rounded-md space-y-2"
                style={{
                  backgroundColor: 'var(--bg-elevated)',
                  border: '1px solid var(--border-hairline)',
                }}
              >
                <div className="flex items-center gap-2">
                  {session?.state === 'succeeded' ? (
                    <CheckCircle2
                      className="w-4 h-4 shrink-0"
                      style={{ color: 'var(--accent-emerald)' }}
                    />
                  ) : session?.state !== 'failed' && !cliError ? (
                    <Loader2
                      className="w-4 h-4 shrink-0 animate-spin"
                      style={{ color: 'var(--accent-blue)' }}
                    />
                  ) : null}
                  <span className="font-medium">
                    {session?.state === 'succeeded'
                      ? `${label} 登录成功`
                      : session?.message ?? `等待 ${label} 完成授权`}
                  </span>
                </div>

                {session?.auth_url && session.state !== 'succeeded' && (
                  <div className="flex items-center gap-2 pt-1">
                    <button
                      type="button"
                      onClick={() => void handleOpenBrowser()}
                      className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded text-[11.5px] font-medium cursor-pointer"
                      style={{
                        backgroundColor: 'var(--bg-hover)',
                        border: '1px solid var(--border-subtle)',
                        color: 'var(--text-primary)',
                      }}
                    >
                      <ExternalLink className="w-3.5 h-3.5" />
                      打开浏览器授权页
                    </button>

                    {providerId === 'claude_code' &&
                      session.supports_code_input &&
                      session.state === 'awaiting_browser' &&
                      !showCodeFallback && (
                        <button
                          type="button"
                          onClick={() => setShowCodeFallback(true)}
                          className="px-2 py-1 rounded text-[11.5px] cursor-pointer"
                          style={{ color: 'var(--text-secondary)' }}
                        >
                          粘贴授权码
                        </button>
                      )}
                  </div>
                )}
              </div>

              {cliError && (
                <div
                  className="px-3 py-2 rounded-md text-[12px]"
                  style={{
                    backgroundColor: 'color-mix(in srgb, var(--accent-red) 10%, transparent)',
                    border: '1px solid color-mix(in srgb, var(--accent-red) 35%, transparent)',
                    color: 'var(--accent-red)',
                  }}
                >
                  {cliError}
                </div>
              )}

              {showCliCodeInput && (
                <form onSubmit={(e) => void handleSubmitCode(e)} className="space-y-2">
                  <label className="block text-[12px] font-medium" htmlFor="cli-auth-code-input">
                    授权码
                  </label>
                  <input
                    id="cli-auth-code-input"
                    type="text"
                    value={codeInput}
                    onChange={(e) => setCodeInput(e.target.value)}
                    placeholder="粘贴浏览器返回的授权码或回调链接"
                    autoFocus
                    className="w-full px-3 py-2 rounded-md text-[12.5px] outline-none"
                    style={{
                      backgroundColor: 'var(--bg-elevated)',
                      border: '1px solid var(--border-subtle)',
                      color: 'var(--text-primary)',
                    }}
                  />
                  <div className="flex items-center justify-end gap-2 pt-1">
                    <button
                      type="button"
                      onClick={handleClose}
                      className="px-3 py-1.5 rounded-md text-[12px] cursor-pointer"
                      style={{
                        backgroundColor: 'var(--bg-hover)',
                        color: 'var(--text-secondary)',
                      }}
                    >
                      取消
                    </button>
                    <button
                      type="submit"
                      disabled={cliBusy || !codeInput.trim()}
                      className="px-3 py-1.5 rounded-md text-[12px] font-medium disabled:opacity-50 cursor-pointer"
                      style={{
                        backgroundColor: 'var(--accent-blue)',
                        color: '#ffffff',
                      }}
                    >
                      {cliBusy ? '验证中…' : '提交授权码'}
                    </button>
                  </div>
                </form>
              )}

              {!showCliCodeInput && (
                <div className="flex items-center justify-end gap-2 pt-1">
                  {session?.state === 'failed' || cliError ? (
                    <>
                      <button
                        type="button"
                        onClick={handleClose}
                        className="px-3 py-1.5 rounded-md text-[12px] cursor-pointer"
                        style={{
                          backgroundColor: 'var(--bg-hover)',
                          color: 'var(--text-secondary)',
                        }}
                      >
                        关闭
                      </button>
                      <button
                        type="button"
                        onClick={() => setAttemptSeq((n) => n + 1)}
                        className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-md text-[12px] font-medium cursor-pointer"
                        style={{
                          backgroundColor: 'var(--accent-blue)',
                          color: '#ffffff',
                        }}
                      >
                        <RefreshCw className="w-3.5 h-3.5" />
                        重试登录
                      </button>
                    </>
                  ) : session?.state === 'succeeded' ? (
                    <button
                      type="button"
                      onClick={handleClose}
                      className="px-3 py-1.5 rounded-md text-[12px] font-medium cursor-pointer"
                      style={{
                        backgroundColor: 'var(--accent-emerald)',
                        color: '#ffffff',
                      }}
                    >
                      完成
                    </button>
                  ) : (
                    <button
                      type="button"
                      onClick={handleClose}
                      className="px-3 py-1.5 rounded-md text-[12px] cursor-pointer"
                      style={{
                        backgroundColor: 'var(--bg-hover)',
                        color: 'var(--text-secondary)',
                      }}
                    >
                      取消
                    </button>
                  )}
                </div>
              )}
            </>
          ) : (
            <form onSubmit={(e) => void handleSubmitApiKey(e)} className="space-y-3">
              {keyVerified ? (
                <div
                  className="flex items-center gap-2 px-3 py-2.5 rounded-md"
                  style={{
                    backgroundColor: 'color-mix(in srgb, var(--accent-emerald) 10%, transparent)',
                    border: '1px solid color-mix(in srgb, var(--accent-emerald) 35%, transparent)',
                    color: 'var(--accent-emerald)',
                  }}
                >
                  <CheckCircle2 className="w-4 h-4 shrink-0" />
                  <span className="font-medium">{label} 密钥已验证并恢复同步</span>
                </div>
              ) : (
                <div className="space-y-1.5">
                  <label
                    className="block text-[12px] font-medium"
                    htmlFor="provider-api-key-modal-input"
                  >
                    {fieldMeta.label}
                  </label>
                  <input
                    id="provider-api-key-modal-input"
                    type="password"
                    autoComplete="off"
                    autoFocus
                    value={apiKeyInput}
                    onChange={(e) => setApiKeyInput(e.target.value)}
                    placeholder={fieldMeta.placeholder}
                    className="w-full px-3 py-2 rounded-md text-[12.5px] outline-none"
                    style={{
                      backgroundColor: 'var(--bg-elevated)',
                      border: '1px solid var(--border-subtle)',
                      color: 'var(--text-primary)',
                    }}
                  />
                </div>
              )}

              {keyError && (
                <div
                  className="px-3 py-2 rounded-md text-[12px]"
                  style={{
                    backgroundColor: 'color-mix(in srgb, var(--accent-red) 10%, transparent)',
                    border: '1px solid color-mix(in srgb, var(--accent-red) 35%, transparent)',
                    color: 'var(--accent-red)',
                  }}
                >
                  {keyError}
                </div>
              )}

              <div className="flex items-center justify-end gap-2 pt-1">
                {keyVerified ? (
                  <button
                    type="button"
                    onClick={handleClose}
                    className="px-3 py-1.5 rounded-md text-[12px] font-medium cursor-pointer"
                    style={{
                      backgroundColor: 'var(--accent-emerald)',
                      color: '#ffffff',
                    }}
                  >
                    完成
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      onClick={handleClose}
                      className="px-3 py-1.5 rounded-md text-[12px] cursor-pointer"
                      style={{
                        backgroundColor: 'var(--bg-hover)',
                        color: 'var(--text-secondary)',
                      }}
                    >
                      取消
                    </button>
                    <button
                      type="submit"
                      disabled={savingKey || !apiKeyInput.trim()}
                      className="px-3 py-1.5 rounded-md text-[12px] font-medium disabled:opacity-50 cursor-pointer"
                      style={{
                        backgroundColor: 'var(--accent-blue)',
                        color: '#ffffff',
                      }}
                    >
                      {savingKey ? '验证中…' : '验证并保存'}
                    </button>
                  </>
                )}
              </div>
            </form>
          )}
        </div>
      </div>
    </div>
  );
}
