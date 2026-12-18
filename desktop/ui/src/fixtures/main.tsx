import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient } from '@tanstack/react-query';
import App from '@/App';
import type { WorkspaceId } from '@/state/workbench';
import '@/index.css';
import { makeFixtureClient, type FixtureScene } from './fakeClient';

const params = new URLSearchParams(window.location.search);
const scene: FixtureScene = params.get('scene') === 'estop' ? 'estop' : 'running';
const workspace = (params.get('ws') ?? 'now') as WorkspaceId;
const theme = params.get('theme') === 'light' ? 'light' : 'dark';
document.documentElement.dataset.theme = theme;

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App
      queryClient={new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } })}
      workbenchProps={{
        initialClient: makeFixtureClient(scene),
        initialTransportMode: 'TAURI_CONNECTED',
        initialWorkspace: workspace,
        disableAutoBootstrap: true,
      }}
    />
  </StrictMode>,
);
