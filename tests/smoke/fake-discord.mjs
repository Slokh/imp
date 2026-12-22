import http from 'node:http'
import { WebSocketServer } from 'ws'

const port = Number(process.env.PORT ?? 7979)
const mode = process.env.MODE ?? 'all'
const killAfter = Number(process.env.KILL_AFTER_MS ?? 0)
const started = Date.now()
const out = (line) => console.log(JSON.stringify({ t: Date.now() - started, ...line }))

const bot = { id: '900', username: 'imp', global_name: null, discriminator: '0', avatar: null, public_flags: 0, bot: true }
const sam = { id: '101', username: 'sam', global_name: 'Sam', discriminator: '0', avatar: null, public_flags: 0 }
const alex = { id: '102', username: 'alex', global_name: 'Alex', discriminator: '0', avatar: null, public_flags: 0 }
const VIEW = 1n << 10n, SEND = 1n << 11n, HISTORY = 1n << 16n, REACT = 1n << 6n
const everyone = (VIEW | SEND | HISTORY | REACT).toString()

const role = (id, name, permissions) => ({ id, name, permissions, color: 0, hoist: false, managed: false, mentionable: false, position: 0, flags: 0, icon: null, unicode_emoji: null })
const channel = (id, name, overwrites = []) => ({ id, name, type: 0, guild_id: '1', position: 0, permission_overwrites: overwrites, parent_id: null, nsfw: false, topic: null, last_message_id: null, rate_limit_per_user: 0 })
const member = (user, roles = []) => ({ user, roles, nick: null, joined_at: '2026-01-01T00:00:00.000000+00:00', deaf: false, mute: false, flags: 0, pending: false, avatar: null, premium_since: null, communication_disabled_until: null })

const guild = {
  id: '1', name: 'Test Server', owner_id: '999', icon: null, splash: null, discovery_splash: null, afk_channel_id: null, afk_timeout: 300,
  verification_level: 0, default_message_notifications: 0, explicit_content_filter: 0, mfa_level: 0, nsfw_level: 0, premium_tier: 0,
  preferred_locale: 'en-US', system_channel_flags: 0, features: [], emojis: [], stickers: [], application_id: null, system_channel_id: null,
  rules_channel_id: null, vanity_url_code: null, description: null, banner: null, public_updates_channel_id: null, joined_at: '2026-01-01T00:00:00.000000+00:00',
  large: false, unavailable: false, member_count: 3, voice_states: [], presences: [], stage_instances: [], guild_scheduled_events: [], premium_progress_bar_enabled: false,
  roles: [role('1', '@everyone', everyone), role('5', 'mods', '0')],
  channels: [
    channel('10', 'general'),
    channel('12', 'random'),
    channel('11', 'mods', [{ id: '1', type: 0, allow: '0', deny: VIEW.toString() }, { id: '5', type: 0, allow: VIEW.toString(), deny: '0' }]),
  ],
  threads: [],
  members: [member(bot), member(sam, ['5']), member(alex)],
}

const byId = new Map()
let snowflake = 5000n
const nextId = () => (snowflake++).toString()
let clock = Date.parse('2026-12-01T12:00:00Z')
const message = (id, channel_id, author, content, extra = {}) => remember({
  id, channel_id, guild_id: '1', author, content, timestamp: new Date((clock += 60_000)).toISOString().replace('Z', '000+00:00'), edited_timestamp: null, tts: false,
  mention_everyone: false, mentions: content.includes('<@900>') ? [bot] : [], mention_roles: [], attachments: [], embeds: [], pinned: false, type: 0, flags: 0,
  components: [], member: { roles: [], nick: null, joined_at: '2026-01-01T00:00:00.000000+00:00', deaf: false, mute: false, flags: 0 }, ...extra,
})

function remember(value) {
  byId.set(value.id, value)
  return value
}

