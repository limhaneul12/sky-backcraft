# sky-backcraft

Upbit 원화 현물(매수·현금 보유) 전용 Rust 리서치·실시간 모의투자·실거래 원장 및 위험 통제 시스템입니다. 모든 연구와 모의투자는 가상 실행이며, 실거래는 별도 인증과 명시적 운영자 승인을 거쳐야 합니다.

## 프로젝트 소개

`sky-backcraft`는 **AI 에이전트 실행**과 **사람의 관측·안전 통제**를 엄격히 분리합니다.

- **AI 에이전트 (로컬 루프백 MCP / `backcraft` CLI)**: Upbit 공개 캔들 수집, 전략(`Policy`) 작성·개정, 과거 백테스트·공유자본·워크포워드 연구, 실시간 모의투자 및 승인된 `LIVE` 자동매매 제어·복기를 수행합니다.
  - 로컬 루프백 Trading MCP: `--trading-mcp` 실행 시 `127.0.0.1`에만 바인드하고 `<data-root>/.mcp-endpoint.json`(`0600`)에 프로세스별 64-hex `read_token` / `control_token`을 발행합니다. Codex·Gemini·Claude 등 로컬 MCP 에이전트는 `backcraft mcp-stdio --role <read|control>` stdio 브리지로 역할 분리 접속합니다.
  - 중복 `MOCK` 자동매매 생성, `EvidenceSnapshot` 작성, Cloudflare Tunnel·OAuth 2.1 서버, `plugin-marketplace/` 복제 번들은 은퇴했으며, 기존 SQLite 저장 이력만 호환 조회합니다.
- **데스크톱 관측·안전 스위치보드 (Tauri v2 + React 19)**: 읽기 우선 관측과 안전 차단 전용 6개 작업 공간(`홈`, `전략 · 백테스트`, `모의투자`, `실투자`, `서버 · 시스템`, `웹소켓`)을 제공합니다.
  - 전역 `LIVE SEND`는 프로세스 시작마다 기본 **OFF**이며, **`LIVE SEND` ON 활성화(`live_order_control(enable)`)**, `E-STOP` 해제·출금 외부 자금 승인·채택 정책 완화(`ENFORCE_LIVE_APPROVAL` → `OBSERVE_LEGACY`)·종료 세션 보유 청구 해제·Keychain API 키 관리는 데스크톱 전용입니다.

| 접점 / 권한 | 허용 범위 | 차단 경계 |
|---|---|---|
| 로컬 CLI (`backcraft call`) | MCP 14종을 제외한 모든 도구(연구·스크리닝·모의·유지보수·`lab_status`, 32종): `.cli-endpoint.json` 서버 소유자 경유 (`--wait` 잡 대기 지원) | 비공개 실거래 읽기·제어 비노출, SQLite 직접 오픈 금지 |
| 로컬 루프백 Trading MCP (`backcraft mcp-stdio --role read\|control`; `--trading-mcp` 미활성 로컬 `/mcp`는 `realtime_status`만) | 권한 게이트 도구 14종만: `read`(`LOCAL_TRADING_READ`)는 실거래·계좌·주문·`live_status`·`portfolio_overview`·`realtime_status` 조회 전용; `control`(`LOCAL_TRADING_READ_AND_CONTROL`)은 세션·승인·자본·거래제어·`live_order_control(disable)`까지 허용 | `LIVE SEND` ON 활성화 불가(데스크톱 전용), `E-STOP` 해제·출금 승인·정책 완화·원시 주문 불가 |
| 데스크톱 앱 (`--desktop-port`) | 6개 작업 공간 관측, `LIVE SEND` ON/OFF·`E-STOP`, 정책 완화, 출금 승인, Keychain API 키 관리 | 수동 전략 작성·배치 실행·2단계 삭제 폼 미제공 |

## 핵심 아키텍처

### 3단계 파이프라인

1. **정책 작성 (`policy_write`)**: 불변 정책 리비전(유한 `RULES` JSON DSL, `compile_preview`)을 등록하고 `{policy_id, revision_id, definition_digest}`로 고정합니다. `open`/`high`/`low`/`close`/`volume`/`quote_turnover` 다중 시리즈 지표·롤링 `vwap(N)`·확장된 AST 한도(512 노드, 48 지표/규칙, 24 상태, 60,000 윈도우 슬롯) 및 `rules_template` 기반 커스텀 `RULES` 파라미터 스윕(`preflight`/`sweep`)을 지원합니다.
2. **과거 백테스트 & 실시간 모의투자**:
   - 시장 탐색·과거 검증: `market_screener_query`(전 `KRW-*` 거래대금·변동성·스프레드 스크리닝) → `preflight_backtest` → `plan_backtest` → `run_backtests` / `portfolio_backtest` / `research_suite`(워크포워드 출처·탈락 사유·공유자본 실행 제약 명시).
   - 실시간 모의투자: `paper_session_write` / `paper_review_query`로 공개 WebSocket을 수신하며, 선택적 `orderbook_execution`(실시간 호가 VWAP 즉시 체결 + 백필 봉 인과 `NEXT_BAR_OPEN` 폴백)과 업비트 실규칙 프리셋(`upbit-krw-spot-realistic`)을 지원하고, 단절·재시작 시 누락 봉을 REST로 인과 백필하며 미확인 `FEED_GAP`과 검증된 `PROVIDER_GAP`을 구분합니다.
