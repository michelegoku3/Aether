import { fireEvent, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { InstallLocationWarningModal } from './InstallLocationWarningModal';

describe('InstallLocationWarningModal', () => {
  it('shows the blocked folder path and instructions to move and use Shortcut', () => {
    const onOpenFolder = vi.fn();
    const onCloseApp = vi.fn();
    const view = render(
      <InstallLocationWarningModal
        installRoot="C:\Users\Giulia\Desktop"
        protectedFolder="Desktop"
        onOpenFolder={onOpenFolder}
        onCloseApp={onCloseApp}
      />
    );

    expect(view.getByText('AetherDesk is not in its own folder')).toBeInTheDocument();
    expect(view.container.textContent).toContain('Desktop');
    expect(view.container.textContent).toContain('C:\\Users\\Giulia\\Desktop');
    expect(view.container.textContent).toContain('AetherDesk.exe');
    expect(view.container.textContent).toContain('Shortcut');
    expect(view.container.textContent).toContain('Settings');
    const paragraphs = view.container.querySelectorAll('.uninstall-modal-copy');
    expect(paragraphs).toHaveLength(3);
    expect(paragraphs[1].textContent).toContain('a folder named AetherDesk');
    expect(paragraphs[2].textContent).toContain('Shortcut');
    expect(paragraphs[2].textContent).toContain('Settings → Aether');
    expect(view.queryByRole('button', { name: /close modal/i })).toBeNull();
  });

  it('cannot be dismissed with Escape or clicking the overlay', () => {
    const onOpenFolder = vi.fn();
    const onCloseApp = vi.fn();
    const view = render(
      <InstallLocationWarningModal
        installRoot="C:\Users\Giulia\Desktop"
        protectedFolder="Desktop"
        onOpenFolder={onOpenFolder}
        onCloseApp={onCloseApp}
      />
    );

    fireEvent.keyDown(window, { key: 'Escape' });
    const overlay = view.container.querySelector('.modal-overlay');
    if (overlay) {
      fireEvent.click(overlay);
    }

    expect(onOpenFolder).not.toHaveBeenCalled();
    expect(onCloseApp).not.toHaveBeenCalled();
  });

  it('runs Open Folder and Close AetherDesk actions', () => {
    const onOpenFolder = vi.fn();
    const onCloseApp = vi.fn();
    const view = render(
      <InstallLocationWarningModal
        installRoot="C:\Users\Giulia\Desktop"
        protectedFolder="Desktop"
        onOpenFolder={onOpenFolder}
        onCloseApp={onCloseApp}
      />
    );

    fireEvent.click(view.getByRole('button', { name: 'Open Folder' }));
    expect(onOpenFolder).toHaveBeenCalledOnce();

    fireEvent.click(view.getByRole('button', { name: 'Close AetherDesk' }));
    expect(onCloseApp).toHaveBeenCalledOnce();
  });
});
