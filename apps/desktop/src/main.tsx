import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { App } from './App';
import { installActionAnchorTracking } from './lib/actionAnchor';
import { installSlidingSelection } from './lib/slidingSelection';
import './styles/index.css';

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      retry: 1,
      refetchOnWindowFocus: false,
      staleTime: 4_000,
    },
  },
});

const viewParam =
  typeof window !== 'undefined' ? new URLSearchParams(window.location.search).get('view') : null;
const isAuxView = viewParam === 'tray' || viewParam === 'floating';

if (!isAuxView) {
  installActionAnchorTracking();
  installSlidingSelection();
}

const rootEl = document.getElementById('root');
if (rootEl) {
  createRoot(rootEl).render(
    <StrictMode>
      <QueryClientProvider client={queryClient}>
        <App />
      </QueryClientProvider>
    </StrictMode>
  );
}
