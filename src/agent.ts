import * as fs from 'node:fs'
import * as path from 'node:path'

import type { Client, GuildBasedChannel, GuildTextBasedChannel, Message } from 'discord.js'
import { AgentRuntime, Contracts } from 'nanocode-ts'
import { Bash, SqlFileSystem } from 'nanocode-ts/bash'

import * as Config from './config.ts'
import type { Db } from './db.ts'
import * as Discord from './discord.ts'
import * as Tools from './tools.ts'

export type Options = {
  client: Client<true>
  config: Config.Config
  db: Db
  log: (line: Record<string, unknown>) => void
  sql: Contracts.SqlHost
  wasm: WebAssembly.Module
}

type Channel = GuildTextBasedChannel & GuildBasedChannel

type Session = {
  bash: Bash.Bash
  channel: Channel
  current: { requestId: string; turn: Tools.Turn } | undefined
  draining: Promise<void> | undefined
  idle: NodeJS.Timeout | undefined
  runtime: AgentRuntime.AgentRuntime
  seenAt: number
  sessionId: string
  turns: Map<string, Tools.Turn>
}

const imageTypes = new Set(['image/gif', 'image/jpeg', 'image/png', 'image/webp'])
const imageBytes = 5 * 1024 * 1024
const attachmentBytes = 25 * 1024 * 1024
const terminal = new Set(['cancelled', 'completed', 'failed'])

