#!/usr/bin/env bash
# Captures every workspace x data state x theme from the fixture page with headless Chrome.
#
#   scripts/capture-fixtures.sh [outdir]      (default: ./fixture-shots)
#
# Starts nothing: run `./node_modules/.bin/vite --port 5199 --strictPort` in desktop/ui first.
# Each screen is written twice: <name>.png at 1384x868 (the owner's window) and <name>-tall.png at
# 1384x1900 (to see below the fold). Names: {dark|light}-{ws}-{data} for the workspace matrix and
# {dark|light}-{ws}-sess-{state} / {dark|light}-{ws}-{scene} for selected sessions and scenes.
# Env: PORT (5199), JOBS (4 parallel Chromes), CHROME (path to the Chrome binary), ONLY (regex on the names: re-take a few screens).
set -euo pipefail

OUT="${1:-fixture-shots}"
PORT="${PORT:-5199}"
JOBS="${JOBS:-4}"
CHROME="${CHROME:-/Applications/Google Chrome.app/Contents/MacOS/Google Chrome}"
BASE="http://localhost:${PORT}/fixtures.html"

[ -x "$CHROME" ] || { echo "Chrome not found at $CHROME (set CHROME)" >&2; exit 1; }
curl -sf -o /dev/null "$BASE" || { echo "no fixture page at $BASE: start vite on port $PORT first" >&2; exit 1; }
mkdir -p "$OUT"
OUT="$(cd "$OUT" && pwd)"

capture() { # name query; Chrome aborts now and then under parallel load, so each shot gets three tries
  local name="$1" query="$2" size out profile try
  for size in 1384,868 1384,1900; do
    out="$OUT/$name.png"; [ "$size" = 1384,1900 ] && out="$OUT/$name-tall.png"
    rm -f "$out"
    for try in 1 2 3; do
      profile="$(mktemp -d)"
      "$CHROME" --headless=new --user-data-dir="$profile" --disable-gpu --hide-scrollbars --force-device-scale-factor=1 \
        --window-size="$size" --virtual-time-budget=7000 --screenshot="$out" "$BASE?$query" >/dev/null 2>&1 || true
      rm -rf "$profile"
      [ -s "$out" ] && break
    done
  done
} 2>/dev/null
export -f capture
export OUT BASE CHROME

JOBLIST="$(mktemp)"
for theme in dark light; do
  for data in hard stale error unknown empty; do
    for ws in now activity paper research account connection settings; do
      echo "$theme-$ws-$data|ws=$ws&data=$data&theme=$theme" >> "$JOBLIST"
    done
  done
  # selected sessions (data=hard unless named) and scenes
  while IFS='|' read -r name query; do
    echo "$theme-$name|$query&theme=$theme" >> "$JOBLIST"
  done <<'SESSIONS'
paper-sess-longname|ws=paper&data=hard&session=paper-longname-b2
paper-sess-empty|ws=paper&data=hard&session=paper-fresh-c3
paper-sess-multi-btc|ws=paper&data=hard&session=paper-multi-d4
paper-sess-multi-doge|ws=paper&data=hard&session=paper-multi-d4&market=KRW-DOGE
paper-sess-recovery|ws=paper&data=hard&session=paper-ext-g7
paper-sess-paused-multi|ws=paper&data=hard&session=paper-ext-h8
paper-sess-stopped|ws=paper&data=hard&session=paper-sol-e5
paper-sess-unknown|ws=paper&data=unknown&session=paper-ext-f6
paper-sess-long|ws=paper&data=hard&session=paper-m1-btc-a1
paper-policy-evidence|ws=paper&data=hard&session=paper-longname-b2&clicktext=정책%20근거
activity-sess-nocandle|ws=activity&data=hard&session=automation-old-4
activity-sess-nofills|ws=activity&data=hard&session=automation-old-2
activity-sess-paused-long|ws=activity&data=hard&session=automation-long-9
activity-sess-faulted|ws=activity&data=hard&session=automation-long-10
activity-sess-ended-eth|ws=activity&data=hard&session=automation-old-1
activity-sess-unknown|ws=activity&data=unknown&session=automation-long-9
activity-sess-openpos|ws=activity&data=hard&session=automation-run-eth-11
activity-sess-openpos-nostop|ws=activity&data=hard&session=automation-run-xrp-12
activity-sess-unverified-pos|ws=activity&data=hard&session=automation-run-sol-13
activity-details-open|ws=activity&data=stale&clicktext=자세히
activity-estop|ws=activity&data=hard&scene=estop
now-estop|ws=now&data=hard&scene=estop
now-idle|ws=now&data=hard&scene=idle
now-nolive|ws=now&data=nolive
research-ledger-fills|ws=research&data=hard
research-ledger-orders|ws=research&data=hard&clicktext=주문%20(orders)
research-ledger-episodes|ws=research&data=hard&clicktext=에피소드
research-ledger-signals|ws=research&data=hard&clicktext=시그널
activity-orders-cancelable|ws=activity&data=hard
dialog-estop|ws=now&data=hard&clicktext=긴급%20정지
dialog-send-switch|ws=now&data=hard&clicktext=▶실주문%20전송
dialog-send-switch-now|ws=now&data=hard&clicktext=실주문%20전송%20스위치
dialog-trading-pause|ws=now&data=hard&clicktext=일시정지
dialog-trading-start|ws=now&data=hard&control=standby&clicktext=시작
dialog-trading-resume|ws=now&data=hard&control=paused&clicktext=재개
dialog-position-release|ws=account&data=hard&clicktext=보유%20기록%20해제
dialog-ack-outflow|ws=account&data=hard&clicktext=출금%20인정
dialog-account-cap|ws=account&data=hard&clicktext=계좌%20자본%20상한%20설정
dialog-approval-confirm|ws=account&data=hard&clicktext=승인%20검토
dialog-palette|ws=now&data=hard&clicktext=전략%20%C2%B7
dialog-cleanup-sessions|ws=settings&data=hard&clicktext=종료된%20세션
dialog-vacuum|ws=settings&data=hard&clicktext=SQLite%20일괄
dialog-dataset-delete|ws=settings&data=hard&clicktext=삭제
SESSIONS
done

# ONLY=<regex> keeps the names that match, e.g. ONLY='dialog-|research-ledger' re-takes just those.
if [ -n "${ONLY:-}" ]; then grep -E "^[^|]*($ONLY)" "$JOBLIST" > "$JOBLIST.only" || true; mv "$JOBLIST.only" "$JOBLIST"; fi
TOTAL="$(wc -l < "$JOBLIST" | tr -d ' ')"
# Only this run's files count: a leftover from an earlier run must not make a partial capture pass.
START="$(mktemp)"
xargs -P "$JOBS" -I{} bash -c 'line="$1"; capture "${line%%|*}" "${line#*|}"' _ {} < "$JOBLIST"
COUNT=0
while IFS='|' read -r name _; do
  for file in "$OUT/$name.png" "$OUT/$name-tall.png"; do
    [ -s "$file" ] && [ "$file" -nt "$START" ] && COUNT=$((COUNT + 1)) || echo "missing: $file" >&2
  done
done < "$JOBLIST"
rm -f "$JOBLIST" "$START"
echo "captured $COUNT PNG files ($TOTAL screens x 2 sizes expected = $((TOTAL * 2))) in $OUT"
[ "$COUNT" -eq $((TOTAL * 2)) ] || { echo "some captures are missing" >&2; exit 1; }
