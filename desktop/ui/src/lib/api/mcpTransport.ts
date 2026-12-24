import { normalizeBaseUrl } from '@/lib/tauri';
import { McpToolError, parseMcpResponseBody, unwrapMcpToolResult } from './mcpProtocol';

/**
 * The one transport to the desktop server: the MCP session (initialize handshake, cached
 * `mcp-session-id`, one retry when the server has dropped the session) and the desktop HTTP routes.
 */
export class McpTransport {
  readonly baseUrl: string;
  readonly token: string;
  private readonly fetchFn: typeof fetch;
  private sessionId: string | null = null;
  private initialized = false;
  private initPromise: Promise<string> | null = null;
  private nextRpcId = 1;

  constructor(options: { baseUrl: string; token: string; fetchFn?: typeof fetch }) {
    this.baseUrl = normalizeBaseUrl(options.baseUrl);
    this.token = options.token;
    this.fetchFn = options.fetchFn ?? ((input, init) => fetch(input, init));
  }

  private resetSession(): void {
    this.sessionId = null;
    this.initialized = false;
    this.initPromise = null;
  }

  private authHeaders(extra?: Record<string, string>): Record<string, string> {
    const headers: Record<string, string> = {
      Accept: 'application/json, text/event-stream',
      'Content-Type': 'application/json',
      ...extra,
    };
    if (this.token) {
      headers.Authorization = `Bearer ${this.token}`;
    }
    return headers;
  }

  private async ensureSession(signal?: AbortSignal): Promise<string> {
    if (this.initialized) {
      return this.sessionId ?? '';
    }
    if (this.initPromise) {
      return this.initPromise;
    }

    const runInit = async (): Promise<string> => {
      const id = this.nextRpcId++;
      const response = await this.fetchFn(`${this.baseUrl}/desktop/mcp`, {
        method: 'POST',
        headers: this.authHeaders(),
        signal,
        body: JSON.stringify({
          jsonrpc: '2.0',
          id,
          method: 'initialize',
          params: {
            protocolVersion: '2025-03-26',
            capabilities: {},
            clientInfo: { name: 'sky-backcraft-desktop-ui', version: '2.0.0' },
          },
        }),
      });

      if (!response.ok) {
        const errText = await response.text().catch(() => '');
        throw new McpToolError(
          `MCP initialize failed (${response.status}): ${errText || response.statusText}`,
          { code: 'HTTP_INIT_ERROR', httpStatus: response.status },
        );
      }

      const sid = response.headers.get('mcp-session-id') ?? response.headers.get('Mcp-Session-Id') ?? '';
      const rawText = await response.text();
      if (rawText.trim()) {
        const parsed = parseMcpResponseBody(response.headers.get('content-type') ?? '', rawText);
        if (parsed.error) {
          throw new McpToolError(parsed.error.message ?? 'MCP initialize RPC error', {
            code: String(parsed.error.code ?? 'INIT_RPC_ERROR'),
          });
        }
      }

      this.sessionId = sid;
      this.initialized = true;

      // Send notifications/initialized (best-effort 202)
      const notifyHeaders = this.authHeaders(sid ? { 'mcp-session-id': sid } : undefined);
      await this.fetchFn(`${this.baseUrl}/desktop/mcp`, {
        method: 'POST',
        headers: notifyHeaders,
        signal,
        body: JSON.stringify({
          jsonrpc: '2.0',
          method: 'notifications/initialized',
          params: {},
        }),
      }).catch(() => undefined);

      return sid;
    };

    this.initPromise = runInit().finally(() => {
      this.initPromise = null;
    });
    return this.initPromise;
  }

  /**
   * Executes a single MCP tool call reusing the cached `mcp-session-id` header
   * so each call completes in 1 HTTP POST after initial handshake.
   */
  async callTool<T = unknown>(
    name: string,
    args: Record<string, unknown> = {},
    options?: { signal?: AbortSignal; retryOnSessionReset?: boolean },
  ): Promise<T> {
    const allowRetry = options?.retryOnSessionReset ?? true;
    const sid = await this.ensureSession(options?.signal);
    const id = this.nextRpcId++;
    const response = await this.fetchFn(`${this.baseUrl}/desktop/mcp`, {
      method: 'POST',
      headers: this.authHeaders(sid ? { 'mcp-session-id': sid } : undefined),
      signal: options?.signal,
      body: JSON.stringify({
        jsonrpc: '2.0',
        id,
        method: 'tools/call',
        params: {
          name,
          arguments: args,
        },
      }),
    });

    if ((response.status === 404 || response.status === 400) && allowRetry && this.sessionId) {
      this.resetSession();
      return this.callTool<T>(name, args, { signal: options?.signal, retryOnSessionReset: false });
    }

    const rawText = await response.text();
    if (!response.ok) {
      throw new McpToolError(
        `MCP tool "${name}" failed (${response.status}): ${rawText || response.statusText}`,
        { code: 'HTTP_ERROR', httpStatus: response.status },
      );
    }

    const rpc = parseMcpResponseBody(response.headers.get('content-type') ?? '', rawText);
    return unwrapMcpToolResult<T>(rpc);
  }

  async desktopHttp<T>(
    path: string,
    init: { method: 'GET' | 'POST'; body?: unknown; signal?: AbortSignal },
  ): Promise<T> {
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (this.token) {
      headers.Authorization = `Bearer ${this.token}`;
    }
    if (init.body !== undefined) {
      headers['Content-Type'] = 'application/json';
    }
    const response = await this.fetchFn(`${this.baseUrl}${path}`, {
      method: init.method,
      headers,
      signal: init.signal,
      body: init.body !== undefined ? JSON.stringify(init.body) : undefined,
    });
    const text = await response.text();
    if (!response.ok) {
      // The operator commands name their refusal in the JSON body (`error.reason_code`).
      let payload: unknown;
      try {
        payload = text.trim() ? JSON.parse(text) : undefined;
      } catch {
        payload = undefined;
      }
      throw new McpToolError(`Desktop API ${path} failed (${response.status}): ${text || response.statusText}`, {
        code: 'DESKTOP_HTTP_ERROR',
        httpStatus: response.status,
        payload,
      });
    }
    return (text.trim() ? JSON.parse(text) : undefined) as T;
  }
}