export function create(options: Options) {
  const sessions = new Map<string, Promise<Session>>()
  const overlay = path.join(options.config.dataDir, 'AGENTS.md')
  const base = fs.readFileSync(new URL('./instructions.md', import.meta.url), 'utf8')

  const scope = (channelId: string) => 'channel-' + channelId

  const instructions = (channel: Channel) => {
    const server = fs.existsSync(overlay) ? '\n# This server\n\n' + fs.readFileSync(overlay, 'utf8') : ''
    return (base + server)
      .replaceAll('{{bot}}', options.client.user.displayName)
      .replaceAll('{{server}}', channel.guild.name)
  }

  const open = async (session: Pick<Session, 'bash' | 'channel' | 'sessionId'> & { current?: Session['current'] }) => {
    const runtime = await AgentRuntime.instantiate(options.wasm, options.sql, {
      published: (events) => observe(session.channel.id, events),
    })
    await runtime.open(
      {
        code_mode: true,
        endpoint: Config.endpoint(options.config),
        instructions: instructions(session.channel),
        model: options.config.model,
        provider: options.config.provider,
        scope: scope(session.channel.id),
        session_id: session.sessionId,
        subagents: false,
        subscription: false,
        thinking: options.config.thinking,
        tools: Tools.definitions,
        web_search: true,
        workspace: '/',
        workspace_tools: 'all',
      },
      {
        dispatch: (request, signal) => {
          const headers = new Headers(request.headers)
          Config.authorize(options.config, headers)
          return fetch(request.endpoint, {
            body: request.body as BodyInit,
            duplex: 'half',
            headers,
            method: request.method,
            signal,
          } as RequestInit)
        },
        tools: {
          call: async (name, input) => {
            const current = (await sessions.get(session.channel.id))?.current
            if (!current) throw new Error('No turn is running in this channel')
            return Tools.call(
              { db: options.db, fs: session.bash.fs, turn: current.turn },
              name,
              (input ?? {}) as Record<string, unknown>,
            )
          },
        },
        workspace: session.bash.workspace(),
      },
    )
    return runtime
  }

  const observe = (channelId: string, events: readonly Contracts.LoggedEvent[]) => {
    for (const entry of events) {
      const event = entry.event as { event?: { type?: string; payload?: Record<string, unknown> } }
      const inner = event.event
      if (inner?.type === 'run.completed' || inner?.type === 'run.failed')
        options.log({
          channel: channelId,
          cost_usd: inner.payload?.cost_usd,
          duration_ms: inner.payload?.duration_ms,
          event: inner.type,
          ...(inner.type === 'run.failed' ? { payload: inner.payload } : {}),
          request: entry.request_id,
        })
    }
  }

  const session = (channel: Channel): Promise<Session> => {
    let found = sessions.get(channel.id)
    if (found) return found

    found = (async () => {
      const stored = options.db.session(channel.id)
      const sessionId = stored?.sessionId ?? Contracts.sessionUuid()
      const seenAt = stored?.seenAt ?? 0
      if (!stored) options.db.saveSession(channel.id, sessionId, seenAt)

      const bash = await Bash.create({ fs: SqlFileSystem.create(options.sql, { scope: 'workspace-' + channel.id }) })
      const runtime = await open({ bash, channel, sessionId })
      return { bash, channel, current: undefined, draining: undefined, idle: undefined, runtime, seenAt, sessionId, turns: new Map() }
    })()
    sessions.set(channel.id, found)
    found.catch(() => sessions.delete(channel.id))
    return found
  }

  const prompt = async (one: Session, message: Message) => {
    const me = options.client.user.id
    const chat = options.db
      .recent({ after: one.seenAt, before: message.createdTimestamp, channelId: one.channel.id, limit: options.config.contextMessages })
      .filter((entry) => entry.authorId !== me)

    const replied = message.reference?.messageId
    if (replied && !chat.some((entry) => entry.id === replied)) {
      const parent = options.db.message(replied)
      if (parent && parent.authorId !== me) chat.unshift(parent)
    }

    const saved = await saveAttachments(one, message)
    const lines = ['<now>' + new Date().toISOString() + '</now>', ...chat.map((entry) => Discord.render(entry, 'chat'))]
    lines.push(Discord.render(Discord.stored(message), 'message'))
    if (saved.length) lines.push('Attachments saved in the workspace: ' + saved.join(', '))

    one.seenAt = message.createdTimestamp
    options.db.saveSession(one.channel.id, one.sessionId, one.seenAt)
    return lines.join('\n')
  }

  const saveAttachments = async (one: Session, message: Message) => {
    const saved: string[] = []
    for (const attachment of message.attachments.values()) {
      if (attachment.size > attachmentBytes) continue
      const response = await fetch(attachment.url)
      if (!response.ok) continue
      const file = '/attachments/' + message.id + '/' + attachment.name.replaceAll('/', '_')
      await one.bash.fs.mkdir('/attachments/' + message.id)
      await one.bash.fs.write(file, new Uint8Array(await response.arrayBuffer()))
      saved.push(file)
    }
    return saved
  }

  const images = async (message: Message) => {
    const found: string[] = []
    for (const attachment of message.attachments.values()) {
      if (!attachment.contentType || !imageTypes.has(attachment.contentType) || attachment.size > imageBytes) continue
      const response = await fetch(attachment.url)
      if (!response.ok) continue
      found.push('data:' + attachment.contentType + ';base64,' + Buffer.from(await response.arrayBuffer()).toString('base64'))
    }
    return found
  }

  const drain = (one: Session) => {
    one.draining ??= (async () => {
      clearTimeout(one.idle)
      try {
        for (;;) {
          const next = (await one.runtime.pending(scope(one.channel.id)))[0]
          if (!next) break
          await run(one, next.report.request_id)
        }
      } catch (error) {
        options.log({ event: 'drain.failed', channel: one.channel.id, error: String(error) })
      } finally {
        one.draining = undefined
        one.idle = setTimeout(() => void release(one), options.config.idleMs)
      }
    })()
    return one.draining
  }

  const run = async (one: Session, requestId: string) => {
    const turn = one.turns.get(requestId) ?? (await recover(one, requestId))
    one.current = { requestId, turn }
    const typing = setInterval(() => void one.channel.sendTyping().catch(() => undefined), 8_000)
    void one.channel.sendTyping().catch(() => undefined)

    try {
      for (;;) {
        const driven = await one.runtime.drive(requestId)
        if (driven.retry) {
          one.runtime = await open(one)
          continue
        }

        const view = await one.runtime.turn(scope(one.channel.id), requestId)
        if (view && terminal.has(view.report.status)) {
          await deliver(turn, view.report)
          return
        }

        if (driven.waiting || driven.busy)
          await Promise.race([one.runtime.changed(), new Promise((resolve) => setTimeout(resolve, 500))])
      }
    } catch (error) {
      options.log({ event: 'turn.error', channel: one.channel.id, request: requestId, error: String(error) })
      await one.runtime.cancel(scope(one.channel.id), requestId, { reason: 'host error' }).catch(() => undefined)
      await deliver(turn, { request_id: requestId, status: 'failed' }).catch(() => undefined)
    } finally {
      clearInterval(typing)
      one.current = undefined
      one.turns.delete(requestId)
    }
  }

  const recover = async (one: Session, requestId: string): Promise<Tools.Turn> => {
    const request = await one.channel.messages.fetch(requestId)
    return { channel: one.channel, files: [], guild: one.channel.guild, request }
  }

  const deliver = async (turn: Tools.Turn, report: Contracts.TurnReport) => {
    if (options.db.turnStatus(turn.request.id) === 'delivered') return

    const ok = report.ok as { message?: unknown } | undefined
    const text = report.status === 'completed' ? String(ok?.message ?? '') : 'Something went wrong on my side, so I could not finish that. Try again in a moment.'
    if (report.status !== 'completed') options.log({ event: 'turn.' + report.status, request: turn.request.id, report })

    const parts = Discord.split(text)
    const mentions = { parse: [], repliedUser: true } as const
    if (parts.length || turn.files.length) {
      await turn.request.reply({ allowedMentions: mentions, content: parts[0] ?? '', files: turn.files })
      for (const part of parts.slice(1)) await turn.channel.send({ allowedMentions: mentions, content: part })
    }
    options.db.saveTurn(turn.request.id, turn.channel.id, 'delivered')
  }

  const release = async (one: Session) => {
    if (one.draining || one.current) return
    sessions.delete(one.channel.id)
    await one.runtime.dispose()
  }

  return {
    async handle(message: Message) {
      const channel = message.channel as Channel
      const one = await session(channel)
      const text = await prompt(one, message)

      if (one.current && (await one.runtime.steer(message.id, text))) {
        options.db.saveTurn(message.id, channel.id, 'steered')
        await message.react('👀').catch(() => undefined)
        return
      }

      options.db.saveTurn(message.id, channel.id, 'pending')
      one.turns.set(message.id, { channel, files: [], guild: channel.guild, request: message })
      const submitted = await one.runtime.submit(scope(channel.id), {
        images: await images(message),
        metadata: { channel_id: channel.id },
        prompt: text,
        request_id: message.id,
      })
      if (submitted.submitted === 'too_large') {
        options.db.saveTurn(message.id, channel.id, 'delivered')
        await message.reply('That message and its attachments are too large for me to read.')
        return
      }
      void drain(one)
    },

    async resume() {
      const channels = new Set(options.db.pendingTurns().map((turn) => turn.channelId))
      for (const channelId of channels) {
        const channel = await options.client.channels.fetch(channelId).catch(() => null)
        if (!channel || !channel.isTextBased() || channel.isDMBased()) continue

        const one = await session(channel as Channel)
        for (const turn of options.db.pendingTurns().filter((entry) => entry.channelId === channelId)) {
          const view = await one.runtime.turn(scope(channelId), turn.requestId)
          if (!view) options.db.saveTurn(turn.requestId, channelId, 'delivered')
          else if (terminal.has(view.report.status))
            await deliver(await recover(one, turn.requestId), view.report).catch((error) =>
              options.log({ event: 'resume.failed', request: turn.requestId, error: String(error) }),
            )
        }
        void drain(one)
      }
    },
  }
}
