import { defineService } from 'dsh-tauri'
import { createMachine } from './machine/factory'

export const machine = defineService(createMachine())