3. **승인·자본 배정 기반 실거래 (`automation_session_write`, `LIVE` 전용)**:
   - 채택 승인 원장(`08` `automation_adoption_write`): 결과 전 합격 기준(`criteria_frozen_at_utc <= evaluation_completed_at_utc`)과 단일 필드 변조 차단을 검증하며, 운영 중 승인 만료 시 신규 매수만 차단하고 정상 청산은 허용합니다.
   - 자본 배정 원장(`05` `automation_capital_write`): 계좌 공통 상한과 승인 연동 전략 자본을 단일 트랜잭션에서 현금·수수료 동시 예약하고 5버킷(`UserHeld`·외부 입출금·미확정 주문·보류 자금·전략 가용 현금)으로 분리합니다.
   - 진입·장중 실시간 손절·전술 매매·생존 안전망: `LIVE` 시작에는 `hard_stop_loss_bps`와 호가 가드(`max_orderbook_age_seconds`·`max_spread_bps`·`max_estimated_slippage_bps`)가 모두 필요하며, 선택적 `trailing_stop_bps`·`breakeven_trigger_bps`·`breakeven_offset_bps` 래칫 보호를 지원합니다. 공개 WebSocket 호가/체결 틱 기준 **장중 실시간 손절**이 봉 마감 전에도 커서를 오염시키지 않고 즉시 보호성 시장가 매도를 발행하며, Upbit 레이트리미터는 청산(`Ask`) 주문을 신규 매수(`Bid`)·조회보다 최우선 처리합니다. 활성 `LIVE` 포지션 보유 중에는 macOS 절전/App Nap을 자동 차단(`caffeinate`)합니다. 로컬 Trading MCP `--role control`은 세션 자본·호가 가드·자체 보유량 범위 안에서 감사되는 단발 전술 매매(`tactical_order`)를 지원합니다. 이 항목이 없는 기존 세션과 유효한 자본 배정이 없는 세션은 매수하지 않고 자신의 코인 매도와 손절만 합니다(`LIVE_ENTRY_EXIT_GUARANTEE_MISSING`, `CAPITAL_ALLOCATION_REQUIRED`). 배정된 세션의 주문 규모는 계좌 자산과 배정액 중 작은 값을 기준으로 합니다. 새 세션은 중지된 세션의 코인을 이어받지 않으며, 그 코인이 남아 있으면 같은 마켓의 `LIVE` 시작이 `LIVE_MARKET_HELD_BY_STOPPED_SESSION`으로 거부됩니다. 강제 손절은 `RUNNING`뿐 아니라 일시정지(복구 사유 없음)와 외부 입출금 대조 대기(`LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`) 중에도 세션 자신의 코인만 시장가로 매도합니다. 순수 원화 입금은 서버가 자동 인정합니다(`SYSTEM_AUTO_KRW_INFLOW`).
   - 상태·포트폴리오 조회: `live_status`(서버가 계산한 상태·원인·다음 단계)와 `portfolio_overview`(실투자·모의투자를 합산하지 않는 손익·거래 통계)는 로컬 루프백 Trading MCP(`--role read`/`control`) 또는 데스크톱 전용이며 로컬 CLI는 제공하지 않습니다.
   - 보호·결산·복기: `dashboard.protection_availability`(보유 포지션 보호 공백 가시화), `receipt_sequence` 체결 정렬·수수료 비례 배분, 장기 세션 `period_review`, `trade_episodes`(인과 MFE/MAE 미확인 규약), KST 4축 `daily_settlement` 및 서버 소유자 경유 `daily_debrief_receipt`를 제공합니다.

### 단일 소유자 저장소 (`DatabaseOwner`)

- SQLite(`WAL`, `PRAGMA synchronous = FULL`, `busy_timeout = 5s`, 스키마 `v36`)는 단일 `DatabaseOwner` 스레드만 소유하며, 안전 제어용 고우선순위 큐를 일반 작업보다 먼저 처리합니다.
- 원시 응답·내보내기는 콘텐츠 주소 지정 gzip 객체로 먼저 영속화하고, 금액·수량·수수료 회계는 checked `Decimal`만 사용합니다.

