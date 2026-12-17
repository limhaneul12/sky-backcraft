import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { Search, X } from 'lucide-react';
import type { MarketCatalogSnapshotDto, UpbitKrwMarketEntryDto } from '@/lib/api';
import { StatusBadge } from '@/components/ui/StatusBadge';
import {
  activeCautionLabels,
  MAX_VISIBLE_CATALOG_ROWS,
  matchesMarketSearch,
  normalizeDirectKrwMarket,
} from './microstructureModel';

export interface MarketSelectorControlsProps {
  pinnedMarket: string | null;
  activeMarket: string;
  displayedMarketButtons: readonly string[];
  activeMarketEntry: UpbitKrwMarketEntryDto | null;
  syncLabel?: string;
  canSearchCatalog: boolean;
  pickerOpen: boolean;
  pickerToggleRef: RefObject<HTMLButtonElement | null>;
  onSelectMarket: (market: string) => void;
  onTogglePicker: () => void;
}

export function MarketSelectorControls({
  pinnedMarket,
  activeMarket,
  displayedMarketButtons,
  activeMarketEntry,
  syncLabel,
  canSearchCatalog,
  pickerOpen,
  pickerToggleRef,
  onSelectMarket,
  onTogglePicker,
}: MarketSelectorControlsProps) {
  const cautions = useMemo(
    () => activeCautionLabels(activeMarketEntry?.caution),
    [activeMarketEntry],
  );

  return (
    <>
      {pinnedMarket ? (
        <div className="inline-flex items-center gap-1.5">
          <span
            data-testid="microstructure-market-badge"
            className="num text-caption font-semibold px-1.5 py-0.5 rounded border border-[var(--border)] bg-[var(--card)] text-[var(--foreground)]"
          >
            {activeMarket}
          </span>
          {activeMarketEntry?.korean_name ? (
            <span
              data-testid="microstructure-market-ko-name"
              className="text-caption text-[var(--muted-foreground)] font-medium"
            >
              {activeMarketEntry.korean_name}
            </span>
          ) : null}
          {syncLabel ? <span className="text-caption text-[var(--meta)]">{syncLabel}</span> : null}
        </div>
      ) : (
        <div className="flex flex-wrap items-center gap-1.5">
          <div
            role="group"
            aria-label="조회 마켓 선택"
            className="inline-flex flex-wrap items-center rounded border border-[var(--border-control)] bg-[var(--background)] p-0.5 gap-0.5"
          >
            {displayedMarketButtons.map((mkt) => {
              const selected = mkt === activeMarket;
              return (
                <button
                  key={mkt}
                  type="button"
                  aria-pressed={selected}
                  onClick={() => onSelectMarket(mkt)}
                  className={`h-6 px-2 rounded text-caption num transition-colors ${
                    selected
                      ? 'bg-[var(--primary)] text-[var(--primary-foreground)] font-semibold'
                      : 'text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
                  }`}
                >
                  {mkt}
                </button>
              );
            })}
          </div>
          {activeMarketEntry?.korean_name ? (
            <span
              data-testid="microstructure-market-ko-name"
              className="text-caption text-[var(--muted-foreground)] font-medium"
            >
              {activeMarketEntry.korean_name}
            </span>
          ) : null}
          {canSearchCatalog ? (
            <button
              ref={pickerToggleRef}
              type="button"
              aria-expanded={pickerOpen}
              aria-controls="microstructure-market-directory"
              onClick={onTogglePicker}
              className={`h-7 px-2 rounded border text-caption inline-flex items-center gap-1 transition-colors ${
                pickerOpen
                  ? 'border-[var(--primary)] bg-[var(--info-tint)] text-[var(--info-text)] font-medium'
                  : 'border-[var(--border-control)] bg-[var(--background)] text-[var(--foreground)] hover:border-[var(--primary)]'
              }`}
            >
              <Search className="w-3 h-3" strokeWidth={1.75} />
              <span>마켓 검색</span>
            </button>
          ) : null}
        </div>
      )}

      {activeMarketEntry?.investment_warning ? (
        <span data-testid="investment-warning-badge" className="inline-flex">
          <StatusBadge
            tone="warn"
            glyph="warn"
            mono={false}
            title={
              cautions.length > 0
                ? `Upbit 투자유의 종목 · 주의 항목: ${cautions.join(', ')}`
                : 'Upbit 투자유의 종목으로 지정된 마켓입니다'
            }
          >
            투자유의 종목 — 신규 진입 주의
          </StatusBadge>
        </span>
      ) : null}
    </>
  );
}