const sent = []
const deleted = []
const answers = []
const server = http.createServer((request, response) => {
  let body = ''
  request.on('data', (chunk) => (body += chunk))
  request.on('end', () => {
    const url = request.url ?? ''
    if (request.method === 'GET' && url === '/files/notes.txt') {
      response.writeHead(200, { 'content-type': 'text/plain' })
      return response.end('Budget for the offsite is 1200 dollars. Venue: the old mill.\n')
    }
    if (request.method === 'GET' && url.startsWith('/files/')) {
      response.writeHead(200, { 'content-type': 'text/plain' })
      return response.end('name,score\nsam,3\nalex,5\n')
    }
    if (request.method === 'GET' && url.includes('/threads/active')) return json(response, { threads: [], members: [] })
    const single = url.match(/^\/channels\/\d+\/messages\/(\d+)$/)
    if (request.method === 'GET' && single) {
      out({ rest: 'fetch_message', id: single[1] })
      return byId.has(single[1]) ? json(response, byId.get(single[1])) : (response.writeHead(404), response.end('{}'))
    }
    if (request.method === 'GET' && url.includes('/threads/archived')) return json(response, { threads: [], members: [], has_more: false })
    if (request.method === 'GET' && url.includes('/messages')) return json(response, [])
    if (request.method === 'POST' && url.endsWith('/typing')) return empty(response)
    if (request.method === 'POST' && url === '/v1/messages') return claude(response, JSON.parse(body))
    if (request.method === 'DELETE' && single) {
      deleted.push(single[1])
      byId.delete(single[1])
      dispatchAll?.('MESSAGE_DELETE', { id: single[1], channel_id: url.split('/')[2], guild_id: '1' })
      return empty(response)
    }
    if (request.method === 'POST' && url.endsWith('/callback')) {
      answers.push(JSON.parse(body))
      return empty(response)
    }
    if (request.method === 'PUT' && url.includes('/reactions/')) {
      out({ rest: 'react', url: decodeURIComponent(url) })
      return empty(response)
    }
    if (request.method === 'POST' && url.endsWith('/messages')) {
      const multipart = (request.headers['content-type'] ?? '').startsWith('multipart')
      const payload = multipart ? JSON.parse(body.split('\r\n\r\n')[1].split('\r\n--')[0]) : JSON.parse(body)
      const files = multipart ? [...body.matchAll(/filename="([^"]+)"/g)].map((match) => match[1]) : []
      const fileText = multipart ? body.split('\r\n\r\n').slice(2).map((part) => part.split('\r\n--')[0]).join(' | ') : ''
      if (payload.components && JSON.stringify(payload.components).includes(REFUSED)) return (response.writeHead(400), response.end('{"message":"Invalid Form Body"}'))
      out({ rest: 'send', channel: url.split('/')[2], reply_to: payload.message_reference?.message_id, content: payload.content, components: payload.components, poll: payload.poll?.question?.text, mentions: payload.allowed_mentions, files, fileText: fileText.slice(0, 200) })
      sent.push(payload)
      const id = nextId()
      payload.id = id
      // Discord echoes the bot's own messages through the gateway, so imp archives its replies.
      const reference = payload.message_reference?.message_id
      const own = message(id, url.split('/')[2], bot, payload.content ?? '', { flags: payload.flags ?? 0, components: payload.components ?? [], ...(reference ? { message_reference: { message_id: reference, channel_id: url.split('/')[2], guild_id: '1' }, type: 19 } : {}) })
      dispatchAll?.('MESSAGE_CREATE', own)
      return json(response, { id })
    }
    out({ rest: 'unhandled', method: request.method, url })
    response.writeHead(404)
    response.end('{}')
  })
})
const json = (response, value) => {
  response.writeHead(200, { 'content-type': 'application/json' })
  response.end(JSON.stringify(value))
}
const empty = (response) => {
  response.writeHead(204)
  response.end()
}

