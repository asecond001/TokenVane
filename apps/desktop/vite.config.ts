import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { defineConfig, type Plugin } from 'vitest/config';
import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';

/**
 * Rewrite barrel imports from `lucide-react` into direct `lucide-react/icons/<slug>`
 * imports using the package's own ESM export map so Vite/Vitest skip parsing 1,700+ unused icon files.
 */
function lucideDirectImports(): Plugin {
  const iconSlugByExport = new Map<string, string>();
  try {
    const req = createRequire(import.meta.url);
    const cjsEntry = req.resolve('lucide-react');
    const esmEntry = path.resolve(path.dirname(cjsEntry), '../esm/lucide-react.js');
    const source = fs.readFileSync(esmEntry, 'utf8');
    const lineRe = /^export\s*\{([^}]+)\}\s*from\s*'\.\/icons\/([^']+)\.js';/gm;
    let match: RegExpExecArray | null;
    while ((match = lineRe.exec(source)) !== null) {
      const specifiers = match[1];
      const slug = match[2];
      const asRe = /\bdefault\s+as\s+([A-Za-z0-9_$]+)/g;
      let asMatch: RegExpExecArray | null;
      while ((asMatch = asRe.exec(specifiers)) !== null) {
        iconSlugByExport.set(asMatch[1], slug);
      }
    }
  } catch {
    // Fallback cleanly to barrel imports if package layout differs.
  }

  const importRe = /^import\s*\{([^}]*)\}\s*from\s*['"]lucide-react['"];?/gm;

  return {
    name: 'tokenvane-lucide-direct-imports',
    enforce: 'pre',
    transform(code, id) {
      if (iconSlugByExport.size === 0) return null;
      const cleanId = id.split('?')[0];
      if (cleanId.includes('node_modules') || !/\.(?:ts|tsx|js|jsx)$/.test(cleanId)) {
        return null;
      }
      if (!code.includes('lucide-react')) return null;

      let changed = false;
      const next = code.replace(importRe, (full, body: string) => {
        const parts = body
          .split(',')
          .map((p) => p.trim())
          .filter(Boolean);
        if (parts.length === 0) return full;

        const replacements: string[] = [];
        for (const part of parts) {
          if (/^type\s+/.test(part)) return full;
          const m = part.match(/^([A-Za-z0-9_$]+)(?:\s+as\s+([A-Za-z0-9_$]+))?$/);
          if (!m) return full;
          const exported = m[1];
          const local = m[2] ?? exported;
          const slug = iconSlugByExport.get(exported);
          if (!slug) return full;
          replacements.push(`import ${local} from 'lucide-react/icons/${slug}';`);
        }

        changed = true;
        return replacements.join('\n');
      });

      return changed ? { code: next, map: null } : null;
    },
  };
}

export default defineConfig({
  plugins: [lucideDirectImports(), react(), tailwindcss()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ['**/src-tauri/**'],
    },
  },
  build: {
    target: 'es2022',
    reportCompressedSize: false,
    rollupOptions: {
      output: {
        // Keep the chart engine in its own long-lived chunk so the tray and
        // floating windows (which never draw ECharts) skip it entirely.
        manualChunks(id) {
          if (id.includes('node_modules/zrender')) {
            return 'zrender';
          }
          if (id.includes('node_modules/echarts')) {
            return 'echarts';
          }
          return undefined;
        },
      },
    },
  },
  test: {
    environment: 'jsdom',
    globals: true,
    setupFiles: ['./src/__tests__/setup.ts'],
    css: {
      include: [/\?raw$/],
    },
  },
});
