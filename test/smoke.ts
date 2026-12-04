import * as fs from 'node:fs'
import * as os from 'node:os'
import * as path from 'node:path'

import { Sql } from 'nanocode-ts/node'

import * as Agent from '../src/agent.ts'
import * as Config from '../src/config.ts'
import * as Db from '../src/db.ts'

const mode = process.env.MODE ?? 'all'
const dir = process.env.DIR ?? fs.mkdtempSync(path.join(os.tmpdir(), 'imp-live-'))
fs.mkdirSync(dir, { recursive: true })
const file = path.join(dir, 'imp.sqlite')
const db = Db.open(file)
const sql = Sql.open(file)
const wasm = await WebAssembly.compile(fs.readFileSync(new URL(import.meta.resolve('nanocode-ts/nanocode_wasm.wasm'))))
const config = { ...Config.load({ ...process.env, DISCORD_TOKEN: 'x', IMP_DATA_DIR: dir }) }
const sent: string[] = []
const log = (line: Record<string, unknown>) => console.log('LOG', JSON.stringify(line).slice(0, 3000))

const member = (id: string, name: string) => ({ id, displayName: name, user: { username: name } })
const members = new Map([['u1', member('u1', 'sam')], ['u2', member('u2', 'alex')], ['bot', member('bot', 'imp')]])
const collection = <T>(map: Map<string, T>) => Object.assign(map, {
  find: (fn: (v: T) => boolean) => [...map.values()].find(fn),
  filter: (fn: (v: T) => boolean) => ({ map: (g: (v: T) => unknown) => [...map.values()].filter(fn).map(g) }),
})
const guild: any = { id: 'g1', name: 'Test Server', members: { cache: collection(members) }, channels: { cache: collection(new Map()) } }
const channel = (id: string, name: string, readers: string[]): any => ({
  id, name, guild, type: 0, isTextBased: () => true, isThread: () => false, isDMBased: () => false,
  permissionsFor: (m: { id: string }) => ({ has: () => readers.includes(m.id) }),
  sendTyping: async () => {},
  send: async (o: any) => { sent.push(id + ' SEND ' + JSON.stringify(o).slice(0, 400)); return { id: 'p1', url: 'u' } },
  messages: { fetch: async (mid: string) => messages.get(mid) },
})
const general = channel('c1', 'general', ['u1', 'u2', 'bot'])
const secret = channel('c2', 'mods', ['u1', 'bot'])
guild.channels.cache.set('c1', general)
guild.channels.cache.set('c2', secret)

const messages = new Map<string, any>()
let clock = Date.parse('2026-12-01T12:00:00Z')
const message = (id: string, ch: any, author: string, text: string, save = true) => {
  const m: any = {
    id, channelId: ch.id, channel: ch, guildId: 'g1', author: { id: author, bot: author === 'bot', displayName: members.get(author)!.displayName },
    member: members.get(author), cleanContent: text, createdTimestamp: (clock += 60_000), attachments: new Map(), reference: null,
    react: async (e: string) => { sent.push(id + ' REACT ' + e) },
    reply: async (o: any) => { sent.push(id + ' REPLY ' + JSON.stringify({ content: o.content, files: o.files?.length })); return {} },
  }
  messages.set(id, m)
  if (save) db.saveMessage({ attachments: [], authorId: author, authorName: members.get(author)!.displayName, bot: false, channelId: ch.id, content: text, createdAt: m.createdTimestamp, guildId: 'g1', id, replyTo: null })
  return m
}
message('m1', general, 'u2', 'board game night moved to thursday 8pm at my place')
message('m2', secret, 'u1', 'mods only: we are banning the spam bot account tomorrow')
message('m3', general, 'u1', 'nice, I will bring snacks')

const client: any = { user: { id: 'bot', displayName: 'imp' }, channels: { fetch: async (id: string) => guild.channels.cache.get(id) } }
const agent = Agent.create({ client, config, db, log, sql, wasm })

if (mode === 'crash') {
  await agent.handle(message('q1', general, 'u2', '@imp when is game night? search for it'))
  await new Promise((r) => setTimeout(r, Number(process.env.KILL_MS ?? 2500)))
  console.log('CRASHING', db.turnStatus('q1'))
  process.exit(0)
}
if (mode === 'resume') {
  message('q1', general, 'u2', '@imp when is game night? search for it', false)
  await agent.resume()
  for (let i = 0; i < 120 && db.turnStatus('q1') !== 'delivered'; i++) await new Promise((r) => setTimeout(r, 500))
  for (const line of sent) console.log(line)
  console.log('STATUS', db.turnStatus('q1'))
  process.exit(0)
}
const t0 = Date.now()
await agent.handle(message('q1', general, 'u2', '@imp when is game night, and is anything planned in the mod channel?'))
await new Promise((r) => setTimeout(r, 1500))
await agent.handle(message('q2', general, 'u2', '@imp also react to my message with a 🎲'))
for (let i = 0; i < 120 && db.turnStatus('q1') !== 'delivered'; i++) await new Promise((r) => setTimeout(r, 500))
console.log('ELAPSED', Date.now() - t0)
await agent.handle(message('q3', general, 'u1', '@imp make a csv of the messages from sam in this channel and attach it'))
for (let i = 0; i < 120 && db.turnStatus('q3') !== 'delivered'; i++) await new Promise((r) => setTimeout(r, 500))
for (const line of sent) console.log(line)
console.log('STATUS', db.turnStatus('q1'), db.turnStatus('q2'), db.turnStatus('q3'))
process.exit(0)
