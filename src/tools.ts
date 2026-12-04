import { AttachmentBuilder, type Guild, type GuildBasedChannel, type GuildTextBasedChannel, type Message } from 'discord.js'
import type { FileSystem } from 'nanocode-ts/bash'
import type { Contracts } from 'nanocode-ts'

import type { Db } from './db.ts'
import * as Discord from './discord.ts'

export type Turn = {
  channel: GuildTextBasedChannel & GuildBasedChannel
  files: AttachmentBuilder[]
  guild: Guild
  request: Message
  searchable?: string[] | undefined
}

export type Context = { db: Db; fs: FileSystem.FileSystem; turn: Turn }

const resultLimit = 50

export const definitions: Contracts.HostTool[] = [
  {
    name: 'discord_search',
    description:
      'Full-text search over messages in this Discord server, limited to channels everyone in the current channel can read. ' +
      'Returns the best matches with their channel, author, time, message_id and link. Leave query empty to list the latest messages that match the filters.',
    effect: 'none',
    parameters: {
      type: 'object',
      properties: {
        query: { type: 'string', description: 'Words or "quoted phrases"; any word may match, best matches first.' },
        channel: { type: 'string', description: 'Channel name or id to search in.' },
        author: { type: 'string', description: 'Author display name, username or user id.' },
        after: { type: 'string', description: 'ISO date or time; only messages after it.' },
        before: { type: 'string', description: 'ISO date or time; only messages before it.' },
        limit: { type: 'integer', minimum: 1, maximum: resultLimit },
      },
    },
  },
  {
    name: 'discord_read',
    description:
      'Read messages in order from one channel or thread (default: the current one), such as the conversation around a search hit. ' +
      'Give around to center on a message, or before/after for paging.',
    effect: 'none',
    parameters: {
      type: 'object',
      properties: {
        channel: { type: 'string', description: 'Channel name or id.' },
        around: { type: 'string', description: 'A message_id to read around.' },
        before: { type: 'string', description: 'A message_id or ISO time; read messages before it.' },
        after: { type: 'string', description: 'A message_id or ISO time; read messages after it.' },
        limit: { type: 'integer', minimum: 1, maximum: resultLimit },
      },
    },
  },
  {
    name: 'discord_react',
    description: 'Add an emoji reaction to a message in the current channel (default: the message you are answering).',
    effect: 'external',
    parameters: {
      type: 'object',
      properties: {
        emoji: { type: 'string', description: 'A unicode emoji or a custom emoji as name:id.' },
        message_id: { type: 'string' },
      },
      required: ['emoji'],
    },
  },
  {
    name: 'discord_poll',
    description: 'Post a native Discord poll in the current channel.',
    effect: 'external',
    parameters: {
      type: 'object',
      properties: {
        question: { type: 'string', maxLength: 300 },
        answers: { type: 'array', items: { type: 'string', maxLength: 55 }, minItems: 2, maxItems: 10 },
        hours: { type: 'integer', minimum: 1, maximum: 768 },
        multiselect: { type: 'boolean' },
      },
      required: ['question', 'answers'],
    },
  },
  {
    name: 'attach_file',
    description: 'Attach a workspace file (an image, chart, CSV or document you made) to your reply.',
    effect: 'idempotent',
    parameters: {
      type: 'object',
      properties: { path: { type: 'string' }, name: { type: 'string', description: 'File name shown in Discord.' } },
      required: ['path'],
    },
  },
]

export async function call(context: Context, name: string, input: Record<string, unknown>): Promise<unknown> {
  if (name === 'discord_search') return search(context, input)
  if (name === 'discord_read') return read(context, input)
  if (name === 'discord_react') return react(context, input)
  if (name === 'discord_poll') return poll(context, input)
  if (name === 'attach_file') return attach(context, input)
  throw new Error('unknown tool ' + name)
}

function search(context: Context, input: Record<string, unknown>) {
  const allowed = scope(context.turn)
  const channelIds = input.channel ? [channel(context.turn, allowed, String(input.channel)).id] : allowed
  const authorIds = input.author ? authors(context.turn.guild, String(input.author)) : undefined
  if (authorIds?.length === 0) return { error: 'No member matches ' + String(input.author) }

  const results = context.db.search({
    after: time(input.after),
    authorIds,
    before: time(input.before),
    channelIds,
    limit: limit(input.limit, 20),
    query: input.query ? String(input.query) : undefined,
  })

  return { results: results.map((message) => view(context.turn.guild, message, message.snippet)) }
}

