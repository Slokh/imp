import * as fs from 'node:fs'
import * as path from 'node:path'

import { Client, Events, GatewayIntentBits, Partials, type Message } from 'discord.js'
import { Sql } from 'nanocode-ts/node'

import * as Agent from './agent.ts'
import * as Archive from './archive.ts'
import * as Config from './config.ts'
import * as Db from './db.ts'
import * as Discord from './discord.ts'

const config = Config.load()
const full = process.argv.includes('--backfill')
const log = (line: Record<string, unknown>) => console.log(JSON.stringify({ at: new Date().toISOString(), ...line }))

fs.mkdirSync(config.dataDir, { recursive: true })
const file = path.join(config.dataDir, 'imp.sqlite')
const db = Db.open(file)
const sql = Sql.open(file)
const wasm = await WebAssembly.compile(fs.readFileSync(new URL(import.meta.resolve('nanocode-ts/nanocode_wasm.wasm'))))

const client = new Client({
  intents: [
    GatewayIntentBits.Guilds,
    GatewayIntentBits.GuildMembers,
    GatewayIntentBits.GuildMessages,
    GatewayIntentBits.MessageContent,
  ],
  partials: [Partials.Message],
})

client.once(Events.ClientReady, async (ready) => {
  log({ event: 'ready', user: ready.user.tag, guilds: ready.guilds.cache.size, model: config.model })
  for (const guild of ready.guilds.cache.values()) await guild.members.fetch()

  if (full) {
    const saved = await Archive.crawl(ready, { db, full: true, log })
    log({ event: 'backfill.done', saved })
    await ready.destroy()
    process.exit(0)
  }

  const agent = Agent.create({ client: ready, config, db, log, sql, wasm })
  const addressed = (message: Message) =>
    !message.author.bot &&
    message.inGuild() &&
    (message.mentions.users.has(ready.user.id) || message.mentions.repliedUser?.id === ready.user.id)

  ready.on(Events.MessageCreate, (message) => {
    if (!message.inGuild()) return
    db.saveMessage(Discord.stored(message))
    if (addressed(message))
      agent.handle(message).catch((error) => log({ event: 'handle.failed', message: message.id, error: String(error) }))
  })

  await agent.resume()
  void Archive.crawl(ready, { db, full: false, log }).then((saved) => log({ event: 'catchup.done', saved }))
})

client.on(Events.MessageUpdate, async (_, next) => {
  const message = next.partial ? await next.fetch().catch(() => null) : next
  if (message?.inGuild()) db.saveMessage(Discord.stored(message))
})

client.on(Events.MessageDelete, (message) => db.deleteMessage(message.id))

const stop = async () => {
  await client.destroy()
  sql.close()
  db.close()
  process.exit(0)
}
process.on('SIGINT', () => void stop())
process.on('SIGTERM', () => void stop())

await client.login(config.discordToken)
