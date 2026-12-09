import type { RealtimeStatus } from './contracts';
import { normalizeBaseUrl } from './tauri';

export interface ParsedSseEvent {
  event: string;
  data: string;
  id?: string;
  retryMs?: number;
}

export interface ParsedSseChunkResult {
  events: ParsedSseEvent[];
  sawComment: boolean;
}

/**
 * Incremental RFC-8895 / WHATWG Server-Sent Events parser.
 * Supports LF and CRLF framing, multi-line data fields, comments (: keepalive),
 * event types (`snapshot`, `status`, `auth_expired`, `error`), and retry directives.
 */
export class SseStreamParser {
  private buffer = '';
  private eventName = 'message';
  private dataLines: string[] = [];
  private lastId: string | undefined;
  private retryMs: number | undefined;

  feed(chunk: string): ParsedSseEvent[] {
    return this.feedWithActivity(chunk).events;
  }

  feedWithActivity(chunk: string): ParsedSseChunkResult {
    this.buffer += chunk;
    const events: ParsedSseEvent[] = [];
    let sawComment = false;

    let newlineIdx = this.buffer.indexOf('\n');
    while (newlineIdx !== -1) {
      let line = this.buffer.slice(0, newlineIdx);
      this.buffer = this.buffer.slice(newlineIdx + 1);
      if (line.endsWith('\r')) {
        line = line.slice(0, -1);
      }

      if (line === '') {
        const flushed = this.flush();
        if (flushed) {
          events.push(flushed);
        }
      } else if (line.startsWith(':')) {
        sawComment = true;
      } else {
        const colonIdx = line.indexOf(':');
        const field = colonIdx === -1 ? line : line.slice(0, colonIdx);
        let value = colonIdx === -1 ? '' : line.slice(colonIdx + 1);
        if (value.startsWith(' ')) {
          value = value.slice(1);
        }
        switch (field) {
          case 'event':
            this.eventName = value || 'message';
            break;
          case 'data':
            this.dataLines.push(value);
            break;
          case 'id':
            if (!value.includes('\0')) {
              this.lastId = value;
            }
            break;
          case 'retry': {
            const parsed = Number.parseInt(value, 10);
            if (Number.isFinite(parsed) && parsed > 0) {
              this.retryMs = parsed;
            }
            break;
          }
          default:
            break;
        }
      }

      newlineIdx = this.buffer.indexOf('\n');
    }

    return { events, sawComment };
  }

  private flush(): ParsedSseEvent | null {
    if (this.dataLines.length === 0) {
      this.eventName = 'message';
      return null;
    }
    const event: ParsedSseEvent = {
      event: this.eventName,
      data: this.dataLines.join('\n'),
      id: this.lastId,
      retryMs: this.retryMs,
    };
    this.eventName = 'message';
    this.dataLines = [];
    this.retryMs = undefined;
    return event;
  }
}

export const SSE_STALE_AFTER_MS = 20_000;
export const SSE_ABORT_AFTER_MS = 35_000;

export type SseConnectionPhase =
  | 'DISCONNECTED'
  | 'CONNECTING'
  | 'OPEN'
  | 'STALE_STREAM'
  | 'RECONNECTING'
  | 'AUTH_EXPIRED';

export type StreamHealth = SseConnectionPhase;

export interface SseClientCallbacks {
  onStatus: (status: RealtimeStatus, eventType: 'snapshot' | 'status') => void;
  onPhaseChange: (phase: SseConnectionPhase, detail?: string) => void;
  onActivity?: (timestampMs: number) => void;
  onWatchdogTimeout?: () => void;
  onAuthExpired?: () => void;
}

/**
 * Authenticated streaming SSE consumer for `/desktop/realtime/events`.
 * Uses `fetch()` + `ReadableStream` so `Authorization: Bearer <token>` can be sent
 * cleanly (browser EventSource cannot carry custom Authorization headers).
 *
 * Watchdog thresholds (server keepalive = 15s):
 * - <= 20s since last event/comment: OPEN
 * - 20s..35s since last event/comment: STALE_STREAM
 * - > 35s since last event/comment: force abort -> RECONNECTING + onWatchdogTimeout
 */
export class DesktopRealtimeSseClient {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly callbacks: SseClientCallbacks;
  private readonly fetchFn: typeof fetch;
  private readonly nowFn: () => number;
  private abortController: AbortController | null = null;
  private staleTimer: ReturnType<typeof setTimeout> | null = null;
  private abortTimer: ReturnType<typeof setTimeout> | null = null;
  private phase: SseConnectionPhase = 'DISCONNECTED';
  private running = false;
  private retryDelayMs = 3000;

