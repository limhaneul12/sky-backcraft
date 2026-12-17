import { memo, useCallback, useState, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type {
  AutomationExternalAccountFlowProjection,
  UpbitOrderRecord,
} from '@/lib/contracts';
import type { EvidenceRecord } from '@/state/workbench';
import { AccountReconcileTab, type AccountReconcileTabProps } from './AccountReconcileTab';
import { buildUpbitOrderEvidenceRecord } from './liveWorkspaceHelpers';

interface LiveAccountReconcilePanelProps {
  client: McpDesktopClient;
  reconciliation?: AccountReconcileTabProps['reconciliation'];
  accountFlow?: AutomationExternalAccountFlowProjection | null;
  accountFlowAction?: ReactNode;
  onInspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  onClearWorkspaceError?: () => void;
}

export const LiveAccountReconcilePanel = memo(function LiveAccountReconcilePanel({
  client,
  reconciliation,
  accountFlow,
  accountFlowAction,
  onInspectEvidence,
  onClearWorkspaceError,
}: LiveAccountReconcilePanelProps) {
  const [reconcileUuid, setReconcileUuid] = useState('');
  const [reconciling, setReconciling] = useState(false);
  const [reconcileNotice, setReconcileNotice] = useState<string | null>(null);

  // On-demand ONLY Upbit account read queries (no background polling, no automatic mount read)
  const balancesQuery = useQuery({
    queryKey: ['upbit-account-balances', client.getBaseUrl()],
    queryFn: ({ signal }) => client.upbitAccountBalances(signal),
    enabled: false,
    refetchOnWindowFocus: false,
    retry: false,
  });

  const openOrdersQuery = useQuery({
    queryKey: ['upbit-orders-open', client.getBaseUrl()],
    queryFn: ({ signal }) => client.upbitOrdersOpen({ limit: 50 }, signal),
    enabled: false,
    refetchOnWindowFocus: false,
    retry: false,
  });

  const closedOrdersQuery = useQuery({
    queryKey: ['upbit-orders-closed', client.getBaseUrl()],
    queryFn: ({ signal }) => client.upbitOrdersClosed({ limit: 50 }, signal),
    enabled: false,
    refetchOnWindowFocus: false,
    retry: false,
  });

  const handleQueryLiveAccount = useCallback(async () => {
    setReconcileNotice(null);
    await Promise.all([
      balancesQuery.refetch(),
      openOrdersQuery.refetch(),
      closedOrdersQuery.refetch(),
    ]);
  }, [balancesQuery, closedOrdersQuery, openOrdersQuery]);

  const handleReconcileOrder = useCallback(async () => {
    const uuid = reconcileUuid.trim();
    if (!uuid) return;
    setReconciling(true);
    setReconcileNotice(null);
    onClearWorkspaceError?.();
    try {
      const res = await client.upbitOrderReconcile({ uuid });
      setReconcileNotice('주문 대조를 완료했습니다. 원문 결과는 근거 패널에서 확인하십시오.');
      onInspectEvidence(
        {
          kind: '거래소 주문 대조',
          title: '업비트 주문 정산 대조 결과',
          immutableIds: [{ label: 'uuid', value: uuid }],
          rawJson: res,
        },
        true,
      );
    } catch (err) {
      setReconcileNotice('주문 대조에 실패했습니다. 주문 식별자와 연결 상태를 확인하십시오.');
      onInspectEvidence({
        kind: '주문 대조 실패',
        title: '업비트 주문 대조 오류',
        immutableIds: [{ label: 'uuid', value: uuid }],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
    } finally {
      setReconciling(false);
    }
  }, [client, onClearWorkspaceError, onInspectEvidence, reconcileUuid]);

  const handleInspectUpbitOrder = useCallback(
    (record: UpbitOrderRecord) => {
      onInspectEvidence(buildUpbitOrderEvidenceRecord(record), true);
    },
    [onInspectEvidence],
  );

  const liveAccountQuerying =
    balancesQuery.isFetching || openOrdersQuery.isFetching || closedOrdersQuery.isFetching;
  const liveAccountFailed =
    balancesQuery.isError || openOrdersQuery.isError || closedOrdersQuery.isError;

  return (
    <AccountReconcileTab
      onQuery={() => void handleQueryLiveAccount()}
      querying={liveAccountQuerying}
      failed={liveAccountFailed}
      balances={balancesQuery.data ?? null}
      openOrders={openOrdersQuery.data ?? null}
      closedOrders={closedOrdersQuery.data ?? null}
      onInspectOrder={handleInspectUpbitOrder}
      reconcileUuid={reconcileUuid}
      onReconcileUuidChange={setReconcileUuid}
      onReconcile={() => void handleReconcileOrder()}
      reconciling={reconciling}
      reconcileNotice={reconcileNotice}
      reconciliation={reconciliation}
      accountFlow={accountFlow}
      accountFlowAction={accountFlowAction}
    />
  );
});
