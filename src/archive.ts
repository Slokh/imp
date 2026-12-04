import { type Client, type Guild, type GuildTextBasedChannel } from 'discord.js'

import type { Db } from './db.ts'
import * as Discord from './discord.ts'

export type Options = { db: Db; full: boolean; log: (line: Record<string, unknown>) => void }

const page = 100

export async function crawl(client: Client, options: Options): Promise<number> {
  let total = 0
  for (const guild of client.guilds.cache.values())
    for (const channel of await channels(guild)) total += await crawlChannel(channel, options)
  return total
}

async function channels(guild: Guild): Promise<GuildTextBasedChannel[]> {
  const me = guild.members.me
  const found: GuildTextBasedChannel[] = []

  for (const channel of guild.channels.cache.values())
    if (channel.isTextBased() && !channel.isThread() && me && Discord.canRead(channel, me)) found.push(channel)

  const active = await guild.channels.fetchActiveThreads()
  for (const thread of active.threads.values()) if (me && Discord.canRead(thread, me)) found.push(thread)

  return found
}

async function crawlChannel(channel: GuildTextBasedChannel, options: Options): Promise<number> {
  let saved = 0
  let before: string | undefined

  try {
    for (;;) {
      const batch = await channel.messages.fetch({ limit: page, ...(before ? { before } : {}) })
      if (batch.size === 0) break

      let known = false
      for (const message of batch.values()) {
        if (options.db.message(message.id)) known = true
        options.db.saveMessage(Discord.stored(message))
        saved++
      }

      before = batch.last()?.id
      if (known && !options.full) break
      if (known && options.full) before = options.db.oldest(channel.id)?.id ?? before
      if (batch.size < page) break
    }
  } catch (error) {
    options.log({ event: 'crawl.failed', channel: channel.id, error: String(error) })
  }

  if (saved) options.log({ event: 'crawl.channel', channel: channel.id, name: channel.name, saved })
  return saved
}
