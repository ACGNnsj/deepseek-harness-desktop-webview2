import { cssr } from 'dsh-tauri-ui/client'
import { MODELS_CSS } from './styles.models'
import { ONBOARDING_CSS, ONBOARDING_DIALOG_CSS, WELCOME_CSS } from './styles.onboarding'

const { c } = cssr

export const modelStyles: Record<string, string> = Object.fromEntries([...MODELS_CSS.matchAll(/\.(zGbnIq_(\w+))/g)].map(([, className, key]) => [key, className]))
export const welcomeStyles: Record<string, string> = Object.fromEntries([...WELCOME_CSS.matchAll(/\.(zGbnIqw_(\w+))/g)].map(([, className, key]) => [key, className]))
export const onboardingStyles: Record<string, string> = Object.fromEntries([...ONBOARDING_CSS.matchAll(/\.(zGbnIqo_(\w+))/g)].map(([, className, key]) => [key, className]))
export const onboardingDialogStyles: Record<string, string> = Object.fromEntries([...ONBOARDING_DIALOG_CSS.matchAll(/\.(zGbnIqd_(\w+))/g)].map(([, className, key]) => [key, className]))

export const modelsStylesNode = c([MODELS_CSS, WELCOME_CSS, ONBOARDING_CSS, ONBOARDING_DIALOG_CSS])
