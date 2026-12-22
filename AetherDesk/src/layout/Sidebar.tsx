import { memo } from 'react';

export type TabType = 'aether' | 'home' | 'store' | 'library' | 'backup' | 'settings' | 'log';

interface SidebarProps {
  activeTab: TabType;
  onTabChange: (tab: TabType) => void;
  onSteamAction: () => void;
  // Steam state from the shared monitor (core::steam_monitor): null = waiting
  // for the first read. Drives the Start/Restart label.
  steamRunning: boolean | null;
  // True while a Start/Restart action is in flight (restart includes waiting
  // for the process to exit): the button is inhibited to avoid double spawns
  // racing shutdown.
  steamBusy?: boolean;
  dllUpdateAvailable: boolean; // Received from parent (App.tsx)
  updateIsTest: boolean; // Whether the shown update is a test build (red)
  steamSafeUpdateAvailable?: boolean; // Verified Steam client update ready while blocked (green)
  steamDowngradeAvailable?: boolean; // Steam on unapproved build / beta: downgrade recommended (red)
  /** True while an Aether tab operation locks navigation and Steam actions. */
  locked?: boolean;
}

const LOCKED_TOOLTIP = 'An update is in progress. Please wait for it to finish.';

export const Sidebar = memo(function Sidebar({
  activeTab,
  onTabChange,
  onSteamAction,
  steamRunning,
  steamBusy,
  dllUpdateAvailable,
  updateIsTest,
  steamSafeUpdateAvailable = false,
  steamDowngradeAvailable = false,
  locked = false,
}: SidebarProps) {
  const lockedTitle = locked ? LOCKED_TOOLTIP : undefined;
  return (
    <aside className="sidebar">
      {/* TOP NAVIGATION SECTION */}
      <div className="sidebar-top">
        {/* Brand Header */}
        <div className="sidebar-brand">
          <div className="brand-icon">Æ</div>
          <span className="brand-name">AETHER</span>
        </div>

        {/* Separator Line */}
        <div className="separator brand-separator"></div>

        {/* Home */}
        <button
          onClick={() => onTabChange('home')}
          className={`nav-item ${activeTab === 'home' ? 'active' : ''}`}
          disabled={locked}
          title={lockedTitle}
        >
          Home
        </button>

        {/* Store */}
        <button
          onClick={() => onTabChange('store')}
          className={`nav-item ${activeTab === 'store' ? 'active' : ''}`}
          disabled={locked}
          title={lockedTitle}
        >
          Store
        </button>

        {/* Library */}
        <button
          onClick={() => onTabChange('library')}
          className={`nav-item ${activeTab === 'library' ? 'active' : ''}`}
          disabled={locked}
          title={lockedTitle}
        >
          Library
        </button>

        <button
          type="button"
          className={`nav-item ${activeTab === 'backup' ? 'active' : ''}`}
          onClick={() => onTabChange('backup')}
          disabled={locked}
          title={lockedTitle}
        >
          Backup
        </button>

        {/* Separator Line */}
        <div className="separator"></div>

        {/* Aether */}
        <button
          onClick={() => onTabChange('aether')}
          className={`nav-item ${activeTab === 'aether' ? 'active' : ''}`}
          style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}
          disabled={locked}
          title={lockedTitle}
        >
          <span>Aether</span>
          {dllUpdateAvailable ? (
            <span
              className={`sidebar-update-dot${updateIsTest ? ' test' : ''}`}
              title={updateIsTest ? 'Aether TEST update available!' : 'AetherDLL update available!'}
            ></span>
          ) : steamDowngradeAvailable ? (
            <span
              className="sidebar-update-dot steam-downgrade"
              title="Steam is on an unapproved build — downgrade to the approved version."
            ></span>
          ) : steamSafeUpdateAvailable ? (
            <span className="sidebar-update-dot steam-safe" title="A verified Steam client update is ready!"></span>
          ) : null}
        </button>

        {/* Settings */}
        <button
          onClick={() => onTabChange('settings')}
          className={`nav-item ${activeTab === 'settings' ? 'active' : ''}`}
          disabled={locked}
          title={lockedTitle}
        >
          Settings
        </button>

        {/* Logs */}
        <button
          onClick={() => onTabChange('log')}
          className={`nav-item ${activeTab === 'log' ? 'active' : ''}`}
          disabled={locked}
          title={lockedTitle}
        >
          Logs
        </button>
      </div>

      {/* Spacing is handled automatically by CSS flexbox spacing on .sidebar */}

      {/* BOTTOM SECTION */}
      <div className="sidebar-footer">
        {/* Separator Line */}
        <div className="separator"></div>

        {/* Start/Restart Steam Button (Action, not a tab): START = spawn only
            (never kill), RESTART = kill + wait-for-exit + spawn; the label
            follows the shared monitor state (runtime-state push, reconciled
            by useSteamRuntime so a missed event cannot leave it stale). */}
        <button
          onClick={onSteamAction}
          className="nav-item restart-steam-btn"
          disabled={Boolean(steamBusy || locked)}
          title={lockedTitle}
        >
          {steamBusy ? 'Working…' : steamRunning === null ? 'Steam' : steamRunning ? 'Restart Steam' : 'Start Steam'}
        </button>
      </div>
    </aside>
  );
});
export type { SidebarProps };
