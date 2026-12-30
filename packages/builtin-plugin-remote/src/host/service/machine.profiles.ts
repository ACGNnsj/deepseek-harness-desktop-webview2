import type { ClientRequest } from 'node:http'
import type { MachineProfile, MachineSaveRow, MachineSecretWrite, RemoteSession } from '../types/index'
import type { SshHostBlock } from '../utils/ssh-config'
import type { RemoteTransportCapabilities } from './transport.types'
import { request } from 'node:http'
import { join } from 'pathe'
import { DEFAULT_REMOTE_PORT, DEFAULT_SSH_PORT } from '../../shared/constants'
import { messageOf } from '../../shared/error'
import { DEFAULT_MACHINE_TRANSPORT } from '../config/constants'
import { harnessHome, hostConfig, machineProfiles, machineRuntimeDeps, machineTable } from '../config/runtime'
import { MachineId, RemoteError } from '../types/index'
import { discoverableHosts, lookupSshConfig } from '../utils/ssh-config'
import { credentialsCopyCommand, describeExecFailure, readEnvCredentials } from './bootstrap.utils'

const TUNNEL_PROBE_TIMEOUT_MS = 2_000

const GATEWAY_PORTS_EXHAUSTED = 'ERR_GATEWAY_PORTS_EXHAUSTED'

export function manualProfiles(): Map<MachineId, MachineProfile> {
  return new Map(machineTable.machines)
}

export function buildProfile(machineId: MachineId, row: MachineSaveRow, secrets: MachineSecretWrite | undefined, existing: MachineProfile | undefined): MachineProfile {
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

function defaultStartCommandFor(remotePort: number): string | undefined {
  const template = hostConfig().startCommand
  if (template === undefined || template === '')
    return undefined
  return template.replaceAll('{port}', String(remotePort))
}

export function applyStartDefaults(profiles: Map<MachineId, MachineProfile>): Map<MachineId, MachineProfile> {
  const next = new Map<MachineId, MachineProfile>()
  for (const [id, profile] of profiles) {
    const startCommand = profile.startCommand ?? defaultStartCommandFor(profile.remotePort)
    next.set(id, { ...profile, ...startCommand === undefined ? {} : { startCommand } })
  }
  return next
}

export function discoveredProfiles(blocks: SshHostBlock[], manual: Map<MachineId, MachineProfile>): Map<MachineId, MachineProfile> {
  const discovered = new Map<MachineId, MachineProfile>()
  const remotePort = hostConfig().remotePort ?? DEFAULT_REMOTE_PORT
  const startCommand = defaultStartCommandFor(remotePort)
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

export function requireProfile(machineId: MachineId): MachineProfile {
  const profile = machineProfiles.get(machineId)
  if (profile === undefined)
    throw new RemoteError('machine-not-found', machineId, `no SSH machine profile "${machineId}"`)
  return profile
}

export function transportCapabilities(profile: MachineProfile): RemoteTransportCapabilities {
  return machineRuntimeDeps().transport.resolve(profile).capabilities
}

export function unsupportedCapabilityMessage(profile: MachineProfile, capability: keyof RemoteTransportCapabilities): string {
  return `transport "${profile.transport ?? DEFAULT_MACHINE_TRANSPORT}" cannot ${capability} on this machine`
}

export function requireCapabilities(machineId: MachineId, profile: MachineProfile, required: readonly (keyof RemoteTransportCapabilities)[]): void {
  const capabilities = transportCapabilities(profile)
  for (const capability of required) {
    if (!capabilities[capability])
      throw new RemoteError('machine-transport-unsupported', machineId, unsupportedCapabilityMessage(profile, capability))
  }
}

export function outboundEntryId(machineId: MachineId): string {
  return `remote-outbound:${machineId}`
}

export function tunnelRefused(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const request = probeRequest(port)
    const timer = setTimeout(() => {
      request.destroy()
      resolve(false)
    }, TUNNEL_PROBE_TIMEOUT_MS)
    const settle = (refused: boolean): void => {
      clearTimeout(timer)
      resolve(refused)
    }
    request.on('response', (response) => {
      response.resume()
      settle(false)
    })
    request.on('error', (error) => {
      settle(codeOf(error) === 'ECONNREFUSED')
    })
    request.end()
  })
}

function probeRequest(port: number): ClientRequest {
  return request({ host: '127.0.0.1', port, method: 'HEAD', path: '/', agent: false, headers: { connection: 'close' } })
}

function codeOf(error: unknown): string | undefined {
  return (error as NodeJS.ErrnoException | null)?.code
}

/** 网关端口耗尽的判据：内核只在「候选全被登记表占用」或「每个候选都撞上 EADDRINUSE」时抛出，无人重试能改变这一点。 */
export function isGatewayPortExhausted(error: unknown): boolean {
  const code = codeOf(error)
  return code === 'EADDRINUSE' || code === GATEWAY_PORTS_EXHAUSTED
}

export async function copyCredentials(session: RemoteSession): Promise<boolean> {
  const credentials = readEnvCredentials(join(harnessHome(), '.env'))
  const apiKey = credentials.apiKey
  if (apiKey === undefined)
    return false
  const result = await session.exec(credentialsCopyCommand({
    apiKey,
    ...credentials.baseUrl === undefined ? {} : { baseUrl: credentials.baseUrl },
  }))
  if (result.code !== 0)
    throw new Error(`writing remote credentials failed: ${describeExecFailure(result.code, result.stderr)}`)
  return result.stdout.includes('copied')
}

export function describeSshFailure(error: unknown): string {
  return messageOf(error) || 'SSH connection failed'
}
