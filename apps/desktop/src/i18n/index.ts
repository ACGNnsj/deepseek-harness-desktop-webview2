import type { BackendModule, ReadCallback } from 'i18next'
import type { BundledLanguage } from './index.detector'
import i18next from 'i18next'
import { initReactI18next } from 'react-i18next'
import { commands } from '@/ipc'
import { store } from '../store'
import { LANGUAGE_STORAGE_KEY, languageDetector, normalizeLanguage } from './index.detector'
import enUS from './locales/en-US.json'

const LOCALE_LOADERS: Partial<Record<BundledLanguage, () => Promise<{ default: Record<string, string> }>>> = {
  'zh-CN': () => import('./locales/zh-CN.json'),
  'ko-KR': () => import('./locales/ko-KR.json'),
  'ru-RU': () => import('./locales/ru-RU.json'),
  'ar-SA': () => import('./locales/ar-SA.json'),
}

export const localeBackend: BackendModule = {
  type: 'backend',
  init() {},
  read(language: string, _namespace: string, callback: ReadCallback) {
    const normalized = normalizeLanguage(language)
    if (normalized === 'en-US') {
      callback(null, enUS)
      return
    }
    const loader = normalized ? LOCALE_LOADERS[normalized] : undefined
    if (!loader) {
      callback(null, {})
      return
    }
    loader()
      .then(module => callback(null, module.default))
      .catch(error => callback(error as Error, false))
  },
}

export const i18n = i18next

void i18next
  .use(localeBackend)
  .use(languageDetector)
  .use(initReactI18next)
  .init({
    fallbackLng: 'en-US',
    partialBundledLanguages: true,
    resources: {
      'en-US': { translation: enUS },
    },
    interpolation: { escapeValue: false },
    react: { useSuspense: false },
    keySeparator: false,
    nsSeparator: false,
    initAsync: false,
  })

/** 后端接受的语言短码：zh / ko / en / ru / ar。 */
function backendLanguage(language: string): 'zh' | 'ko' | 'en' | 'ru' | 'ar' {
  const bundled = normalizeLanguage(language) ?? 'en-US'
  return bundled.slice(0, 2) as 'zh' | 'ko' | 'en' | 'ru' | 'ar'
}

/**
 * 提交一次用户显式选择的语言。
 *
 * 桌面壳与内嵌 dsh 页面是两条独立链路：前者读 `.store.dat`，后者读核心的
 * `locale.preference`。只改其中一条就会出现「菜单中文、页面英文」的割裂，
 * 所以两处写入必须在这里同时发生。
 */
export async function changeLanguage(language: string): Promise<void> {
  const bundled = normalizeLanguage(language) ?? 'en-US'
  await i18n.changeLanguage(bundled)
  localStorage?.setItem(LANGUAGE_STORAGE_KEY, bundled)
  store.setting.language = bundled
  await commands.setLanguage(backendLanguage(bundled))
}
