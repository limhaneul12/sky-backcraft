/**
 * Read-only snapshot returned by `GET /desktop/ui/mcp-connections`.
 * Matches `crates/backcraft-interface/src/mcp_connections.rs`.
 */

export type McpLaneKind = 'TRADING_CONTROL' | 'TRADING_READ' | 'LOCAL_PUBLIC' | 'CLI';

export interface McpConnectedSessionDto {
  session_tag: string;
  client_name: string;
  client_version?: string | null;
  lane: McpLaneKind;
  connected_at_utc: string;
  last_seen_at_utc: string;
  last_method: string;
  last_tool?: string | null;
  tool_call_count: number;
}

export interface McpCliActivityDto {
  total_tool_calls: number;
  last_seen_at_utc?: string | null;
  last_tool?: string | null;
  last_client_name?: string | null;
}

export interface McpConnectionsSnapshotDto {
  as_of_utc: string;
  sessions: McpConnectedSessionDto[];
  cli_activity: McpCliActivityDto;
}
