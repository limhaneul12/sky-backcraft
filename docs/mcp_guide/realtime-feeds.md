# 실시간 시세와 계좌 연결

전략 시작 요청은 MCP가 받고, 이후 실행은 Rust 런타임이 소유합니다.
지속 모의투자와 정책 기반 MOCK/LIVE 자동화는 활성 세션의 시장·판단 주기·참조
주기를 합쳐 하나의 공개 Upbit WebSocket을 공유합니다. 같은 조합을 여러 전략이
사용해도 연결을 추가하지 않습니다. 활성 구독이 없으면 공개 연결은 열지 않습니다.
실계좌가 설정된 경우 별도 private 연결 하나에서 `myOrder`와 `myAsset`을 함께
구독합니다. 따라서 서버 프로세스당 공개 1개와 private 1개가 상한입니다.

## 판단에 쓰이는 데이터

공개 연결은 candle 업데이트와 함께 활성 세션 또는 온디맨드 감시 대상 시장(최대 32개, 90초 TTL)의
`orderbook`(호가) 및 `trade`(실시간 체결) 스트림을 같은 공개 WebSocket에 다중화해 수신합니다.
형성 중인 봉의 가격 갱신은 확정 봉이나 체결의 증거가 아닙니다. 런타임은 완료 시각과 REST 경제 값의
일치를 확인한 WebSocket 관측을 출처와 함께 저장한 뒤 기존 정책 평가·회계 경로에 전달합니다.
같은 확정 봉을 다시 받아도 저장된 커서를 넘어 두 번 평가하지 않습니다.

공개 시세 도구 `market_catalog_query`(MCP·CLI 공통, 데스크톱 화면 `POST /desktop/ui/market-catalog`)는
Upbit 전체 원화(`KRW-*`) 현물 상장 목록(한글·영문명, 투자유의 `investment_warning`, 주의 플래그 `caution`,
선택적 `include_instruments: true` 기준 공식 호가단위 `tick_size_krw`)을 조회합니다(`limit` `1..=500`, 기본 250).
`market_microstructure_query`(MCP·CLI 공통, 데스크톱 화면 `POST /desktop/ui/market-microstructure`)는
지정 시장의 최신 호가창(`1..=30`호가), 최근 체결(`1..=200`건), 체결강도 요약 및 선택적 주문 규모에 대한
정확한 Decimal VWAP·슬리피지 추정을 반환합니다(`source`: `realtime_or_rest` / `realtime_only` / `rest_only`).
다중 시장 한도는 수집·스케줄·실험·공유포트폴리오·증거·모의투자 및 동시 활성 서로 다른 마켓 자동화 세션 모두
최대 `20`개 시장(`MAX_MODELS = 84`)까지 지원합니다.
`LIVE` 전략의 위험 정책(`AutomationRiskPolicy`)에서 호가 유동성 가드 `max_spread_bps` `1..=10,000`,
`max_estimated_slippage_bps` `1..=10,000`, `max_orderbook_age_seconds` `1..=300`과 강제 손절
`hard_stop_loss_bps`는 `LIVE` 시작의 필수 항목입니다. 하나라도 빠지면 시작을 거부합니다(운영자가 승인한 값은
호가 나이 5초, 스프레드 30 bps, 슬리피지 30 bps이며 서버가 대신 채우지 않습니다). 투자유의종목 진입 차단
`block_warning_market_entries`는 선택 항목이며 기본값은 `false`입니다. 위험 증가 `BUY` 진입 전에는 실시간/REST
호가 유동성 가드와 투자유의종목 가드를 fail-closed로 검증합니다
(`ORDERBOOK_UNAVAILABLE`/`ORDERBOOK_STALE`/`ORDERBOOK_INVALID_OR_CROSSED`/`INSUFFICIENT_ORDERBOOK_DEPTH`/`ORDERBOOK_SPREAD_EXCEEDED`/`ORDERBOOK_SLIPPAGE_EXCEEDED`,
`MARKET_INVESTMENT_WARNING_ACTIVE`/`MARKET_CATALOG_UNVERIFIED`/`MARKET_NOT_LISTED_IN_KRW_CATALOG`).
같은 호가로 진입 후 보유량 전체를 매도할 수 있는지도 같은 한도로 확인하며, 매수 호가가 받아 주지 못하면
`EXIT_ESTIMATE_*` 사유로 진입을 거부합니다. 예약된 `LIVE` `BUY`를 이후 주기에 전송할 때는 호가 유동성 가드와
(설정한 경우) 투자유의종목 가드를 현재 상태로 다시 평가하며, 통과하지 못하면 예약을 해제하고 주문을 전송하지 않습니다.
보호성·위험 축소 `SELL` 청산과 강제 손절의 시장가 매도는 스프레드·슬리피지·투자유의 한도로 차단하거나 지연하지 않습니다.
`upbit_order_preview`도 `check_orderbook: true` 또는 위 가드 필드, 그리고 선택적
`check_instrument_rules: true` / `allow_investment_warning`을 지정하면 공식 호가단위(`tick_size_krw`),
투자유의종목 여부, 실시간/REST 호가 기반 VWAP·슬리피지·최소주문금액 검증을 함께 수행합니다.