const sockets = new Set()
let dispatchAll = null
let seq = 0
const wss = new WebSocketServer({ server })
wss.on('connection', (socket) => {
  sockets.add(socket)
  const send = (op, d, t = null) => socket.send(JSON.stringify({ op, d, s: op === 0 ? ++seq : null, t }))
  const dispatch = (t, d) => send(0, d, t)
  dispatchAll = dispatch
  send(10, { heartbeat_interval: 41250 })
  socket.on('message', (raw) => {
    const frame = JSON.parse(raw.toString())
    if (frame.op === 1) return send(11, null)
    if (frame.op === 8) {
      out({ gateway: 'request_members', guild: frame.d.guild_id })
      return setTimeout(() => dispatch('GUILD_MEMBERS_CHUNK', { guild_id: frame.d.guild_id, members: guild.members, chunk_index: 0, chunk_count: 1, not_found: [] }), 100)
    }
    if (frame.op === 6) {
      out({ gateway: 'resume', seq: frame.d.seq })
      return dispatch('RESUMED', {})
    }
    if (frame.op !== 2) return
    out({ gateway: 'identify', intents: frame.d.intents })
    dispatch('READY', { v: 10, user: { ...bot, verified: true, mfa_enabled: false, flags: 0 }, guilds: [{ id: '1', unavailable: true }], session_id: 'sess', resume_gateway_url: 'ws://127.0.0.1:' + port, application: { id: '900', flags: 0 } })
    dispatch('GUILD_CREATE', guild)
    script(dispatch)
  })
  socket.on('close', () => sockets.delete(socket))
})

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
async function script(dispatch) {
  await wait(500)
  if (mode === 'resume') return
  if (mode === 'menu') return menu(dispatch)
  if (mode === 'hangout') return hangout(dispatch)
  dispatch('MESSAGE_CREATE', message('1001', '10', alex, 'board game night moved to thursday 8pm at my place'))
  dispatch('MESSAGE_CREATE', message('1002', '11', sam, 'mods only: we are banning the spam bot account tomorrow'))
  dispatch('MESSAGE_CREATE', message('1003', '10', sam, 'nice, I will bring snacks'))
  dispatch('MESSAGE_CREATE', message('1004', '10', sam, 'notes from the planning call', {
    attachments: [{ id: '78', filename: 'notes.txt', size: 60, url: 'http://127.0.0.1:' + port + '/files/notes.txt', proxy_url: 'http://127.0.0.1:' + port + '/files/notes.txt', content_type: 'text/plain' }],
  }))
  dispatch('MESSAGE_CREATE', message('1005', '10', alex, 'lunch tomorrow?'))
  dispatch('MESSAGE_CREATE', message('1006', '10', sam, 'yes'))
  await wait(300)
  if (mode === 'crash') {
    dispatch('MESSAGE_CREATE', message('2001', '10', alex, '<@900> when is game night? search for it'))
    return
  }
  dispatch('MESSAGE_CREATE', message('2001', '10', alex, '<@900> when is game night, and is anything planned in the mod channel?'))
  await wait(1500)
  dispatch('MESSAGE_CREATE', message('2002', '10', alex, '<@900> also react to my question with a 🎲'))
  await until(() => sent.some((payload) => payload.message_reference?.message_id === '2001'), 90_000)
  dispatch('MESSAGE_CREATE', message('2003', '10', sam, '<@900> here are the scores, which one has the higher score? make me a csv of it sorted descending and attach it', {
    attachments: [{ id: '77', filename: 'scores.csv', size: 25, url: 'http://127.0.0.1:' + port + '/files/scores.csv', proxy_url: 'http://127.0.0.1:' + port + '/files/scores.csv', content_type: 'text/csv' }],
  }))
  await until(() => sent.some((payload) => payload.message_reference?.message_id === '2003'), 90_000)
  dispatch('MESSAGE_CREATE', message('2004', '10', alex, '<@900> what is the latest stable Rust release and when did it come out? check the web'))
  await until(() => sent.some((payload) => payload.message_reference?.message_id === '2004'), 120_000)
  dispatch('MESSAGE_CREATE', message('2005', '10', alex, '<@900> how many messages has each person posted here? count them'))
  await until(() => sent.some((payload) => payload.message_reference?.message_id === '2005'), 90_000)
  dispatch('MESSAGE_CREATE', message('2006', '10', alex, '<@900> what budget is in the notes file sam posted earlier?'))
  await until(() => sent.some((payload) => payload.message_reference?.message_id === '2006'), 90_000)
  // A reply to imp's answer continues that answer's session, not the channel's.
  const answer = sent.find((payload) => payload.message_reference?.message_id === '2004')
  dispatch('MESSAGE_CREATE', message('2007', '10', alex, 'and the release before that one?', {
    type: 19, message_reference: { message_id: answer.id, channel_id: '10', guild_id: '1' }, referenced_message: byId.get(answer.id),
  }))
  await until(() => sent.some((payload) => payload.message_reference?.message_id === '2007'), 120_000)
  out({ done: true })
  process.exit(0)
}

