/**
 * Exact TypeScript DTO contracts matching crates/backcraft-contracts/src/*.rs
 * and desktop/src-tauri IPC signatures.
 * All economic values are exact Decimal strings — never coerced to JS float.
 */

export type * from './contracts/common';
export type * from './contracts/host';
export type * from './contracts/realtime';
export type * from './contracts/control';
export type * from './contracts/market-data';
export type * from './contracts/policy';
export type * from './contracts/research';
export type * from './contracts/paper';
export type * from './contracts/automation-session';
export type * from './contracts/automation-debrief';
export type * from './contracts/automation-dashboard';
export type * from './contracts/automation-review';
export type * from './contracts/decision';
export type * from './contracts/liveops';
export type * from './contracts/live-status';
export type * from './contracts/system';
export type * from './contracts/portfolio-overview';
export type * from './contracts/session-chart';
export type * from './contracts/pnl-waveform';
export type * from './contracts/mcp-connections';
