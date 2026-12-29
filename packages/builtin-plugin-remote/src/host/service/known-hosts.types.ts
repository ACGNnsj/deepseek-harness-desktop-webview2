export interface HostKeyRecord {
  machineId: string
  fingerprint: string
  firstSeenAt?: number
}

export type HostKeyVerdict = 'accepted' | 'unknown' | 'mismatch'
