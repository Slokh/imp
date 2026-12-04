import * as path from 'node:path'

import type { Contracts } from 'nanocode-ts'

export type Provider = 'claude' | 'codex'

export type Config = {
  apiKey: string
  contextMessages: number
  dataDir: string
  discordToken: string
  idleMs: number
  model: string
  provider: Provider
  thinking: Contracts.Thinking
}

const endpoints: Record<Provider, string> = {
  claude: 'https://api.anthropic.com/v1/messages',
  codex: 'https://api.openai.com/v1/responses',
}

const defaults: Record<Provider, { key: string; model: string }> = {
  claude: { key: 'ANTHROPIC_API_KEY', model: 'claude-haiku-5-5' },
  codex: { key: 'OPENAI_API_KEY', model: 'gpt-6-luna' },
}

const thinkings: readonly Contracts.Thinking[] = ['none', 'low', 'medium', 'high', 'xhigh', 'max']

export function load(env: NodeJS.ProcessEnv = process.env): Config {
  const provider = env.IMP_PROVIDER ?? 'claude'
  if (provider !== 'claude' && provider !== 'codex')
    throw new Error('IMP_PROVIDER must be claude or codex')

  const thinking = env.IMP_THINKING ?? 'low'
  if (!thinkings.includes(thinking as Contracts.Thinking))
    throw new Error('IMP_THINKING must be one of ' + thinkings.join(', '))

  return {
    apiKey: required(env, defaults[provider].key),
    contextMessages: integer(env, 'IMP_CONTEXT_MESSAGES', 40),
    dataDir: path.resolve(env.IMP_DATA_DIR ?? 'data'),
    discordToken: required(env, 'DISCORD_TOKEN'),
    idleMs: integer(env, 'IMP_IDLE_MINUTES', 10) * 60_000,
    model: env.IMP_MODEL ?? defaults[provider].model,
    provider,
    thinking: thinking as Contracts.Thinking,
  }
}

export function endpoint(config: Pick<Config, 'provider'>): string {
  return endpoints[config.provider]
}

export function authorize(config: Pick<Config, 'apiKey' | 'provider'>, headers: Headers): void {
  if (config.provider === 'claude') headers.set('x-api-key', config.apiKey)
  else headers.set('authorization', 'Bearer ' + config.apiKey)
}

function required(env: NodeJS.ProcessEnv, name: string): string {
  const value = env[name]
  if (!value) throw new Error(name + ' is required')
  return value
}

function integer(env: NodeJS.ProcessEnv, name: string, fallback: number): number {
  const raw = env[name]
  if (raw === undefined || raw === '') return fallback
  const value = Number(raw)
  if (!Number.isSafeInteger(value) || value < 0) throw new Error(name + ' must be a non-negative integer')
  return value
}
