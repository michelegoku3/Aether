import { memo } from 'react';
import type { AppSettings } from '../hooks/useSettings';
import { describeToolState } from './backup/backupFormat';
import { useBackupController } from './backup/useBackupController';
import { BackupGamesTab } from './backup/BackupGamesTab';
import { BackupSetupTab } from './backup/BackupSetupTab';
import { BackupModals } from './backup/BackupModals';

export interface BackupViewProps {
  onSettingsUpdated?: (settings: AppSettings) => void;
}

export const BackupView = memo(function BackupView({ onSettingsUpdated }: BackupViewProps) {
  const c = useBackupController(onSettingsUpdated);

  return (
    <div className="settings-view backup-view">
      <div className="settings-header">
        <h1 className="settings-title">Backup</h1>
        <p className="settings-subtitle">
          Back up and restore game saves, achievements, playtime, and Aether manifests across your PCs.
        </p>
      </div>
      <div className="settings-separator"></div>

      {c.status === null ? (
        <div className="dlc-modal-center backup-loading-state">
          <p className="dlc-modal-muted">Checking backup tools...</p>
        </div>
      ) : !c.toolsReady ? (
        <div className="backup-gate-wrap">
          <div className="backup-gate-card">
            <h2 className="backup-gate-title">Backup Tools required</h2>
            <p className="backup-gate-copy">
              Backup requires <strong>Ludusavi</strong> to detect and archive game saves and <strong>rclone</strong> to
              sync them with your cloud storage.
            </p>
            <div className="backup-gate-tools">
              {[c.status.ludusavi, c.status.rclone].map((tool) => (
                <div className="backup-gate-tool-row" key={tool.toolId}>
                  <span className="backup-gate-tool-name">{tool.displayName}</span>
                  {tool.state === 'ready' ? (
                    <span className="backup-gate-tool-state backup-gate-tool-state--ready">
                      {describeToolState(tool)}
                    </span>
                  ) : (
                    <button
                      type="button"
                      className="panel-btn backup-gate-install-btn"
                      aria-label={`Install ${tool.displayName}`}
                      onClick={() => c.setToolInstallTarget(tool)}
                    >
                      Install
                    </button>
                  )}
                </div>
              ))}
            </div>
          </div>
        </div>
      ) : (
        <div className="settings-form backup-content">
          <div className="version-tabs backup-tabs" role="tablist" aria-label="Backup sections">
            <button
              type="button"
              role="tab"
              aria-selected={c.activeTab === 'setup'}
              className={`version-tab${c.activeTab === 'setup' ? ' active' : ''}`}
              onClick={() => {
                c.userSelectedTabRef.current = true;
                c.setActiveTab('setup');
              }}
            >
              Setup
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={c.activeTab === 'games'}
              className={`version-tab${c.activeTab === 'games' ? ' active' : ''}`}
              onClick={() => {
                c.userSelectedTabRef.current = true;
                c.setActiveTab('games');
              }}
            >
              Games
            </button>
          </div>

          {c.activeTab === 'games' && (
            <BackupGamesTab
              anySyncBusy={c.anySyncBusy}
              batchProgress={c.batchProgress}
              activeTransfer={c.activeTransfer}
              activeAppId={c.cloud.activeAppId}
              searchQuery={c.searchQuery}
              setSearchQuery={c.setSearchQuery}
              gamesFilter={c.gamesFilter}
              setGamesFilter={c.setGamesFilter}
              conflictCount={c.conflictCount}
              cancellingSync={c.cancellingSync}
              authorizing={c.authorizing}
              toolsReady={c.toolsReady}
              cloudReady={c.cloudReady}
              loadingGames={c.loadingGames}
              checkingCloud={c.cloud.checkingCloud}
              allGames={c.allGames}
              filteredGames={c.filteredGames}
              totalLocalBackupBytes={c.totalLocalBackupBytes}
              remoteStatusByApp={c.cloud.remoteStatusByApp}
              openMenuAppId={c.openMenuAppId}
              setOpenMenuAppId={c.setOpenMenuAppId}
              updatingExcluded={c.updatingExcluded}
              handleCancelSync={c.handleCancelSync}
              handleSyncAll={c.handleSyncAll}
              refreshGames={c.refreshGames}
              refreshRemoteStatus={c.cloud.refreshRemoteStatus}
              handleIncludeGame={c.handleIncludeGame}
              openConflict={c.cloud.openConflict}
              handleGameSmartSync={c.handleGameSmartSync}
              openExcludeModal={c.openExcludeModal}
              handleGameBackup={c.handleGameBackup}
              handleGameRestore={c.handleGameRestore}
              handleOpenSaveFolder={c.handleOpenSaveFolder}
              openSafetyModal={c.openSafetyModal}
              openPathsModal={c.openPathsModal}
            />
          )}

          {c.activeTab === 'setup' && (
            <BackupSetupTab
              needsInitialSync={c.needsInitialSync}
              bannerDismissed={c.bannerDismissed}
              cloudReady={c.cloudReady}
              handleDismissBanner={c.handleDismissBanner}
              cloudIncludeLuaManifests={c.cloudIncludeLuaManifests}
              cloudIncludeSaves={c.cloudIncludeSaves}
              cloudIncludeAchievements={c.cloudIncludeAchievements}
              cloudIncludePlaytime={c.cloudIncludePlaytime}
              cloudAutoSyncOnExit={c.cloudAutoSyncOnExit}
              safetyRetention={c.safetyRetention}
              persistCloudPatch={c.persistCloudPatch}
              selectedProvider={c.selectedProvider}
              setSelectedProvider={c.setSelectedProvider}
              userEditedProviderRef={c.userEditedProviderRef}
              remotePath={c.remotePath}
              setRemotePath={c.setRemotePath}
              settings={c.settings}
              driveClientId={c.driveClientId}
              setDriveClientId={c.setDriveClientId}
              driveClientSecret={c.driveClientSecret}
              setDriveClientSecret={c.setDriveClientSecret}
              s3Endpoint={c.s3Endpoint}
              setS3Endpoint={c.setS3Endpoint}
              s3Bucket={c.s3Bucket}
              setS3Bucket={c.setS3Bucket}
              s3Region={c.s3Region}
              setS3Region={c.setS3Region}
              s3AccessKey={c.s3AccessKey}
              setS3AccessKey={c.setS3AccessKey}
              s3SecretKey={c.s3SecretKey}
              setS3SecretKey={c.setS3SecretKey}
              webdavUrl={c.webdavUrl}
              setWebdavUrl={c.setWebdavUrl}
              webdavVendor={c.webdavVendor}
              setWebdavVendor={c.setWebdavVendor}
              webdavUser={c.webdavUser}
              setWebdavUser={c.setWebdavUser}
              webdavPass={c.webdavPass}
              setWebdavPass={c.setWebdavPass}
              isSelectedProviderConnected={c.isSelectedProviderConnected}
              authorizing={c.authorizing}
              disconnecting={c.disconnecting}
              testing={c.testing}
              isOAuth={c.isOAuth}
              configuredProvider={c.configuredProvider}
              providerDisabledTitle={c.providerDisabledTitle}
              handleDisconnectProvider={c.handleDisconnectProvider}
              handleConnectProvider={c.handleConnectProvider}
              handleCancelAuth={c.handleCancelAuth}
              handleTestConnection={c.handleTestConnection}
              transferringArchive={c.transferringArchive}
              anySyncBusy={c.anySyncBusy}
              handleExportBackup={c.handleExportBackup}
              handleImportBackup={c.handleImportBackup}
              handleOpenBackupRoot={c.handleOpenBackupRoot}
            />
          )}
        </div>
      )}

      <BackupModals
        toolInstallTarget={c.toolInstallTarget}
        setToolInstallTarget={c.setToolInstallTarget}
        handleToolInstalled={c.handleToolInstalled}
        pathsModalGame={c.pathsModalGame}
        setPathsModalGame={c.setPathsModalGame}
        draftCustomPath={c.draftCustomPath}
        setDraftCustomPath={c.setDraftCustomPath}
        savingPaths={c.savingPaths}
        handlePickCustomFolder={c.handlePickCustomFolder}
        handleSaveCustomPaths={c.handleSaveCustomPaths}
        safetyModalGame={c.safetyModalGame}
        setSafetyModalGame={c.setSafetyModalGame}
        loadingSafety={c.loadingSafety}
        safetySnapshots={c.safetySnapshots}
        handleRestoreSafetySnapshot={c.handleRestoreSafetySnapshot}
        excludeModalGame={c.excludeModalGame}
        setExcludeModalGame={c.setExcludeModalGame}
        updatingExcluded={c.updatingExcluded}
        cloudReady={c.cloudReady}
        deleteExcludedBackup={c.deleteExcludedBackup}
        setDeleteExcludedBackup={c.setDeleteExcludedBackup}
        handleConfirmExclude={c.handleConfirmExclude}
        cloudBusy={c.cloud.busy}
        remoteStatusByApp={c.cloud.remoteStatusByApp}
        conflict={c.cloud.conflict}
        conflictGameName={c.conflictGameName}
        progress={c.cloud.progress}
        resolvingConflictChoice={c.cloud.resolvingConflictChoice}
        resolveConflict={c.cloud.resolveConflict}
        dismissConflict={c.cloud.dismissConflict}
        pendingSteamClose={c.cloud.pendingSteamClose}
        confirmSteamClose={c.cloud.confirmSteamClose}
        confirmRestoreSavesOnly={c.cloud.confirmRestoreSavesOnly}
        cancelSteamClose={c.cloud.cancelSteamClose}
        cloudIncludeSaves={c.cloudIncludeSaves}
        activeScope={c.activeScope}
        refreshEverything={c.refreshEverything}
      />
    </div>
  );
});