  constructor(options: {
    baseUrl: string;
    token: string;
    callbacks: SseClientCallbacks;
    fetchFn?: typeof fetch;
    nowFn?: () => number;
  }) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl);
    this.token = options.token;
    this.callbacks = options.callbacks;
    this.fetchFn = options.fetchFn ?? ((input, init) => fetch(input, init));
    this.nowFn = options.nowFn ?? (() => Date.now());
  }

  start(): void {
    if (this.running) return;
    this.running = true;
    void this.loop();
  }

  stop(): void {
    this.running = false;
    this.clearWatchdogTimers();
    if (this.abortController) {
      this.abortController.abort();
      this.abortController = null;
    }
    this.setPhase('DISCONNECTED');
  }

  private setPhase(next: SseConnectionPhase, detail?: string): void {
    if (this.phase === next && detail === undefined) {
      return;
    }
    this.phase = next;
    this.callbacks.onPhaseChange(next, detail);
  }

  private clearWatchdogTimers(): void {
    if (this.staleTimer !== null) {
      clearTimeout(this.staleTimer);
      this.staleTimer = null;
    }
    if (this.abortTimer !== null) {
      clearTimeout(this.abortTimer);
      this.abortTimer = null;
    }
  }

  private scheduleWatchdog(streamController: AbortController, onTimeoutAbort: () => void): void {
    this.clearWatchdogTimers();

    // <= 20,000ms stays OPEN; > 20,000ms (20,001ms+) becomes STALE_STREAM
    this.staleTimer = setTimeout(() => {
      if (!this.running || streamController.signal.aborted) return;
      if (this.phase === 'OPEN') {
        this.setPhase('STALE_STREAM', 'SSE idle > 20s');
      }
    }, SSE_STALE_AFTER_MS + 1);

    // <= 35,000ms stays STALE_STREAM; > 35,000ms (35,001ms+) forces abort -> RECONNECTING
    this.abortTimer = setTimeout(() => {
      if (!this.running || streamController.signal.aborted) return;
      onTimeoutAbort();
      streamController.abort(new Error('SSE watchdog timeout (>35s)'));
    }, SSE_ABORT_AFTER_MS + 1);
  }

  private recordStreamActivity(
    streamController: AbortController,
    onTimeoutAbort: () => void,
    emitTimestamp: boolean,
  ): void {
    if (emitTimestamp) {
      this.callbacks.onActivity?.(this.nowFn());
    }
    if (this.phase === 'STALE_STREAM') {
      this.setPhase('OPEN');
    }
    this.scheduleWatchdog(streamController, onTimeoutAbort);
  }

  private async loop(): Promise<void> {
    let attempt = 0;
    while (this.running) {
      const streamController = new AbortController();
      this.abortController = streamController;
      let watchdogTimedOut = false;
      this.setPhase(attempt === 0 ? 'CONNECTING' : 'RECONNECTING');

      let reader: ReadableStreamDefaultReader<Uint8Array> | null = null;

      try {
        const headers: Record<string, string> = {
          Accept: 'text/event-stream',
        };
        if (this.token) {
          headers.Authorization = `Bearer ${this.token}`;
        }

        const response = await this.fetchFn(`${this.baseUrl}/desktop/realtime/events`, {
          method: 'GET',
          headers,
          signal: streamController.signal,
        });

        if (response.status === 401 || response.status === 403) {
          this.running = false;
          this.clearWatchdogTimers();
          this.setPhase('AUTH_EXPIRED', `HTTP ${response.status}`);
          this.callbacks.onAuthExpired?.();
          return;
        }

        if (!response.ok || !response.body) {
          throw new Error(`SSE HTTP ${response.status}`);
        }

        attempt = 0;
        this.setPhase('OPEN');
        this.scheduleWatchdog(streamController, () => {
          watchdogTimedOut = true;
        });

        reader = response.body.getReader();
        const decoder = new TextDecoder();
        const parser = new SseStreamParser();

        const abortPromise = new Promise<never>((_, reject) => {
          if (streamController.signal.aborted) {
            reject(streamController.signal.reason ?? new Error('SSE stream aborted'));
            return;
          }
          streamController.signal.addEventListener(
            'abort',
            () => {
              reject(streamController.signal.reason ?? new Error('SSE stream aborted'));
            },
            { once: true },
          );
        });
        // The race below consumes this rejection while the loop is reading. When stop() lands
        // before the loop reaches the race (a response that resolved after the abort), nothing
        // else would, and the browser would report an unhandled AbortError.
        abortPromise.catch(() => {});

        while (this.running) {
          const { done, value } = await Promise.race([reader.read(), abortPromise]);
          if (done) break;
          const chunk = decoder.decode(value, { stream: true });
          const { events, sawComment } = parser.feedWithActivity(chunk);

          if (sawComment || events.length > 0) {
            this.recordStreamActivity(
              streamController,
              () => {
                watchdogTimedOut = true;
              },
              true,
            );
          }

          for (const evt of events) {
            if (evt.retryMs) {
              this.retryDelayMs = Math.min(Math.max(evt.retryMs, 1000), 15000);
            }
            if (evt.event === 'auth_expired') {
              this.running = false;
              this.clearWatchdogTimers();
              void reader.cancel().catch(() => {});
              this.setPhase('AUTH_EXPIRED', evt.data);
              this.callbacks.onAuthExpired?.();
              return;
            }
            if (evt.event === 'snapshot' || evt.event === 'status') {
              try {
                const parsed = JSON.parse(evt.data) as RealtimeStatus;
                this.callbacks.onStatus(parsed, evt.event);
              } catch {
                // Ignore malformed status frame without crashing the stream
              }
            }
          }
        }
        this.clearWatchdogTimers();
        if (this.running) {
          attempt += 1;
          this.setPhase('RECONNECTING', 'SSE stream closed');
        }
      } catch (err) {
        this.clearWatchdogTimers();
        if (reader) {
          void reader.cancel().catch(() => {});
        }
        if (!this.running) {
          return;
        }
        attempt += 1;
        const msg = err instanceof Error ? err.message : 'SSE connection lost';
        this.setPhase('RECONNECTING', msg);
        if (watchdogTimedOut) {
          this.callbacks.onWatchdogTimeout?.();
        }
      }

      if (!this.running) return;
      const delay = Math.min(this.retryDelayMs * Math.min(attempt + 1, 5), 15000);
      const sleepController = new AbortController();
      this.abortController = sleepController;
      await new Promise<void>((resolve) => {
        const timer = setTimeout(resolve, delay);
        sleepController.signal.addEventListener(
          'abort',
          () => {
            clearTimeout(timer);
            resolve();
          },
          { once: true },
        );
      });
    }
  }
}
