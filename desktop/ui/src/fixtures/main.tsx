import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { QueryClient } from '@tanstack/react-query';
import App from '@/App';
import { WORKSPACE_META, type WorkspaceId } from '@/state/workbench';
import '@/index.css';
import { makeFixtureClient, type FixtureControl, type FixtureScene } from './fakeClient';
import { FIXTURE_DATA, type FixtureData } from './sceneData';

const params = new URLSearchParams(window.location.search);
const sceneParam = params.get('scene');
const scene: FixtureScene = sceneParam === 'estop' || sceneParam === 'idle' ? sceneParam : 'running';
// `?data=hard|stale|error|unknown|empty` picks the canned read model (see sceneData.ts); omitted keeps the small default set.
const dataParam = params.get('data');
const data: FixtureData = FIXTURE_DATA.find((d) => d === dataParam) ?? 'default';
const wsParam = params.get('ws') ?? 'now';
const workspace: WorkspaceId = wsParam in WORKSPACE_META ? (wsParam as WorkspaceId) : 'now';
const theme = params.get('theme') === 'light' ? 'light' : 'dark';
document.documentElement.dataset.theme = theme;

// `?session=<id>` clicks that session's row once the list has drawn, as a person would; the closed
// "종료" group is opened when the row is not in sight. Fixture only.
const sessionParam = params.get('session');
if (sessionParam) {
  const timer = window.setInterval(() => {
    const row = document.querySelector<HTMLElement>(`[data-session-id="${CSS.escape(sessionParam)}"]`);
    if (!row) {
      const toggle = document.querySelector<HTMLElement>('[data-ended-toggle][aria-expanded="false"]');
      toggle?.click();
      return;
    }
    row.click();
    window.clearInterval(timer);
  }, 100);
  window.setTimeout(() => window.clearInterval(timer), 8_000);
}

// `?market=<code>` picks that market in the paper chart's selector once it is on screen. Fixture only.
const marketParam = params.get('market');
if (marketParam) {
  const timer = window.setInterval(() => {
    const button = document.querySelector<HTMLElement>(`[data-market="${CSS.escape(marketParam)}"]`);
    if (!button) return;
    button.click();
    window.clearInterval(timer);
  }, 150);
  window.setTimeout(() => window.clearInterval(timer), 8_000);
}

// `?clicktext=<label>[~<label>...]` clicks, in order, the first button, tab or link whose text starts with each label:
// it opens a drawer or a dialog for a capture and never confirms anything. Fixture only.
const clickSteps = (params.get('clicktext') ?? '').split('~').filter(Boolean);
if (clickSteps.length > 0) {
  let next = 0;
  const timer = window.setInterval(() => {
    const target = Array.from(document.querySelectorAll<HTMLElement>('button,[role=tab],a,[role=button]')).find(
      (el) => !(el as HTMLButtonElement).disabled && el.textContent?.trim().startsWith(clickSteps[next]!),
    );
    if (!target) return;
    target.click();
    next += 1;
    if (next === clickSteps.length) window.clearInterval(timer);
  }, 300);
  window.setTimeout(() => window.clearInterval(timer), 12_000);
}

// `?control=standby|paused` opens with the account-wide trading control in that state (offers 시작 or 재개 instead of 일시정지).
const controlParam = params.get('control');
const control: FixtureControl | undefined = controlParam === 'standby' || controlParam === 'paused' ? controlParam : undefined;
const client = makeFixtureClient(scene, data, control);
// The header chips and the footer read the realtime status the live stream would have delivered.
const initialRealtimeStatus = await client.realtimeStatus().catch(() => null);

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App
      queryClient={new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } })}
      workbenchProps={{
        initialClient: client,
        initialRealtimeStatus,
        initialTransportMode: 'TAURI_CONNECTED',
        initialWorkspace: workspace,
        initialBalanceMasked: params.get('mask') === '1',
        disableAutoBootstrap: true,
      }}
    />
  </StrictMode>,
);
