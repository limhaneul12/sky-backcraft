import { act, fireEvent, render, screen } from '@testing-library/react';
import { useRef, useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ModalShell } from './Primitives';
import { RelativeTime } from './RelativeTime';
import { StatusGlyph } from './StatusGlyph';
import { TabPanel, Tabs } from './Tabs';

const ITEMS = [
  { id: 'a', label: '가' },
  { id: 'b', label: '나' },
  { id: 'c', label: '다' },
] as const;

function TabsHarness({ activation }: { activation: 'auto' | 'manual' }) {
  const [active, setActive] = useState<'a' | 'b' | 'c'>('a');
  return (
    <Tabs tabs={[...ITEMS]} activeId={active} onChange={setActive} idPrefix="t" ariaLabel="시험" activation={activation} />
  );
}

const tab = (name: string) => screen.getByRole('tab', { name });

describe('Tabs', () => {
  it('moves focus and selection together with arrows/Home/End in auto mode', () => {
    render(<TabsHarness activation="auto" />);
    tab('가').focus();
    fireEvent.keyDown(tab('가'), { key: 'ArrowLeft' });
    expect(tab('다')).toHaveFocus();
    expect(tab('다')).toHaveAttribute('aria-selected', 'true');
    fireEvent.keyDown(tab('다'), { key: 'Home' });
    expect(tab('가')).toHaveAttribute('aria-selected', 'true');
    fireEvent.keyDown(tab('가'), { key: 'End' });
    expect(tab('다')).toHaveAttribute('aria-selected', 'true');
    expect(tab('다')).toHaveAttribute('tabindex', '0');
    expect(tab('가')).toHaveAttribute('tabindex', '-1');
  });

  it('only moves focus in manual mode until the tab is activated', () => {
    render(<TabsHarness activation="manual" />);
    tab('가').focus();
    fireEvent.keyDown(tab('가'), { key: 'ArrowRight' });
    expect(tab('나')).toHaveFocus();
    expect(tab('가')).toHaveAttribute('aria-selected', 'true');
    fireEvent.click(tab('나'));
    expect(tab('나')).toHaveAttribute('aria-selected', 'true');
  });

  it('skips disabled tabs and links the active tab to its panel', () => {
    render(
      <>
        <Tabs
          tabs={[ITEMS[0], { ...ITEMS[1], disabled: true }, ITEMS[2]]}
          activeId="a"
          onChange={() => {}}
          idPrefix="t"
          ariaLabel="시험"
          activation="manual"
        />
        <TabPanel idPrefix="t" id="a">
          내용
        </TabPanel>
      </>,
    );
    tab('가').focus();
    fireEvent.keyDown(tab('가'), { key: 'ArrowRight' });
    expect(tab('다')).toHaveFocus();
    expect(tab('나')).toBeDisabled();
    expect(screen.getByRole('tabpanel', { name: '가' })).toHaveAttribute('id', tab('가').getAttribute('aria-controls'));
  });
});

function ModalHarness({ busy = false }: { busy?: boolean }) {
  const [open, setOpen] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  return (
    <>
      <button type="button" onClick={() => setOpen(true)}>
        열기
      </button>
      <ModalShell open={open} onClose={() => setOpen(false)} title="확인" initialFocusRef={inputRef} busy={busy}>
        <input ref={inputRef} type="checkbox" aria-label="동의" />
        <button type="button">실행</button>
      </ModalShell>
    </>
  );
}

function openModal() {
  const opener = screen.getByRole('button', { name: '열기' });
  opener.focus();
  fireEvent.click(opener);
  return opener;
}

describe('ModalShell', () => {
  it('focuses the requested element, traps Tab, closes on Escape and restores focus', () => {
    render(<ModalHarness />);
    const opener = openModal();
    expect(screen.getByRole('checkbox')).toHaveFocus();

    screen.getByRole('button', { name: '실행' }).focus();
    fireEvent.keyDown(document.activeElement!, { key: 'Tab' });
    expect(screen.getByRole('button', { name: '닫기' })).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: 'Tab', shiftKey: true });
    expect(screen.getByRole('button', { name: '실행' })).toHaveFocus();

    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(opener).toHaveFocus();
  });

  it('cannot be dismissed while busy, even by an app-level Escape listener', () => {
    const appEscape = vi.fn();
    window.addEventListener('keydown', appEscape);
    render(<ModalHarness busy />);
    openModal();

    fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    fireEvent.keyDown(window, { key: 'Escape' });
    fireEvent.click(screen.getByRole('dialog'));
    expect(screen.getByRole('dialog')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '닫기' })).toBeDisabled();
    expect(appEscape).not.toHaveBeenCalled();
    window.removeEventListener('keydown', appEscape);
  });
});

describe('RelativeTime and StatusGlyph', () => {
  afterEach(() => vi.useRealTimers());

  it('ticks its own text every second', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-07T00:00:00Z'));
    render(<RelativeTime atMs={Date.parse('2026-12-07T00:00:00Z')} warnAfterMs={1000} />);
    expect(screen.getByText('0초 전')).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(2000);
    });
    expect(screen.getByText('2초 전')).toHaveClass('text-[var(--warning)]');
  });

  it('hides the shape from assistive tech and always renders the state name', () => {
    render(<StatusGlyph kind="estop" label="긴급 정지 걸림" />);
    expect(screen.getByText('■')).toHaveAttribute('aria-hidden', 'true');
    expect(screen.getByText('긴급 정지 걸림')).toBeInTheDocument();
  });
});
