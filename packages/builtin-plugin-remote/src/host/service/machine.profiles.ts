import type { MachineProfile, MachineSaveRow, MachineSecretWrite, MachineView } from '../types/index'
import type { SshHostBlock } from '../utils/ssh-config'
import type { RemoteTransportCapabilities } from './transport.types'
import { DEFAULT_REMOTE_PORT, DEFAULT_SSH_PORT } from '../../shared/constants'
import { messageOf } from '../../shared/error'
import { DEFAULT_MACHINE_TRANSPORT } from '../config/constants'
import { MachineId, RemoteError } from '../types/index'
import { discoverableHosts, lookupSshConfig } from '../utils/ssh-config'

const GATEWAY_PORTS_EXHAUSTED = 'ERR_GATEWAY_PORTS_EXHAUSTED'

export function buildProfile(
  machineId: MachineId,
  row: MachineSaveRow,
  secrets: MachineSecretWrite | undefined,
  existing: MachineProfile | undefined,
): MachineProfile {
  const next: MachineProfile = {
    id: machineId,
    name: row.name,
    host: row.host,
    port: row.port,
    user: row.user,
    remotePort: row.remotePort,
  }
  if (existing !== undefined) {
    if (existing.password !== undefined)
      next.password = existing.password
    if (existing.passphrase !== undefined)
      next.passphrase = existing.passphrase
  }
  if (row.startCommand !== undefined && row.startCommand !== '')
    next.startCommand = row.startCommand
  if (row.profileName !== undefined && row.profileName !== '')
    next.profileName = row.profileName
  if (row.color !== undefined && row.color !== '')
    next.color = row.color
  if (row.tintBorder === true)
    next.tintBorder = true
  if (secrets !== undefined) {
    if (secrets.password !== undefined && secrets.password !== '')
      next.password = secrets.password
    if (secrets.passphrase !== undefined && secrets.passphrase !== '')
      next.passphrase = secrets.passphrase
  }
  return next
}

export function defaultStartCommandFor(template: string | undefined, remotePort: number): string | undefined {
  if (template === undefined || template === '')
    return undefined
  return template.replaceAll('{port}', String(remotePort))
}

export function applyStartDefaults(
  profiles: ReadonlyMap<MachineId, MachineProfile>,
  startCommandTemplate: string | undefined,
): Map<MachineId, MachineProfile> {
  const next = new Map<MachineId, MachineProfile>()
  for (const [id, profile] of profiles) {
    const startCommand = profile.startCommand ?? defaultStartCommandFor(startCommandTemplate, profile.remotePort)
    next.set(id, { ...profile, ...startCommand === undefined ? {} : { startCommand } })
  }
  return next
}

export function discoveredProfiles(
  blocks: SshHostBlock[],
  manual: ReadonlyMap<MachineId, MachineProfile>,
  defaults: { remotePort?: number, startCommandTemplate?: string } = {},
): Map<MachineId, MachineProfile> {
  const discovered = new Map<MachineId, MachineProfile>()
  const remotePort = defaults.remotePort ?? DEFAULT_REMOTE_PORT
  const startCommand = defaultStartCommandFor(defaults.startCommandTemplate, remotePort)
  for (const alias of discoverableHosts(blocks)) {
    const id = MachineId(alias)
    if (manual.has(id))
      continue
    const settings = lookupSshConfig(blocks, alias)
    discovered.set(id, {
      id,
      name: alias,
      host: alias,
      port: settings.port ?? DEFAULT_SSH_PORT,
      user: settings.user ?? '',
      remotePort,
      ...startCommand === undefined ? {} : { startCommand },
    })
  }
  return discovered
}

export function profileView(profile: MachineProfile): MachineView {
  return {
    id: profile.id,
    name: profile.name,
    host: profile.host,
    port: profile.port,
    user: profile.user,
    hasPassword: profile.password !== undefined,
    hasPassphrase: profile.passphrase !== undefined,
    remotePort: profile.remotePort,
    ...profile.profileName === undefined ? {} : { profileName: profile.profileName },
    ...profile.startCommand === undefined ? {} : { startCommand: profile.startCommand },
    ...profile.color === undefined ? {} : { color: profile.color },
    ...profile.tintBorder === true ? { tintBorder: true } : {},
  }
}

export function unsupportedCapabilityMessage(profile: MachineProfile, capability: keyof RemoteTransportCapabilities): string {
  return `transport "${profile.transport ?? DEFAULT_MACHINE_TRANSPORT}" cannot ${capability} on this machine`
}

export function assertCapabilities(
  machineId: MachineId,
  profile: MachineProfile,
  capabilities: RemoteTransportCapabilities,
  required: readonly (keyof RemoteTransportCapabilities)[],
): void {
  for (const capability of required) {
    if (!capabilities[capability])
      throw new RemoteError('machine-transport-unsupported', machineId, unsupportedCapabilityMessage(profile, capability))
  }
}

export function outboundEntryId(machineId: MachineId): string {
  return `remote-outbound:${machineId}`
}

/** 网关端口耗尽的判据：内核只在「候选全被登记表占用」或「每个候选都撞上 EADDRINUSE」时抛出，无人重试能改变这一点。 */
export function isGatewayPortExhausted(error: unknown): boolean {
  const code = (error as NodeJS.ErrnoException | null)?.code
  return code === 'EADDRINUSE' || code === GATEWAY_PORTS_EXHAUSTED
}

export function describeSshFailure(error: unknown): string {
  return messageOf(error) || 'SSH connection failed'
}
