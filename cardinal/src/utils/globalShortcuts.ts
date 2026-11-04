import { invoke } from '@tauri-apps/api/core';
import { register, unregisterAll } from '@tauri-apps/plugin-global-shortcut';

export const DEFAULT_QUICK_LAUNCH_SHORTCUT = 'Command+Shift+Space';

const STORAGE_KEY = 'cardinal.quickLaunchShortcut';

export function getStoredQuickLaunchShortcut(): string {
  if (typeof window === 'undefined') {
    return DEFAULT_QUICK_LAUNCH_SHORTCUT;
  }
  try {
    const stored = window.localStorage.getItem(STORAGE_KEY)?.trim();
    return stored ? stored : DEFAULT_QUICK_LAUNCH_SHORTCUT;
  } catch (error) {
    console.warn('Unable to read saved quick launch shortcut', error);
    return DEFAULT_QUICK_LAUNCH_SHORTCUT;
  }
}

export function persistQuickLaunchShortcut(shortcut: string): void {
  if (typeof window === 'undefined') {
    return;
  }
  try {
    window.localStorage.setItem(STORAGE_KEY, shortcut);
  } catch (error) {
    console.warn('Unable to persist quick launch shortcut', error);
  }
}

/** 注册失败时抛错，让设置界面可以回滚并提示。 */
export async function applyQuickLaunchShortcut(shortcut: string): Promise<void> {
  await unregisterAll();
  await register(shortcut, (event) => {
    if (event.state === 'Released') {
      void invoke('toggle_main_window');
    }
  });
}

export async function initializeGlobalShortcuts(): Promise<void> {
  try {
    await applyQuickLaunchShortcut(getStoredQuickLaunchShortcut());
  } catch (error) {
    console.error('Failed to register global shortcuts', error);
  }
}