function read(context: Context, input: Record<string, unknown>) {
  const allowed = scope(context.turn)
  const target = input.channel ? channel(context.turn, allowed, String(input.channel)) : context.turn.channel
  const count = limit(input.limit, 30)

  if (input.around) {
    const center = context.db.message(String(input.around))
    if (!center || center.channelId !== target.id) return { error: 'No message ' + String(input.around) + ' in that channel' }
    const half = Math.ceil(count / 2)
    const before = context.db.recent({ before: center.createdAt + 1, channelId: target.id, limit: half })
    const after = context.db.recent({ after: center.createdAt, channelId: target.id, limit: count - half })
    const messages = [...before, ...after.filter((message) => message.id !== center.id)]
    return { channel: target.name, messages: messages.map((message) => view(context.turn.guild, message)) }
  }

  const messages = context.db.recent({
    after: point(context, input.after),
    before: point(context, input.before),
    channelId: target.id,
    limit: count,
  })
  return { channel: target.name, messages: messages.map((message) => view(context.turn.guild, message)) }
}

async function react(context: Context, input: Record<string, unknown>) {
  const message = input.message_id
    ? await context.turn.channel.messages.fetch(String(input.message_id))
    : context.turn.request
  await message.react(String(input.emoji))
  return { reacted: true }
}

async function poll(context: Context, input: Record<string, unknown>) {
  const answers = (input.answers as unknown[]).map((answer) => ({ text: String(answer) }))
  const sent = await context.turn.channel.send({
    poll: {
      allowMultiselect: input.multiselect === true,
      answers,
      duration: typeof input.hours === 'number' ? input.hours : 24,
      question: { text: String(input.question) },
    },
  })
  return { message_id: sent.id, url: sent.url }
}

async function attach(context: Context, input: Record<string, unknown>) {
  const path = String(input.path)
  const bytes = await context.fs.read(path)
  const name = input.name ? String(input.name) : (path.split('/').pop() ?? 'file')
  context.turn.files.push(new AttachmentBuilder(Buffer.from(bytes), { name }))
  return { attached: name, bytes: bytes.byteLength }
}

function scope(turn: Turn): string[] {
  turn.searchable ??= Discord.searchable(turn.guild, turn.channel)
  return turn.searchable
}

function channel(turn: Turn, allowed: readonly string[], reference: string): GuildBasedChannel {
  const wanted = reference.replace(/^<#|>$/g, '').replace(/^#/, '').toLowerCase()
  const found = turn.guild.channels.cache.find((one) => one.id === wanted || one.name.toLowerCase() === wanted)
  if (!found || !allowed.includes(found.id)) throw new Error('No readable channel ' + reference + ' from here')
  return found
}

function authors(guild: Guild, reference: string): string[] {
  const wanted = reference.replace(/^<@!?|>$/g, '').replace(/^@/, '').toLowerCase()
  return guild.members.cache
    .filter(
      (member) =>
        member.id === wanted ||
        member.user.username.toLowerCase() === wanted ||
        member.displayName.toLowerCase() === wanted ||
        member.displayName.toLowerCase().includes(wanted),
    )
    .map((member) => member.id)
}

function view(guild: Guild, message: ReturnType<Db['recent']>[number], text: string = message.content) {
  return {
    at: new Date(message.createdAt).toISOString(),
    attachments: message.attachments.map((file) => file.name),
    author: message.authorName,
    author_id: message.authorId,
    channel: guild.channels.cache.get(message.channelId)?.name ?? message.channelId,
    message_id: message.id,
    reply_to: message.replyTo,
    text,
    url: 'https://discord.com/channels/' + guild.id + '/' + message.channelId + '/' + message.id,
  }
}

function point(context: Context, value: unknown): number | undefined {
  if (value === undefined || value === null || value === '') return undefined
  const message = context.db.message(String(value))
  return message ? message.createdAt : time(value)
}

function time(value: unknown): number | undefined {
  if (value === undefined || value === null || value === '') return undefined
  const parsed = Date.parse(String(value))
  if (Number.isNaN(parsed)) throw new Error('Not a date or time: ' + String(value))
  return parsed
}

function limit(value: unknown, fallback: number): number {
  return typeof value === 'number' ? Math.min(Math.max(1, Math.floor(value)), resultLimit) : fallback
}