REST는 초기 이력, 재연결·누락 구간 복구, 확정 값 비교와 주문 전송을 담당합니다.
Upbit candle WebSocket이 지원하지 않는 일봉(`d1`)은 명시적으로 REST를 사용합니다.
무거래 구간에서는 필요한 봉 경계에서 REST로 누락 여부를 확인합니다. WebSocket에서
보지 못한 새로운 봉이 REST에 나타나면 복구 상태로 전환하며 정상 입력으로 숨기지
않습니다. 과거 백테스트·연구 재생은 기존 불변 데이터셋을 계속 사용합니다.

private 연결의 첫 계좌·미체결 주문 기준은 REST로 만듭니다. `myAsset`은 첫 사용 시
늦게 도착할 수 있으므로 이 이벤트만 기다리지 않습니다. 주문 이벤트는 소유 계좌와
식별자를 확인하고 개별 REST 주문 조회로 정산합니다. 자산 변경은 새 계좌 조회를
촉발합니다. 최근 종결 주문은 공급자의 **주문 생성 시각** 범위로 제한된 REST 요청을 통해
대조합니다. 이미 알고 있는 관리 대상 미확정 주문은 이 범위와 별개로 고유 식별자를
다시 조회합니다. 생성 시각 범위 조회는 전체 과거 이력이나 수동 주문의 모든 과거
체결을 복원했다는 뜻이 아닙니다.
[종료 주문 조회 계약](https://docs.upbit.com/kr/reference/list-closed-orders)을 따릅니다.

복구가 불완전하거나 입력이 오래됐거나 버퍼가 넘치면 해당 준비 상태를 닫습니다.
새 LIVE 주문은 준비 상태와 기존 운영자 스위치·전역 제어·위험 한도를 모두 통과해야
합니다. 전송 대기 중 private 연결 세대가 바뀌면 새 세대가 준비됐더라도 기존 전송을
거부합니다. 이미 전송됐을 수 있는 주문은 고유 식별자로 조회하며 자동 재전송하지
않습니다. 재연결 자체가 PAUSED 상태나 실주문 전송 스위치를 변경하지 않습니다.

## 자동 재연결

공개 연결과 private 연결은 끊기면 스스로 다시 연결합니다. 두 연결은 같은 지연 규칙을 씁니다.
대기 시간은 500 ms에서 시작해 실패할 때마다 두 배로 늘어나고 30초에서 멈춥니다. 여기에 0~25%의
지터를 더하되 30초 상한은 넘지 않습니다. 시도 횟수 상한은 없습니다. 다음 시도를 기다리는 동안
`realtime_status`의 해당 피드에 `retry {attempt, backoff_ms, next_retry_at_utc}`가 나타나며,
기다리지 않을 때는 이 필드가 없습니다.

private 연결의 HTTP 401·403 인증 실패는 재시도하지 않는 종료 상태입니다. 상태는 `ERROR`,
`failure_code`는 `AUTHENTICATION` 계열이며 `retry`가 없습니다. 사람이 API 키나 허용 IP를 고친 뒤
private 연결을 다시 시작해야 합니다. 데스크톱 전용 `realtime_private_restart`는 15초에 한 번만
받으며, 그보다 이른 호출은 아무것도 시작하지 않고 `RATE_LIMITED`와 `retry_after_ms`를 돌려줍니다.
일시적인 끊김에는 자동 재연결이 있으므로 수동 재시작이 필요하지 않습니다.

## 상태 조회와 화면 갱신

`realtime_status` MCP 도구는 연결 상태, 연결·구독 수, 마지막 수신·대조 시각,
재연결·유실 수, 판단 준비 여부와 함께 누적 수신 이벤트(`received_event_count`),
최근 60초 수신량(`events_last_60s`), 누적 끊김 횟수(`disconnect_count`),
마지막 끊김 시각(`last_disconnected_at_utc`), 직전 재연결 소요(`last_reconnect_duration_ms`),
누적 다운타임(`total_downtime_ms`), 최근 재연결 샘플 최대 8건(`recent_reconnects`),
자동 재연결 대기 중의 `retry`를 반환합니다. private 상태는 기존 거래 읽기 권한이 있는 호출자에게만
제공합니다. 권한이 없는 호출자에게는 private을 `UNAVAILABLE`과 0인 카운터로 보여 줍니다.
`realtime_status`는 MCP 전용이며 로컬 CLI(`backcraft call`)는 이 도구를 제공하지 않습니다.
권한 없는 `UNAVAILABLE`은 연결 끊김이 아닙니다. private 연결 상태는 데스크톱이나 로컬 루프백 Trading MCP(`backcraft mcp-stdio --role read` 또는 `--role control`) 연결에서 확인합니다.
가격·계좌 식별자·잔고·인증 정보는 이 상태 응답에 들어가지 않습니다. `Pong`은 연결
생존 확인이며 데이터 신선도 증거와 다릅니다.

추가 HTTP 스트림은 다음과 같습니다.

- `/realtime/events`: 서버 인증 방식에 따른 접근·권한 검사
- `/desktop/realtime/events`: 전용 `--desktop-port` 루프백 리스너(또는 루프백 게이트)의 Desktop bearer와 Host/Origin 검사

두 경로는 관찰자 8개 제한을 공유합니다. 최초 `snapshot`, 이후 `status` 이벤트로
최신 상태를 합쳐 전달하며, 클라이언트별 큐는 1개입니다. 느린 전달에는 5초 제한을
두고 인증 유효성을 계속 검사합니다. 연결 유지용 주석은 15초 간격입니다.
이 스트림은 이력 재생을 약속하지 않으므로 `Last-Event-ID`를 보내면
`409 RESYNC_REQUIRED`를 반환합니다. 재접속 때 새 스냅샷을 받고, 주문·체결·작업
결과는 기존 영속 조회 도구로 확인합니다.

네이티브 화면은 대조 완료 시각이 바뀌면 기존 typed 조회를 갱신합니다. 진행 중인
조회·쓰기가 있으면 한 번의 후속 갱신으로 합칩니다. 원시 시세 메시지마다 화면 조회나 에이전트 호출을 만들지 않습니다. 일반 MCP 명령 응답과 장기 작업 결과 조회는
기존 JSON·job ID 방식을 유지합니다. 모든 리스너는 `127.0.0.1` 루프백 전용으로 동작합니다.

## 확인과 복구

연결 수만으로 매매 준비 완료를 판단하지 말고 각 시장 입력과 private 복구 상태를
함께 확인합니다. `RECOVERING`이 지속되면 오류 범주, 재연결 수, `retry`, 마지막 대조 시각과
기존 미확정 주문을 조회합니다. 인증·권한 오류(`ERROR`, `AUTHENTICATION` 계열)는 자동으로
다시 시도하지 않으므로 기존 자격증명 관리 절차로 해결한 뒤 private 연결을 한 번 다시 시작합니다.
준비 상태를 우회하거나 미확정 주문을 새 식별자로 보내지 않습니다.

개발 검증은 `cargo xtask ci`와 `make native-check`를 사용합니다. 외부 공개 공급자
확인은 별도로 선택 실행합니다. 이 명령은 임시 DB와 공개 조회만 사용합니다.

```sh
cargo test -p backcraft-cli --test realtime_public_smoke -- --ignored --nocapture
```

실행한 검증과 설치된 앱의 동작 증거는 별도로 기록해야 합니다. 소스 구현이나 로컬
fixture 통과가 실계좌 주문·체결 검증을 대신하지 않습니다.

공급자 계약: [WebSocket 가이드](https://docs.upbit.com/kr/reference/websocket-guide),
[캔들](https://docs.upbit.com/kr/reference/websocket-candle),
[내 주문·체결](https://docs.upbit.com/kr/reference/websocket-myorder),
[내 자산](https://docs.upbit.com/kr/reference/websocket-myasset).
