import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ChartAttribution } from './ResearchMultiPaneChart';

const TRADINGVIEW_URL = 'https://www.tradingview.com/';

describe('chart attribution', () => {
  it('prints the notice the library ships, with its year, and the URL as visible selectable text', () => {
    render(<ChartAttribution />);
    const notice = screen.getByTestId('chart-attribution');
    expect(notice).toHaveTextContent('TradingView Lightweight Charts™ Copyright (c) 2026 TradingView, Inc.');
    expect(notice).toHaveTextContent(TRADINGVIEW_URL);
    expect(notice.className).toContain('select-text');
    // The URL is the visible text of the link, so it survives a webview that opens no links.
    const links = screen.getAllByRole('link');
    expect(links).toHaveLength(1);
    expect(links[0]).toHaveAttribute('href', TRADINGVIEW_URL);
    expect(links[0]).toHaveTextContent(TRADINGVIEW_URL);
  });
});
