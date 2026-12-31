import { defineService } from 'dsh-tauri'
import { createGateway } from './gateway/factory'

export const gateway = defineService(createGateway())
