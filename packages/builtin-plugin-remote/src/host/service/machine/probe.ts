import type { ClientRequest } from 'node:http'
import type { RemoteSession } from '../../types/index'
import { request } from 'node:http'
import { join } from 'pathe'
import { credentialsCopyCommand, describeExecFailure, readEnvCredentials, remoteWebTokenCommand } from '../bootstrap.probe'

const TUNNEL_PROBE_TIMEOUT_MS = 2_000

/** 直连隧道口：只有本机回环上的 ECONNREFUSED 才等于「隧道口不再监听」；转发腿上的复位与超时都算隧道仍在。 */
export function tunnelRefused(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const req = probeRequest(port)
    const timer = setTimeout(() => {
      req.destroy()
      resolve(false)
    }, TUNNEL_PROBE_TIMEOUT_MS)
    const settle = (refused: boolean): void => {
      clearTimeout(timer)
      resolve(refused)
    }
    req.on('response', (response) => {
      response.resume()
      settle(false)
    })
    req.on('error', (error) => {
      settle(codeOf(error) === 'ECONNREFUSED')
    })
    req.end()
  })
}

export async function copyCredentials(session: RemoteSession, harnessHomeDir: string): Promise<boolean> {
  const credentials = readEnvCredentials(join(harnessHomeDir, '.env'))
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

export async function readRemoteWebToken(session: RemoteSession, remotePort: number): Promise<string | undefined> {
  try {
    const result = await session.exec(remoteWebTokenCommand(remotePort))
    const token = result.stdout.trim()
    return token === '' ? undefined : token
  }
  catch {
    return undefined
  }
}

function probeRequest(port: number): ClientRequest {
  return request({ host: '127.0.0.1', port, method: 'HEAD', path: '/', agent: false, headers: { connection: 'close' } })
}

function codeOf(error: unknown): string | undefined {
  return (error as NodeJS.ErrnoException | null)?.code
}
