import type { QueryClient } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView } from '@/lib/contracts';
import { makeRequestId } from '@/lib/decimal';
import { LIVE_OPS_BUNDLE_QUERY_PREFIX, SESSION_LIST_QUERY_PREFIX } from '@/lib/liveops/queries';
import type { EvidenceRecord } from '@/state/workbench';

/** Copied from workspaces/liveops/liveWorkspaceHelpers.ts so this screen survives that file's removal. */
export interface OperatorActionFeedback {
  client: McpDesktopClient;
  queryClient: QueryClient;
  inspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  pushToast: (message: string, tone?: 'info' | 'ok' | 'warn' | 'err') => void;
  setBusy: (busy: boolean) => void;
  setErrorMsg: (message: string | null) => void;
  setUnknownRequestId: (requestId: string | null) => void;
}

export async function executeCancelOwnedOrderAction(
  ctx: OperatorActionFeedback,
  activeSession: AutomationSessionView,
  clientIdentifier: string,
): Promise<void> {
  const reqId = makeRequestId('auto-cancel-ord');
  ctx.setBusy(true);
  ctx.setErrorMsg(null);
  try {
    const res = await ctx.client.automationSessionWrite({
      action: 'cancel_order',
      request_id: reqId,
      session_id: activeSession.session_id,
      expected_sequence: activeSession.sequence,
      client_identifier: clientIdentifier,
    });
    ctx.setUnknownRequestId(null);
    await ctx.queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX });
    ctx.inspectEvidence(
      {
        kind: '주문 취소',
        title: `${activeSession.market} 소유 주문 취소`,
        immutableIds: [
          { label: 'request_id', value: reqId },
          { label: 'client_identifier', value: clientIdentifier },
        ],
        rawJson: res,
      },
      true,
    );
    ctx.pushToast('소유 미체결 주문 취소 요청이 반영되었습니다.', 'ok');
  } catch (err) {
    ctx.setErrorMsg('소유 주문 취소 요청 결과를 확인하지 못했습니다. 영수증을 재조회하십시오.');
    ctx.setUnknownRequestId(reqId);
    ctx.inspectEvidence({
      kind: '주문 취소 실패',
      title: '소유 주문 취소 확인 필요',
      immutableIds: [
        { label: 'request_id', value: reqId },
        { label: 'client_identifier', value: clientIdentifier },
      ],
      rawJson: { message: err instanceof Error ? err.message : String(err) },
    });
  } finally {
    ctx.setBusy(false);
  }
}

export async function executeReadbackRecoveryAction(
  ctx: OperatorActionFeedback,
  unknownRequestId: string,
): Promise<void> {
  ctx.setBusy(true);
  try {
    const res = await ctx.client.automationSessionRequestReadback(unknownRequestId);
    ctx.inspectEvidence(
      {
        kind: '요청 영수증 재조회',
        title: '실투자 요청 영수증 확인',
        immutableIds: [{ label: 'request_id', value: unknownRequestId }],
        rawJson: res,
      },
      true,
    );
    ctx.setUnknownRequestId(null);
    ctx.setErrorMsg(null);
    await ctx.queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX });
    await ctx.queryClient.invalidateQueries({ queryKey: SESSION_LIST_QUERY_PREFIX });
    ctx.pushToast('서버에서 요청 영수증을 확인했습니다.', 'ok');
  } catch (err) {
    ctx.setErrorMsg('요청 영수증을 재조회하지 못했습니다. 잠시 후 다시 시도하십시오.');
    ctx.inspectEvidence({
      kind: '영수증 재조회 실패',
      title: '요청 영수증 조회 오류',
      immutableIds: [{ label: 'request_id', value: unknownRequestId }],
      rawJson: { message: err instanceof Error ? err.message : String(err) },
    });
  } finally {
    ctx.setBusy(false);
  }
}
