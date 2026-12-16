export class McpToolError extends Error {
  readonly code: string;
  readonly httpStatus?: number;
  readonly payload?: unknown;

  constructor(message: string, options?: { code?: string; httpStatus?: number; payload?: unknown }) {
    super(message);
    this.name = 'McpToolError';
    this.code = options?.code ?? 'MCP_ERROR';
    this.httpStatus = options?.httpStatus;
    this.payload = options?.payload;
  }
}

interface JsonRpcResponse {
  jsonrpc?: string;
  id?: number | string | null;
  result?: {
    content?: Array<{ type?: string; text?: string }>;
    structuredContent?: unknown;
    isError?: boolean;
  };
  error?: {
    code?: number;
    message?: string;
    data?: unknown;
  };
}

/**
 * Parses an MCP Streamable HTTP response body that may be either direct JSON
 * or an SSE frame stream (`event: message\ndata: {...}`).
 */
export function parseMcpResponseBody(contentType: string, rawBody: string): JsonRpcResponse {
  const trimmed = rawBody.trim();
  if (!trimmed) {
    return {};
  }
  if (contentType.toLowerCase().includes('text/event-stream') || trimmed.startsWith('event:') || trimmed.startsWith('data:')) {
    const dataLines: string[] = [];
    const blocks = trimmed.split(/\r?\n\r?\n/);
    for (let i = blocks.length - 1; i >= 0; i--) {
      const block = blocks[i];
      if (!block) continue;
      const lines = block.split(/\r?\n/);
      const blockData: string[] = [];
      for (const line of lines) {
        if (line.startsWith('data:')) {
          blockData.push(line.slice(5).trimStart());
        }
      }
      if (blockData.length > 0) {
        dataLines.push(blockData.join('\n'));
        break;
      }
    }
    const candidate = dataLines[0];
    if (!candidate) {
      throw new McpToolError('Empty SSE JSON-RPC frame from MCP endpoint', { code: 'EMPTY_SSE_FRAME' });
    }
    return JSON.parse(candidate) as JsonRpcResponse;
  }
  return JSON.parse(trimmed) as JsonRpcResponse;
}

/**
 * Extracts typed payload from an MCP CallToolResult.
 */
export function unwrapMcpToolResult<T>(rpc: JsonRpcResponse): T {
  if (rpc.error) {
    throw new McpToolError(rpc.error.message ?? 'MCP JSON-RPC error', {
      code: String(rpc.error.code ?? 'RPC_ERROR'),
      payload: rpc.error.data,
    });
  }
  const result = rpc.result;
  if (!result) {
    return undefined as T;
  }

  let parsedPayload: unknown = result.structuredContent;
  if (parsedPayload === undefined && Array.isArray(result.content)) {
    const textPart = result.content.find((part) => part.type === 'text' && typeof part.text === 'string');
    if (textPart && typeof textPart.text === 'string') {
      const rawText = textPart.text.trim();
      try {
        parsedPayload = JSON.parse(rawText);
      } catch {
        parsedPayload = rawText;
      }
    }
  }

  if (result.isError) {
    const errObj =
      parsedPayload && typeof parsedPayload === 'object'
        ? (parsedPayload as Record<string, unknown>)
        : null;
    const nestedError =
      errObj && errObj.error && typeof errObj.error === 'object'
        ? (errObj.error as Record<string, unknown>)
        : null;
    const message =
      (typeof nestedError?.message === 'string' && nestedError.message) ||
      (typeof errObj?.message === 'string' && errObj.message) ||
      (typeof errObj?.reason === 'string' && errObj.reason) ||
      (typeof parsedPayload === 'string' && parsedPayload) ||
      'MCP tool reported an error';
    const code =
      (typeof nestedError?.code === 'string' && nestedError.code) ||
      (typeof errObj?.code === 'string' && errObj.code) ||
      'TOOL_ERROR';
    throw new McpToolError(message, { code, payload: parsedPayload });
  }

  return parsedPayload as T;
}
