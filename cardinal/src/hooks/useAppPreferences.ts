import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { i18n as I18nInstance } from 'i18next';
import { OPEN_PREFERENCES_EVENT } from '../constants/appEvents';
import { getBrowserLanguage } from '../i18n/config';
import { applyThemePreference, persistThemePreference } from '../theme';
import { setTrayEnabled, refreshTray } from '../tray';
import { getStoredTrayIconEnabled, persistTrayIconEnabled } from '../trayIconPreference';
import { setWatchConfig } from '../utils/watchConfig';
import {
  DEFAULT_QUICK_LAUNCH_SHORTCUT,
  applyQuickLaunchShortcut,
  getStoredQuickLaunchShortcut,
  persistQuickLaunchShortcut,
} from '../utils/globalShortcuts';
import type { FullDiskAccessStatus } from './useFullDiskAccessPermission';
import { useIgnorePaths } from './useIgnorePaths';
import { useIncludePaths } from './useIncludePaths';
import { useWatchRoot } from './useWatchRoot';

type WatchConfigChangePayload = {
  watchRoot: string;
  ignorePaths: string[];
  includePaths: string[];
};

type UseAppPreferencesOptions = {
  fullDiskAccessStatus: FullDiskAccessStatus;
  isCheckingFullDiskAccess: boolean;
  refreshSearchResults: () => void;
  i18n: Pick<I18nInstance, 'changeLanguage'>;
};

type UseAppPreferencesResult = {
  isPreferencesOpen: boolean;
  closePreferences: () => void;
  trayIconEnabled: boolean;
  setTrayIconEnabled: (enabled: boolean) => void;
  watchRoot: string;
  defaultWatchRoot: string;
  ignorePaths: string[];
  defaultIgnorePaths: string[];
  includePaths: string[];
  defaultIncludePaths: string[];
  quickLaunchShortcut: string;
  preferencesResetToken: number;
  handleWatchConfigChange: (next: WatchConfigChangePayload) => void;
  /** 返回 i18n key 表示注册失败，null 表示成功。 */
  handleQuickLaunchShortcutChange: (next: string) => Promise<string | null>;
  handleResetPreferences: () => void;
};

const areStringArraysEqual = (left: string[], right: string[]): boolean =>
  left.length === right.length && left.every((value, index) => value === right[index]);

/**
 * Manages app preferences including watch config, tray, theme, language, and overlay state.
 * Provides actions for updating watch settings and resetting preferences to defaults.
 */
