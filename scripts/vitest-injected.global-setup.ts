import { buildInjected } from '../apps/desktop/scripts/build-injected'

export default async function setup(): Promise<void> {
  await buildInjected()
}