// MODE=menu: canned model replies, so the run needs no API key. Picks everything in a reply's menu.
const REFUSED = 'Discord refuses this one'
const PLAN = 'Go on the 14th.\n<details><summary>Friday | arrive</summary>\n- Train at 5\n</details>\n<details><summary>Saturday</summary>\n- Hike\n</details>'
function claude(response, request) {
  if (mode === 'hangout') asks.push(request)
  if (!request.stream) return json(response, { content: [{ type: 'text', text: JSON.stringify(notice(request)) }], usage: { input_tokens: 10, output_tokens: 5 } })
  const asked = JSON.stringify(request.messages.filter((entry) => entry.role === 'user').at(-1))
  const reply = mode === 'hangout' ? hangoutReply(asked) : asked.includes('refuse') ? REFUSED : asked.includes('picked \\"Try again') ? 'Second try.' : asked.includes('picked \\"Go into') ? 'Much more detail.' : PLAN
  const usage = { input_tokens: 10, output_tokens: 5, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }
  const events = [
    { type: 'message_start', message: { id: 'msg_1', type: 'message', role: 'assistant', model: request.model, content: [], stop_reason: null, stop_sequence: null, usage } },
    { type: 'content_block_start', index: 0, content_block: { type: 'text', text: '' } },
    { type: 'content_block_delta', index: 0, delta: { type: 'text_delta', text: reply } },
    { type: 'content_block_stop', index: 0 },
    { type: 'message_delta', delta: { stop_reason: 'end_turn', stop_sequence: null }, usage },
    { type: 'message_stop' },
  ]
  response.writeHead(200, { 'content-type': 'text/event-stream' })
  // Slow enough that a second click lands while the turn runs.
  const text = events.map((event) => 'event: ' + event.type + '\ndata: ' + JSON.stringify(event) + '\n\n').join('')
  setTimeout(() => response.end(text), 1000)
}