export interface KrwMarketDirectoryProps {
  activeMarket: string;
  catalog: MarketCatalogSnapshotDto | null;
  catalogPending: boolean;
  catalogError: boolean;
  canFetchCatalog: boolean;
  onSelectMarket: (market: string) => void;
  onClose: (restoreFocus?: boolean) => void;
  onRetryCatalog: () => void;
}

export function KrwMarketDirectory({
  activeMarket,
  catalog,
  catalogPending,
  catalogError,
  canFetchCatalog,
  onSelectMarket,
  onClose,
  onRetryCatalog,
}: KrwMarketDirectoryProps) {
  const [searchText, setSearchText] = useState('');
  const searchInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    searchInputRef.current?.focus();
  }, []);

  const filteredCatalogItems = useMemo(() => {
    if (!catalog) return [];
    return catalog.items.filter((entry) => matchesMarketSearch(entry, searchText));
  }, [catalog, searchText]);

  const directCandidate = useMemo(() => {
    const normalized = normalizeDirectKrwMarket(searchText);
    if (!normalized) return null;
    return filteredCatalogItems.some((entry) => entry.market === normalized) ? null : normalized;
  }, [filteredCatalogItems, searchText]);

  const handleInputKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    if (event.key !== 'Enter') return;
    const normalized = normalizeDirectKrwMarket(searchText);
    const trimmed = searchText.trim();
    const exact = filteredCatalogItems.find(
      (entry) => entry.market === normalized || entry.korean_name === trimmed,
    );
    const onlyMatch = filteredCatalogItems.length === 1 ? filteredCatalogItems[0] : undefined;
    const target = exact?.market ?? onlyMatch?.market ?? directCandidate;
    if (target) {
      event.preventDefault();
      onSelectMarket(target);
    }
  };

  return (
    <div
      className="px-3 py-2.5 bg-[var(--content)] border-b border-[var(--border)]"
      onKeyDown={(event) => {
        if (event.key === 'Escape') {
          event.preventDefault();
          onClose(true);
        }
      }}
    >
      <div
        id="microstructure-market-directory"
        data-testid="market-catalog-directory"
        className="rounded-md border border-[var(--border)] bg-[var(--elevated)] p-2.5 space-y-2"
      >
        <div className="flex flex-wrap items-center gap-2">
          <input
            ref={searchInputRef}
            type="text"
            value={searchText}
            onChange={(event) => setSearchText(event.target.value)}
            onKeyDown={handleInputKeyDown}
            placeholder="심볼·한글·영문 검색 (예: SOL, 솔라나, KRW-PEPE)"
            aria-label="전체 KRW 마켓 검색"
            className="control-field h-7 flex-1 min-w-[200px] px-2 text-caption"
          />
          {catalog ? (
            <span className="num text-caption text-[var(--meta)] whitespace-nowrap">
              전체 {catalog.total_krw_markets}개 · 투자유의 {catalog.warning_market_count}개
            </span>
          ) : catalogPending && canFetchCatalog ? (
            <span className="text-caption text-[var(--meta)] whitespace-nowrap">
              마켓 목록 조회 중…
            </span>
          ) : (
            <span className="text-caption text-[var(--meta)] whitespace-nowrap">
              카탈로그 오프라인 · 코드 직접 입력 가능
            </span>
          )}
          <button
            type="button"
            onClick={() => onClose(true)}
            aria-label="마켓 검색 닫기"
            className="h-7 px-2 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption text-[var(--foreground)]"
          >
            <X className="w-3 h-3" strokeWidth={1.75} />
            <span>닫기</span>
          </button>
        </div>

        {directCandidate ? (
          <button
            type="button"
            data-testid="direct-market-fallback-btn"
            onClick={() => onSelectMarket(directCandidate)}
            className="w-full text-left px-2.5 py-1.5 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] flex flex-wrap items-center justify-between gap-2 text-caption"
          >
            <span>
              <span className="font-semibold text-[var(--foreground)]">직접 조회: </span>
              <span className="num font-semibold text-[var(--primary)]">{directCandidate}</span>
            </span>
            <span className="text-[var(--meta)]">카탈로그 외 신규·사용자 지정 KRW 마켓 조회</span>
          </button>
        ) : null}

        {catalog && catalog.items.length > 0 ? (
          filteredCatalogItems.length === 0 ? (
            <div className="px-2.5 py-2 rounded border border-[var(--border)] bg-[var(--card)] text-caption text-[var(--muted-foreground)]">
              일치하는 KRW 마켓이 없습니다. 정확한 마켓 코드(예: KRW-SUI 또는 SUI)를 입력하면 직접 조회할 수 있습니다.
            </div>
          ) : (
            <div className="max-h-[220px] overflow-y-auto scroll-thin rounded border border-[var(--border)] bg-[var(--card)] divide-y divide-[var(--border)]">
              {filteredCatalogItems.slice(0, MAX_VISIBLE_CATALOG_ROWS).map((entry) => {
                const cautions = activeCautionLabels(entry.caution);
                const isSelected = entry.market === activeMarket;
                return (
                  <button
                    key={entry.market}
                    type="button"
                    data-testid="catalog-market-item"
                    data-selected={isSelected ? 'true' : 'false'}
                    onClick={() => onSelectMarket(entry.market)}
                    className={`w-full text-left px-2.5 py-1.5 flex flex-wrap items-center justify-between gap-2 text-caption transition-colors hover:bg-[var(--elevated)] ${
                      isSelected ? 'row-marked-tint' : ''
                    }`}
                  >
                    <span className="flex flex-wrap items-center gap-2 min-w-0">
                      <span className="num font-semibold text-[var(--foreground)]">{entry.market}</span>
                      <span className="text-[var(--foreground)]">{entry.korean_name}</span>
                      <span className="text-[var(--meta)]">{entry.english_name}</span>
                    </span>
                    <span className="flex items-center gap-1.5 shrink-0">
                      {entry.investment_warning ? (
                        <StatusBadge tone="warn" glyph="warn" mono={false}>
                          투자유의
                        </StatusBadge>
                      ) : null}
                      {cautions.length > 0 ? (
                        <StatusBadge tone="warn" glyph="stale" mono={false} title={cautions.join(', ')}>
                          주의 {cautions.length}
                        </StatusBadge>
                      ) : null}
                    </span>
                  </button>
                );
              })}
              {filteredCatalogItems.length > MAX_VISIBLE_CATALOG_ROWS ? (
                <div className="px-2.5 py-1.5 text-caption text-[var(--meta)] bg-[var(--content)]">
                  상위 {MAX_VISIBLE_CATALOG_ROWS}개만 표시 중입니다 (총 {filteredCatalogItems.length}개 일치 — 검색어를 더 입력해 좁히십시오).
                </div>
              ) : null}
            </div>
          )
        ) : catalogError ? (
          <div className="px-2.5 py-2 rounded border border-[var(--border)] bg-[var(--card)] flex flex-wrap items-center justify-between gap-2 text-caption text-[var(--muted-foreground)]">
            <span>전체 마켓 카탈로그를 불러오지 못했습니다. 심볼 또는 KRW-코드를 입력해 직접 조회할 수 있습니다.</span>
            <button
              type="button"
              onClick={onRetryCatalog}
              className="h-6 px-2 rounded border border-[var(--border-control)] bg-[var(--elevated)] text-[var(--foreground)] hover:border-[var(--primary)]"
            >
              재조회
            </button>
          </div>
        ) : null}
      </div>
    </div>
  );
}
