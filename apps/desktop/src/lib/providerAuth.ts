export type ProviderAuthKind = 'cli' | 'api_key';

export interface ApiKeyFieldMeta {
  label: string;
  placeholder: string;
}

export const API_KEY_FIELD_META: Record<string, ApiKeyFieldMeta> = {
  kimi_code: {
    label: 'Kimi Code / Moonshot 官方 Key',
    placeholder: '粘贴 sk-kimi-... (Coding 会员实时配额) 或 sk-... (Moonshot 余额)',
  },
  deepseek_harness: {
    label: 'DeepSeek 官方 API Key',
    placeholder: '粘贴 sk-... 查询 DeepSeek 余额与赠金',
  },
  qcode: {
    label: 'QCode 只读 OpenAPI Token / API Key',
    placeholder: '粘贴 qot_... 或 cr_... 查询用量限额',
  },
  minimax_code: {
    label: 'MiniMax 官方 API Key',
    placeholder: '粘贴 MiniMax Key 查询 Token Plan 余量',
  },
};

export function getProviderAuthKind(providerId: string): ProviderAuthKind | null {
  switch (providerId) {
    case 'antigravity':
    case 'claude_code':
    case 'codex':
      return 'cli';
    case 'kimi_code':
    case 'minimax_code':
    case 'qcode':
    case 'deepseek_harness':
      return 'api_key';
    default:
      return null;
  }
}

export function authPauseHeadline(providerId: string, label: string): string {
  return getProviderAuthKind(providerId) === 'api_key'
    ? `${label} 密钥已失效`
    : `${label} CLI 登录已失效`;
}

export function authPauseBadgeLabel(providerId: string): string {
  return getProviderAuthKind(providerId) === 'api_key' ? '密钥已失效' : '登录已失效';
}

export function authRecoveryActionLabel(providerId: string): string {
  return getProviderAuthKind(providerId) === 'api_key' ? '更新密钥' : '重新登录';
}
