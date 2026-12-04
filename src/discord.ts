import {
  ChannelType,
  PermissionFlagsBits,
  type Guild,
  type GuildBasedChannel,
  type GuildMember,
  type Message,
} from 'discord.js'

import type { StoredMessage } from './db.ts'

export const replyLimit = 2000

const readable = PermissionFlagsBits.ViewChannel | PermissionFlagsBits.ReadMessageHistory

export function stored(message: Message): StoredMessage {
  return {
    attachments: [...message.attachments.values()].map((attachment) => ({
      name: attachment.name,
      size: attachment.size,
      type: attachment.contentType,
      url: attachment.url,
    })),
    authorId: message.author.id,
    authorName: message.member?.displayName ?? message.author.displayName,
    bot: message.author.bot,
    channelId: message.channelId,
    content: message.cleanContent,
    createdAt: message.createdTimestamp,
    guildId: message.guildId,
    id: message.id,
    replyTo: message.reference?.messageId ?? null,
  }
}

export function viewers(channel: GuildBasedChannel): GuildMember[] {
  if (channel.type === ChannelType.PrivateThread)
    return [...channel.guild.members.cache.values()].filter(
      (member) => channel.members.cache.has(member.id) && canRead(channel, member),
    )
  return [...channel.guild.members.cache.values()].filter((member) => canRead(channel, member))
}

export function canRead(channel: GuildBasedChannel, member: GuildMember): boolean {
  return channel.permissionsFor(member)?.has(readable) ?? false
}

export function searchable(guild: Guild, from: GuildBasedChannel): string[] {
  const audience = viewers(from)
  const ids = [from.id]

  for (const channel of guild.channels.cache.values()) {
    if (channel.id === from.id || !channel.isTextBased()) continue
    if (channel.type === ChannelType.PrivateThread) continue
    if (audience.every((member) => canRead(channel, member))) ids.push(channel.id)
  }

  return ids
}

export function split(text: string, limit: number = replyLimit): string[] {
  const parts: string[] = []
  let rest = text.trim()

  while (rest.length > limit) {
    const window = rest.slice(0, limit)
    const cut = [window.lastIndexOf('\n\n'), window.lastIndexOf('\n'), window.lastIndexOf(' ')].find(
      (index) => index > limit / 2,
    )
    const end = cut ?? limit
    parts.push(rest.slice(0, end).trimEnd())
    rest = rest.slice(end).trimStart()
  }

  if (rest) parts.push(rest)
  return parts
}

export function render(message: StoredMessage, tag: 'chat' | 'message', extra: Record<string, string> = {}): string {
  const attributes = {
    from: message.authorName,
    user_id: message.authorId,
    message_id: message.id,
    at: new Date(message.createdAt).toISOString(),
    ...(message.replyTo ? { reply_to: message.replyTo } : {}),
    ...(message.bot ? { bot: 'true' } : {}),
    ...extra,
  }
  const head = Object.entries(attributes)
    .map(([key, value]) => key + '="' + escape(value) + '"')
    .join(' ')
  const files = message.attachments.map(
    (file) => '[attachment: ' + file.name + (file.type ? ', ' + file.type : '') + ', ' + file.size + ' bytes]',
  )
  return '<' + tag + ' ' + head + '>' + [escape(message.content), ...files].filter(Boolean).join('\n') + '</' + tag + '>'
}

function escape(value: string): string {
  return value.replaceAll('&', '&amp;').replaceAll('"', '&quot;').replaceAll('<', '&lt;')
}