async function menu(dispatch) {
  const check = (what, held) => {
    out({ check: what, held })
    if (!held) process.exit(1)
  }
  const reply = async (count) => {
    await until(() => sent.length === count, 20_000)
    return sent.at(-1)
  }
  const items = (payload) => payload.components.at(-1).components[0].groups.flatMap((group) => group.components)
  let picks = 0
  const pick = async (user, payload, label) => {
    const before = answers.length
    const custom_id = items(payload).find((item) => item.label === label).custom_id
    dispatch('INTERACTION_CREATE', {
      id: String(8000 + picks++), application_id: '900', type: 3, token: 'token', version: 1, guild_id: '1', channel_id: '10', channel: { id: '10', type: 0 }, member: { ...member(user), permissions: '0' },
      message: byId.get(payload.id), data: { component_type: 26, custom_id, id: 1 }, locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
    })
    await until(() => answers.length > before, 5_000)
    return answers.at(-1)
  }

  dispatch('MESSAGE_CREATE', message('3001', '10', alex, '<@900> plan our trip'))
  const plan = await reply(1)
  check('sections and a menu', plan.flags === 32772 && plan.components.map((part) => part.type).join() === '10,24,1' && plan.components[1].items.length === 2)
  check('only the asker tries again', (await pick(sam, plan, 'Try again')).data?.flags === 64)
  check('only the asker deletes', (await pick(sam, plan, 'Delete reply')).data?.flags === 64 && deleted.length === 0)
  const reminder = await pick(sam, plan, 'Remind me tomorrow')
  check('anyone is reminded', /^I'll bring this up here <t:\d+:F>\.$/.test(reminder.data?.content))
  check('a second reminder is the first', (await pick(sam, plan, 'Remind me tomorrow')).data.content === reminder.data.content)
  check('more detail is taken', (await pick(alex, plan, 'Go into more detail')).type === 6)
  const more = await reply(2)
  check('more detail follows up', more.components[0].content === 'Much more detail.' && more.message_reference.message_id === '3001' && deleted.length === 0)
  check('a try again is taken', (await pick(alex, plan, 'Try again')).type === 6)
  check('a second click does nothing', (await pick(alex, plan, 'Try again')).data?.flags === 64)
  const again = await reply(3)
  await until(() => deleted.length === 1, 5_000)
  check('a try again replaces the reply', again.components[0].content === 'Second try.' && deleted[0] === plan.id)
  await pick(alex, more, 'Delete reply')
  await until(() => deleted.length === 2, 5_000)
  check('delete removes the reply', deleted[1] === more.id)
  dispatch('MESSAGE_CREATE', message('3002', '10', alex, '<@900> refuse'))
  const plain = await reply(4)
  check('refused components go out plain', plain.content === REFUSED && !plain.components)
  out({ done: true })
  process.exit(0)
}

// MODE=hangout: canned replies too. imp joins a conversation nobody asked it into, answers without an @, and leaves.
const asks = []
const LINE = 'The old mill floods in spring.'
const hangoutReply = (asked) => !asked.includes('<joining') ? 'Since 1987, I think.' : asked.includes('here=') ? 'Yes way.' : asked.includes('quiet topic') ? 'pass' : LINE
const last = (text, tag) => [...text.matchAll(new RegExp('<' + tag + ' [^>]*message_id="(\\d+)"', 'g'))].at(-1)?.[1]
function notice(request) {
  const chat = request.messages[0].content
  if (!request.system.includes('marked new')) return { bad_time: chat.includes('funeral'), join: true, message_id: last(chat, 'chat'), why: 'knows the place', emoji: null }
  const heard = chat.split('<new ').slice(1).join()
  return { to_you: /no way|stop/.test(heard), reply: heard.includes('no way'), message_id: last(chat, 'new') }
}

async function hangout(dispatch) {
  const check = (what, held) => {
    out({ check: what, held })
    if (!held) process.exit(1)
  }
  let id = 6000
  const say = (channel, author, content, extra = {}) => {
    const said = message(String(id++), channel, author, content, { timestamp: new Date().toISOString().replace('Z', '000+00:00'), ...extra })
    dispatch('MESSAGE_CREATE', said)
    return said
  }
  const talk = async (channel, lines) => {
    let said
    for (const [index, line] of lines.entries()) {
      said = say(channel, index % 2 ? sam : alex, line)
      await wait(20)
    }
    return said
  }
  const checks = () => asks.filter((ask) => !ask.stream).length
  const turns = () => asks.length - checks()
  snowflake = 6500n

  const venue = await talk('10', ['venue ideas?', 'the old mill', 'is it nice', 'looks nice', 'book it'])
  await until(() => sent.length === 1, 20_000)
  check('joins with one line', sent[0].content === LINE && !sent[0].components && sent[0].message_reference.message_id === venue.id)
  check('pings no one', sent[0].allowed_mentions.replied_user === false)
  check('one check, one turn', checks() === 1 && turns() === 1)

  id = 7000
  snowflake = 7500n
  const doubt = say('10', alex, 'lol no way')
  await until(() => sent.length === 2, 20_000)
  check('answers without an @', sent[1].content === 'Yes way.' && sent[1].message_reference.message_id === doubt.id && checks() === 2)
  check('remembers its line', JSON.stringify(asks.at(-1).messages).includes(LINE))

  id = 8000
  snowflake = 8500n
  say('10', sam, 'since when', { type: 19, message_reference: { message_id: sent[1].id, channel_id: '10', guild_id: '1' }, referenced_message: byId.get(sent[1].id) })
  await until(() => sent.length === 3, 20_000)
  check('a reply to it goes on in the same session', JSON.stringify(asks.at(-1).messages).includes('Yes way.') && checks() === 2)

  id = 9000
  say('10', alex, 'ok stop')
  await until(() => checks() === 3, 20_000)
  await wait(1_000)
  await talk('10', ['anyway', 'so the mill', 'yes', 'booked', 'great'])
  await wait(6_000)
  check('leaves when told to', checks() === 3 && sent.length === 3)

  await talk('12', ['a quiet topic', 'yes', 'hm', 'right', 'ok'])
  await until(() => turns() === 4, 20_000)
  await wait(1_000)
  await talk('12', ['more', 'of it', 'still'])
  await wait(6_000)
  check('may stay quiet, once per conversation', sent.length === 3 && checks() === 4 && turns() === 4)

  await talk('11', ['the funeral is friday', 'so sorry', 'thanks', 'we are here', 'thank you'])
  await until(() => checks() === 5, 20_000)
  await wait(3_000)
  check('stays out of a bad time', sent.length === 3 && turns() === 4)
  out({ done: true })
  process.exit(0)
}

async function until(check, ms) {
  const end = Date.now() + ms
  while (!check() && Date.now() < end) await wait(200)
  if (!check()) {
    out({ timeout: true })
    process.exit(1)
  }
}

server.listen(port, '127.0.0.1', () => out({ listening: port }))
if (killAfter) setTimeout(() => process.exit(0), killAfter)
