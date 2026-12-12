import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import { BackupNoticeModal } from './FeatureNoticeModal';

describe('BackupNoticeModal', () => {
  it('explains the upcoming backup view and where automatic backups live on disk', async () => {
    const user = userEvent.setup();
    const onClose = vi.fn();
    render(<BackupNoticeModal onClose={onClose} />);

    expect(screen.getByText('Backup')).toBeInTheDocument();
    expect(screen.getByText(/not available yet/i)).toBeInTheDocument();
    expect(screen.getByText(/local and cloud backups/i)).toBeInTheDocument();
    expect(screen.getByText(/\.lua\/\.manifest.*achievements.*playtime/i)).toBeInTheDocument();
    expect(screen.getByText('AetherDesk/AetherData/backup/<appid>')).toBeInTheDocument();

    await user.click(screen.getByText('Close'));
    expect(onClose).toHaveBeenCalledOnce();
  });
});
