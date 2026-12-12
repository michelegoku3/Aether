import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type { StoreGameResult } from '../../hooks/useStoreSearch';
import { StoreDownloadModal } from './StoreDownloadModal';

const game: StoreGameResult = {
  id: 10,
  appId: '10',
  name: 'Test Game',
  has_manifest: true,
  has_denuvo: false,
};

const renderModal = (isDownloading = false) => {
  const callbacks = {
    onSourceChange: vi.fn(),
    onDownloadLatest: vi.fn(),
    onDownloadSpecific: vi.fn(),
    onClose: vi.fn(),
  };
  const view = render(<StoreDownloadModal game={game} source="hubcap" isDownloading={isDownloading} {...callbacks} />);
  return { ...view, ...callbacks };
};

describe('StoreDownloadModal', () => {
  it('shows game identity and changes provider', async () => {
    const user = userEvent.setup();
    const view = renderModal();

    expect(screen.getByText(/Test Game/)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Ryuu' }));

    expect(view.onSourceChange).toHaveBeenCalledWith('ryuu');
    expect(screen.queryByRole('button', { name: 'MOED' })).not.toBeInTheDocument();
  });

  it('dispatches latest and specific actions', async () => {
    const user = userEvent.setup();
    const view = renderModal();

    await user.click(screen.getByText('Download Latest Version').closest('button')!);
    await user.click(screen.getByText('Download Specific Version').closest('button')!);

    expect(view.onDownloadLatest).toHaveBeenCalledOnce();
    expect(view.onDownloadSpecific).toHaveBeenCalledOnce();
  });

  it('locks close, providers and actions while downloading', () => {
    const view = renderModal(true);
    const buttons = screen.getAllByRole('button');

    expect(buttons.every((button) => button.hasAttribute('disabled'))).toBe(true);
    view.container.querySelector('.modal-overlay')?.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    expect(view.onClose).not.toHaveBeenCalled();
  });

  it('closes through the overlay while idle', async () => {
    const user = userEvent.setup();
    const view = renderModal();

    await user.click(view.container.querySelector('.modal-overlay')!);

    expect(view.onClose).toHaveBeenCalledOnce();
  });

  it('places the progress bar between sources and actions with a clickable X cancel button', async () => {
    const user = userEvent.setup();
    const onCancel = vi.fn();
    const view = render(
      <StoreDownloadModal
        game={game}
        source="hubcap"
        isDownloading={true}
        canCancel={true}
        onCancel={onCancel}
        onSourceChange={vi.fn()}
        onDownloadLatest={vi.fn()}
        onDownloadSpecific={vi.fn()}
        onClose={vi.fn()}
      />
    );

    const bodyChildren = Array.from(view.container.querySelector('.modal-body')!.children);
    const sourceIndex = bodyChildren.findIndex((el) => el.classList.contains('source-box'));
    const progressIndex = bodyChildren.findIndex((el) => el.classList.contains('version-progress'));
    const actionIndex = bodyChildren.findIndex((el) => el.classList.contains('big-action-btn'));
    expect(sourceIndex).toBeGreaterThanOrEqual(0);
    expect(progressIndex).toBeGreaterThan(sourceIndex);
    expect(actionIndex).toBeGreaterThan(progressIndex);

    await user.click(screen.getByRole('button', { name: 'Cancel download' }));
    expect(onCancel).toHaveBeenCalledOnce();
  });

  it('shows blue availability dots on Hubcap and LuaTools when available', () => {
    const view = render(
      <StoreDownloadModal
        game={{ ...game, has_manifest: true }}
        source="hubcap"
        luaToolsAvailable={true}
        isDownloading={false}
        onSourceChange={vi.fn()}
        onDownloadLatest={vi.fn()}
        onDownloadSpecific={vi.fn()}
        onClose={vi.fn()}
      />
    );

    expect(view.container.querySelectorAll('.source-available-dot')).toHaveLength(2);
    expect(screen.getByLabelText('Available on Hubcap')).toBeInTheDocument();
    expect(screen.getByLabelText('Available on LuaTools')).toBeInTheDocument();
  });
});