## 필수 빌드 · 실행 · 검증

- **Toolchain**: [`rust-toolchain.toml`](rust-toolchain.toml) (`1.98.0`)

```sh
make check           # Rust 규칙·포맷·클리피·테스트 + Python/Shell 검사 + 헬퍼 격리 재시작 검증
make native-check    # 스키마 동기화·UI TypeScript/Vitest/빌드·Tauri 테스트·--self-test
make ci              # Linux 컨테이너 격리 CI (make check + verify-helper)
make package         # macOS 릴리즈 앱(dist/Sky Backcraft.app) 패키징·서명 검증
make verify-install  # ~/Applications/Sky Backcraft.app 설치 동일성 검증
```

### 실행 중 서버 CLI (`backcraft`)

실행 중인 서버가 데이터 루트를 소유할 때는 SQLite를 직접 열지 않고 `.cli-endpoint.json`으로 자동 연결되는 3종 명령을 사용합니다(`--data-root` → `BACKCRAFT_DATA_ROOT` → `data` → 데스크톱 기본 경로 `~/Library/Application Support/Sky Backcraft/research` 순 탐색; `PATH`에 없으면 `~/Applications/Sky Backcraft.app/Contents/MacOS/backcraft`).

```sh
backcraft tools                                   # CLI로 호출 가능한 도구 목록 (MCP 전용 14종 제외)
backcraft tool-schema <tool> [--action <name>]    # 도구·액션별 입력 JSON Schema 조회
backcraft call <tool> --request <file | -> [--wait | --wait-job [--timeout-secs <1..=3600>]]
backcraft mcp-stdio --role <read | control>       # .mcp-endpoint.json 기반 로컬 루프백 Trading MCP stdio 브리지
```

도구별 요청 예시·응답·오류는 [CLI 사용설명서 (`CLI.md`)](skill_backcraft/cli_skill_guide/CLI.md)와 같은 폴더의 도구별 페이지 `<tool>.md`에 있습니다. 응답·계약 스키마는 `skill_backcraft/cli_skill_guide/schema/`(도구 입력은 `schema/tools/<tool>.json`)에 있고 `backcraft schemas`로 재생성합니다.

### 독립 보호 감시자

[`scripts/python/protection_watch.py`](scripts/python/protection_watch.py)는 Backcraft 데이터 루트나 인증 토큰을 열지 않고 `0700` 전용 디렉터리의 `dashboard.protection_availability` 투영만 읽어 상태 전이와 하트비트 만료(`HEARTBEAT_EXPIRED`)를 출력합니다. 호스트 전원 차단·절전·네트워크 단절을 탐지하려면 독립 호스트 또는 외부 감시 프로세스에서 실행합니다.

```sh
python3 scripts/python/protection_watch.py \
  --directory /path/to/private-0700-inbox \
  --session-id <live-session-id> \
  --max-age-seconds 90 [--once]
```

## 문서 및 에이전트 스킬

- **저장소 문서**: [실시간 시세와 계좌 연결 (`REALTIME.md`)](REALTIME.md), [개발 계획 및 검증 기록 (`DEVELOPMENT_PLAN.md`)](DEVELOPMENT_PLAN.md)
- **에이전트 스킬 (`skill_backcraft/`)**:
  - [backcraft-connect](skill_backcraft/backcraft-connect/SKILL.md): 로컬 루프백 MCP/CLI 라우팅, `read`/`control` 역할 분리(`mcp-stdio`), 실시간 연결·보호 감시 및 실거래 거버넌스·자본·결산 점검.
  - [backcraft-experiment](skill_backcraft/backcraft-experiment/SKILL.md): Upbit 데이터 수집·스케줄, 정책 작성·개정, 다중 타임프레임 백테스트 및 실시간 모의투자.
  - [backcraft-research](skill_backcraft/backcraft-research/SKILL.md): 파라미터 스윕 사전 점검, 워크포워드·배치·공유자본·레짐 연구.
  - [backcraft-results](skill_backcraft/backcraft-results/SKILL.md): 백테스트·모의투자·실거래 성과/에피소드/기간 복기/일일 결산 분석 및 내보내기 파일 검증.
  - [backcraft-maintenance](skill_backcraft/backcraft-maintenance/SKILL.md): DB/WAL/스토리지 진단, 백업·체크포인트·압축 및 승인된 리소스 삭제.
  - 설치·동기화: 개발기는 `./scripts/shell/install-skills.sh --link`(심볼릭 링크), 운영 서버 이관 시에는 `./scripts/shell/install-skills.sh --copy`(원본 저장소 의존 없는 독립 복사, `--target <dir>` 지정 가능)로 설치합니다.
