import { usePreferredDark, useWatch } from '@reause/core'
import { useEffect, useState } from 'react'
import { commands } from '@/ipc'
import { useDshStyle } from './use-dsh-style'

export function resolveTheme(
  preference: 'dark' | 'light' | 'system' | null | undefined,
  systemDark: boolean,
): 'dark' | 'light' {
  return preference === 'light' || preference === 'dark'
    ? preference
    : (systemDark ? 'dark' : 'light')
}

export function getInitialTheme(): 'dark' | 'light' {
  const initialTheme = (globalThis as { __DSH_SHELL_THEME__?: 'dark' | 'light' | 'system' }).__DSH_SHELL_THEME__
  return resolveTheme(initialTheme, window.matchMedia('(prefers-color-scheme: dark)').matches)
}

export function useThemeAdaptive(followSystem = false) {
  const [themePreference, setThemePreference] = useState<'dark' | 'light' | 'system' | null>(null)
  useEffect(() => {
    let cancelled = false
    commands.getDshTheme().then((theme) => {
      if (!cancelled)
        setThemePreference(theme)
    }).catch(() => {})
    return () => {
      cancelled = true
    }
  }, [])
  const [dshStyle] = useDshStyle()
  const systemDark = usePreferredDark()
  const preference = followSystem ? 'system' : themePreference
  const theme = preference === null ? getInitialTheme() : resolveTheme(preference, systemDark)
  useWatch(
    dshStyle.colorScheme || theme,
    value => document.documentElement.dataset.theme = value,
    { immediate: true },
  )
}
