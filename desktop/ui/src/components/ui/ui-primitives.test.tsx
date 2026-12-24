import { fireEvent, render, screen } from '@testing-library/react';
import { useRef, useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { ModalShell } from './Primitives';
import { DirectionValue } from './DirectionValue';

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

describe('DirectionValue', () => {
  it('uses the direction tokens with an arrow and a sign, red up and blue down', () => {
    const { container, rerender } = render(<DirectionValue amount="12300" ratio="0.0123" />);
    const up = container.querySelector('[data-direction]')!;
    expect(up).toHaveAttribute('data-direction', 'positive');
    expect(up.className).toContain('--dir-up');
    expect(up).toHaveTextContent('↑+₩12,300 (+1.23%)');
    rerender(<DirectionValue amount="-500" ratio="-0.005" />);
    const down = container.querySelector('[data-direction]')!;
    expect(down.className).toContain('--dir-down');
    expect(down).toHaveTextContent('↓−₩500 (−0.50%)');
  });
  it('masks the amount under privacy but keeps the percent', () => {
    const { container } = render(<DirectionValue amount="12300" ratio="0.0123" masked />);
    expect(container).toHaveTextContent('↑•••••• (+1.23%)');
  });
  it('shows nothing known as a dash, not zero', () => {
    const { container } = render(<DirectionValue amount={null} ratio={undefined} />);
    expect(container).toHaveTextContent('—');
    expect(container.querySelector('[data-direction]')).toBeNull();
  });
});
