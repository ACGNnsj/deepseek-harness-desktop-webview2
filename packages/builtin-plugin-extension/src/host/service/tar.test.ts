import { Buffer } from 'node:buffer'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { gzipSync } from 'node:zlib'
import { afterEach, describe, expect, it } from 'vitest'
import { tar } from './tar'

const dirs: string[] = []

function makeTempDir(): string {
  const dir = mkdtempSync(join(tmpdir(), 'dsh-tar-test-'))
  dirs.push(dir)
  return dir
}

function makeTarHeader(name: string, sizeField: string, type = '0'): Buffer {
  const block = Buffer.alloc(512, 0)
  block.write(name, 0, 'utf8')
  block.write('0000644\0', 100, 'utf8')
  block.write('0000000\0', 108, 'utf8')
  block.write('0000000\0', 116, 'utf8')
  block.write(sizeField, 124, 'utf8')
  block.write('00000000000\0', 136, 'utf8')
  block.fill(32, 148, 156)
  block.write(type, 156, 'utf8')
  block.write('ustar\0', 257, 'utf8')
  let sum = 0
  for (let i = 0; i < 512; i++)
    sum += block[i]
  block.write(`${sum.toString(8).padStart(6, '0')}\0 `, 148, 'utf8')
  return block
}

afterEach(() => {
  while (dirs.length > 0)
    rmSync(dirs.pop()!, { recursive: true, force: true })
})

describe('tar.save octal hardening', () => {
  it('extracts a valid archive entry', () => {
    const payload = Buffer.from('hello world', 'utf8')
    const header = makeTarHeader('hello.txt', `${payload.length.toString(8).padStart(11, '0')}\0`)
    const dataBlock = Buffer.alloc(512, 0)
    payload.copy(dataBlock)
    const archive = gzipSync(Buffer.concat([header, dataBlock, Buffer.alloc(1024, 0)]))

    const dir = makeTempDir()
    expect(tar.save(archive, dir)).toBe(1)
    expect(readFileSync(join(dir, 'hello.txt'), 'utf8')).toBe('hello world')
  })

  it('rejects negative octal sizes instead of hanging in an infinite loop', () => {
    const header = makeTarHeader('evil.txt', '-0000001000\0')
    const archive = gzipSync(Buffer.concat([header, Buffer.alloc(1024, 0)]))
    const dir = makeTempDir()
    expect(() => tar.save(archive, dir)).toThrow('invalid tar entry size')
  })

  it('rejects non-octal sizes instead of bypassing size limits with NaN', () => {
    const header = makeTarHeader('nan.txt', 'xyz12345678\0')
    const archive = gzipSync(Buffer.concat([header, Buffer.alloc(1024, 0)]))
    const dir = makeTempDir()
    expect(() => tar.save(archive, dir)).toThrow('invalid tar entry size')
  })
})