export function useAppPreferences({
  fullDiskAccessStatus,
  isCheckingFullDiskAccess,
  refreshSearchResults,
  i18n,
}: UseAppPreferencesOptions): UseAppPreferencesResult {
  const { watchRoot, setWatchRoot, defaultWatchRoot } = useWatchRoot();
  const { ignorePaths, setIgnorePaths, defaultIgnorePaths } = useIgnorePaths();
  const { includePaths, setIncludePaths, defaultIncludePaths } = useIncludePaths();
  const logicStartedRef = useRef(false);
  const [isPreferencesOpen, setIsPreferencesOpen] = useState(false);
  const [trayIconEnabled, setTrayIconEnabled] = useState<boolean>(() => getStoredTrayIconEnabled());
  const [quickLaunchShortcut, setQuickLaunchShortcut] = useState<string>(() =>
    getStoredQuickLaunchShortcut(),
  );
  const [preferencesResetToken, setPreferencesResetToken] = useState(0);

  useEffect(() => {
    persistTrayIconEnabled(trayIconEnabled);
    void setTrayEnabled(trayIconEnabled);
  }, [trayIconEnabled]);

  useEffect(() => {
    if (typeof window === 'undefined') {
      return;
    }

    const handleOpenPreferences = () => setIsPreferencesOpen(true);
    window.addEventListener(OPEN_PREFERENCES_EVENT, handleOpenPreferences);
    return () => window.removeEventListener(OPEN_PREFERENCES_EVENT, handleOpenPreferences);
  }, []);

  useEffect(() => {
    if (isCheckingFullDiskAccess) {
      return;
    }
    if (fullDiskAccessStatus !== 'granted') {
      return;
    }
    if (!watchRoot) {
      return;
    }
    if (logicStartedRef.current) {
      return;
    }

    logicStartedRef.current = true;
    void invoke('start_logic', { watchRoot, ignorePaths, includePaths });
  }, [fullDiskAccessStatus, ignorePaths, includePaths, isCheckingFullDiskAccess, watchRoot]);

  const applyWatchConfig = useCallback(
    (nextWatchRoot: string, nextIgnorePaths: string[], nextIncludePaths: string[]) => {
      const watchConfigChanged =
        nextWatchRoot !== watchRoot ||
        !areStringArraysEqual(nextIgnorePaths, ignorePaths) ||
        !areStringArraysEqual(nextIncludePaths, includePaths);

      if (!watchConfigChanged) {
        return;
      }

      setWatchRoot(nextWatchRoot);
      setIgnorePaths(nextIgnorePaths);
      setIncludePaths(nextIncludePaths);
      if (logicStartedRef.current && nextWatchRoot) {
        void setWatchConfig({
          watchRoot: nextWatchRoot,
          ignorePaths: nextIgnorePaths,
          includePaths: nextIncludePaths,
        });
      }
      refreshSearchResults();
    },
    [
      ignorePaths,
      includePaths,
      refreshSearchResults,
      setIgnorePaths,
      setIncludePaths,
      setWatchRoot,
      watchRoot,
    ],
  );

  const handleWatchConfigChange = useCallback(
    (next: WatchConfigChangePayload) => {
      applyWatchConfig(next.watchRoot, next.ignorePaths, next.includePaths);
    },
    [applyWatchConfig],
  );

  const handleResetPreferences = useCallback(() => {
    setTrayIconEnabled(false);
    setQuickLaunchShortcut(DEFAULT_QUICK_LAUNCH_SHORTCUT);
    persistQuickLaunchShortcut(DEFAULT_QUICK_LAUNCH_SHORTCUT);
    void applyQuickLaunchShortcut(DEFAULT_QUICK_LAUNCH_SHORTCUT).catch((error) => {
      console.error('Failed to reset quick launch shortcut', error);
    });
    persistThemePreference('system');
    applyThemePreference('system');
    const nextLanguage = getBrowserLanguage();
    void i18n.changeLanguage(nextLanguage);
    setPreferencesResetToken((token) => token + 1);
  }, [i18n]);

  const closePreferences = useCallback(() => setIsPreferencesOpen(false), []);

  const handleQuickLaunchShortcutChange = useCallback(
    async (next: string): Promise<string | null> => {
      const trimmed = next.trim();
      if (!trimmed) {
        return 'preferences.quickLaunch.errors.empty';
      }
      if (trimmed === quickLaunchShortcut) {
        return null;
      }
      try {
        await applyQuickLaunchShortcut(trimmed);
      } catch (error) {
        console.error('Failed to register quick launch shortcut', trimmed, error);
        return 'preferences.quickLaunch.errors.register';
      }
      setQuickLaunchShortcut(trimmed);
      persistQuickLaunchShortcut(trimmed);
      if (trayIconEnabled) {
        void refreshTray().catch((error) => {
          console.error('Failed to refresh tray after shortcut change', error);
        });
      }
      return null;
    },
    [quickLaunchShortcut, trayIconEnabled],
  );

  return {
    isPreferencesOpen,
    closePreferences,
    trayIconEnabled,
    setTrayIconEnabled,
    watchRoot,
    defaultWatchRoot,
    ignorePaths,
    defaultIgnorePaths,
    includePaths,
    defaultIncludePaths,
    quickLaunchShortcut,
    preferencesResetToken,
    handleWatchConfigChange,
    handleQuickLaunchShortcutChange,
    handleResetPreferences,
  };
}
