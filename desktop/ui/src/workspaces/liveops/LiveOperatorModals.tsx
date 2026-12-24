import { memo, type RefObject } from 'react';
import type { QueryClient } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { AutomationAccountAssetDelta } from '@/lib/contracts';
import { makeRequestId } from '@/lib/decimal';
import {
  ACK_CONFIRMATION,
  AckNotSentError,
  ackNotSendableReason,
  resumeAfterFreshRoster,
  type AckLiveView,
  type ResumeDeps,
} from '@/lib/liveops/accountFlowAck';
import { labelOfSessionState } from '@/lib/liveops/labels';
import { invalidateControlReads } from '@/lib/liveops/queries';
import {
  ControlNotSentError,
  controlAvailability,
  controlNotSendableReason,
} from '@/lib/liveops/tradingControl';
import { AccountFlowAckDialog } from './AccountFlowAcknowledge';
import type { TradingControlRead } from './TradingControlBlock';
import { TradingControlDialog, type TradingControlDialogProps } from './TradingControlDialog';
import type { AckTarget, ControlTarget, SessionSummaryRef } from './liveWorkspaceHelpers';

interface LiveOperatorModalsProps {
  client: McpDesktopClient;
  queryClient: QueryClient;
  balanceMasked: boolean;
  controlRead: TradingControlRead;
  controlLiveRef: RefObject<TradingControlRead>;
  controlTarget: ControlTarget | null;
  onCloseControl: () => void;
  ackLiveRef: RefObject<AckLiveView>;
  ackTarget: AckTarget | null;
  sessionsOnAccount: readonly SessionSummaryRef[];
  onCloseAck: () => void;
  onRefreshBundle: ResumeDeps['refreshRoster'];
  pushToast: (message: string, tone?: 'info' | 'ok' | 'warn' | 'err') => void;
}

export const LiveOperatorModals = memo(function LiveOperatorModals({
  client,
  queryClient,
  balanceMasked,
  controlRead,
  controlLiveRef,
  controlTarget,
  onCloseControl,
  ackLiveRef,
  ackTarget,
  sessionsOnAccount,
  onCloseAck,
  onRefreshBundle,
  pushToast,
}: LiveOperatorModalsProps) {
  const invalidateLiveState = () => invalidateControlReads(queryClient);

  // Acknowledging an external deposit/withdrawal. The request carries the sequence and amount of
  // the projection the dialog was opened with; nothing is applied locally, the next read shows it.
  const submitAccountFlowAck = async (request: {
    requestId: string;
    sessionId: string;
    expectedSequence: number;
    expectedDeltaKrw: string;
    expectedAssetDeltas: readonly AutomationAccountAssetDelta[];
    retry: boolean;
  }) => {
    // The first send may have arrived, so a retry skips the screen check: the server replays the
    // request id or refuses it by sequence and amount.
    if (!request.retry) {
      const blocked = ackNotSendableReason(request, ackLiveRef.current);
      if (blocked) throw new AckNotSentError(blocked);
    }
    let res;
    try {
      res = await client.automationSessionWrite({
        action: 'acknowledge_account_flow',
        request_id: request.requestId,
        session_id: request.sessionId,
        expected_sequence: request.expectedSequence,
        expected_delta_krw: request.expectedDeltaKrw,
        confirmation: ACK_CONFIRMATION,
        // The preview's strings, unchanged.
        expected_asset_deltas: request.expectedAssetDeltas.map(({ currency, delta }) => ({
          currency,
          delta,
        })),
      });
    } catch (error) {
      void invalidateLiveState();
      throw error;
    }
    await invalidateLiveState();
    return res;
  };

  // Start, resume or pause of account-wide admission. Desktop attestation is the approval on this
  // transport. Explicit retry of an unknown outcome skips pre-check so server idempotency answers.
  const submitTradingControl: TradingControlDialogProps['onSubmit'] = async (request) => {
    if (!request.retry) {
      const live = controlLiveRef.current;
      const blocked = controlNotSendableReason(
        { action: request.action, ...request.reviewed },
        {
          availability: controlAvailability(live.view)[request.action],
          state: live.status?.state ?? null,
          sequence: live.status?.sequence ?? null,
        },
      );
      if (blocked) throw new ControlNotSentError(blocked);
    }
    let res;
    try {
      res = await client.tradingControl({
        action: request.action,
        request_id: request.requestId,
        expected_sequence: request.expectedSequence,
        approval_token: null,
      });
    } catch (error) {
      void invalidateLiveState();
      throw error;
    }
    await invalidateLiveState();
    return res;
  };

  // Resume of an affected session goes through the same write as the header's resume, with the
  // sequence of the session as the refreshed roster now reports it.
  const resumeAffectedSession = async (sessionId: string): Promise<string | null> => {
    const problem = await resumeAfterFreshRoster(
      {
        refreshRoster: onRefreshBundle,
        sendResume: async (sequence) => {
          await client.automationSessionWrite({
            action: 'resume',
            request_id: makeRequestId('auto-resume'),
            session_id: sessionId,
            expected_sequence: sequence,
          });
          await invalidateLiveState();
        },
        stateLabel: labelOfSessionState,
      },
      sessionId,
    );
    if (problem === null) pushToast('실투자 세션 재개 요청이 반영되었습니다.', 'ok');
    return problem;
  };

  return (
    <>
      {controlTarget ? (
        <TradingControlDialog
          action={controlTarget.action}
          reviewed={controlTarget.reviewed}
          sendSwitch={controlRead.sendSwitch}
          orderControlAvailable={controlRead.view.orderControlAvailable}
          roster={controlRead.roster}
          globallyMasked={balanceMasked}
          current={{
            state: controlRead.status?.state ?? null,
            sequence: controlRead.status?.sequence ?? null,
            receivedAtMs: controlRead.receivedAtMs,
            usable: controlRead.view.health === 'FRESH',
          }}
          onSubmit={submitTradingControl}
          onRefresh={controlRead.refetch}
          onClose={onCloseControl}
        />
      ) : null}
      {ackTarget ? (
        <AccountFlowAckDialog
          sessionId={ackTarget.sessionId}
          sessionState={ackTarget.sessionState}
          expectedSequence={ackTarget.expectedSequence}
          flow={ackTarget.flow}
          delta={ackTarget.delta}
          direction={ackTarget.direction}
          assetDeltas={ackTarget.assetDeltas}
          sessionsOnAccount={sessionsOnAccount}
          globallyMasked={balanceMasked}
          onSubmit={submitAccountFlowAck}
          onResume={resumeAffectedSession}
          onRefresh={() => void onRefreshBundle()}
          onClose={onCloseAck}
          pushToast={pushToast}
        />
      ) : null}
    </>
  );
});
