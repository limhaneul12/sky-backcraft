import { useState } from 'react';
import type { AutomationPositionRelease } from '@/lib/contracts';
import type { McpDesktopClient } from '@/lib/api';
import { OperatorCommandDialog } from '@/components/OperatorCommandDialog';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { POSITION_RELEASE_REFUSALS } from '@/lib/liveops/operatorCommands';

/**
 * Release of a STOPPED LIVE session's position claim, after coins were sold or moved outside the
 * app. The quantity is the server's string, sent back as it is: the server compares it with its
 * own count and refuses a mismatch. Nothing is sold.
 *
 * The parent mounts this while it holds the request, so the dialog outlives the offer: a release
 * zeroes the quantity that offered it. The status band is the only entry point.
 */
export function PositionReleaseDialog({
  client,
  sessionId,
  market,
  quantity,
  masked,
  onReleased,
  onClose,
}: {
  client: McpDesktopClient;
  sessionId: string;
  market: string;
  /** The server's own string for the session's remaining quantity. */
  quantity: string;
  masked: boolean;
  onReleased: (release: AutomationPositionRelease) => void;
  onClose: () => void;
}) {
  const [revealed, setRevealed] = useState(false);
  const shown = !masked || revealed ? quantity : '••••••';
  return (
    <OperatorCommandDialog
      title={`${market} 보유 기록 해제 · 되돌릴 수 없음`}
      description="앱 밖에서 팔았거나 옮긴 코인에 대한 이 세션의 보유 기록을 지웁니다."
      irreversible="되돌릴 수 없습니다. 이 세션의 총 손익은 '산출 불가'로 표시됩니다."
      confirmLabel="보유 기록 해제"
      idPrefix="position-release"
      refusals={POSITION_RELEASE_REFUSALS}
      facts={
        <div className="space-y-2">
          <p className="num">
            세션 <span className="select-all">{sessionId}</span> · 해제할 수량{' '}
            <span data-testid="release-quantity" className="font-semibold">
              {shown}
            </span>
            {masked ? (
              <button
                type="button"
                onClick={() => setRevealed((value) => !value)}
                className="ml-2 h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)]"
              >
                {revealed ? '수량 숨기기' : '수량 보기'}
              </button>
            ) : null}
          </p>
          <ul className="list-disc pl-5 space-y-1 break-keep">
            <li>앱이 이 수량을 이 세션의 보유로 세지 않게 됩니다.</li>
            <li>
              <strong>아무것도 팔지 않습니다.</strong> 거래소에 남아 있는 코인은 사용자 본인의 것이 됩니다.
            </li>
            <li>장부와 거래소 잔고의 차이는 계좌 입출금 인정으로 따로 정리해야 합니다.</li>
            <li>이 세션의 총 손익은 '산출 불가'로 표시됩니다.</li>
          </ul>
          {masked && !revealed ? (
            <p>
              <StatusGlyph kind="warn" label="수량이 가려져 있습니다 · 서버가 자기 값과 다르면 거절합니다" />
            </p>
          ) : null}
        </div>
      }
      prepare={async () => ({ ok: true as const, body: { session_id: sessionId, expected_quantity: quantity } })}
      send={(body) => client.releasePosition(body)}
      renderDone={(release) => (
        <div data-testid="release-done" className="space-y-1">
          <StatusGlyph kind="ok" label="서버가 보유 기록을 해제했습니다 · 앱은 아무것도 팔지 않았습니다" className="font-semibold" />
          <p className="break-words">{release.note}</p>
        </div>
      )}
      onDone={onReleased}
      onClose={onClose}
    />
  );
}
