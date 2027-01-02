import { execFileSync, spawn } from 'node:child_process'
import { readFileSync } from 'node:fs'
import http from 'node:http'
import { isDeepStrictEqual } from 'node:util'
import { WebSocketServer } from 'ws'

const port = Number(process.env.PORT ?? 7979)
const mode = process.env.MODE ?? 'all'
const killAfter = Number(process.env.KILL_AFTER_MS ?? 0)
const started = Date.now()
const out = (line) => console.log(JSON.stringify({ t: Date.now() - started, ...line }))

const bot = { id: '900', username: 'imp', global_name: null, discriminator: '0', avatar: null, public_flags: 0, bot: true }
const sam = { id: '101', username: 'sam', global_name: 'Sam', discriminator: '0', avatar: null, public_flags: 0 }
const owner = { id: '999', username: 'owner', global_name: 'Owner', discriminator: '0', avatar: null, public_flags: 0 }
const alex = { id: '102', username: 'alex', global_name: 'Alex', discriminator: '0', avatar: null, public_flags: 0 }
const VIEW = 1n << 10n, SEND = 1n << 11n, HISTORY = 1n << 16n, REACT = 1n << 6n, EVENTS = 1n << 44n
const everyone = (VIEW | SEND | HISTORY | REACT | EVENTS).toString()

const role = (id, name, permissions) => ({ id, name, permissions, color: 0, hoist: false, managed: false, mentionable: false, position: 0, flags: 0, icon: null, unicode_emoji: null })
const channel = (id, name, overwrites = [], guild_id = '1') => ({ id, name, type: 0, guild_id, position: 0, permission_overwrites: overwrites, parent_id: null, nsfw: false, topic: null, last_message_id: null, rate_limit_per_user: 0 })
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
    channel('11', 'mods', [{ id: '1', type: 0, allow: '0', deny: VIEW.toString() }, { id: '5', type: 0, allow: VIEW.toString(), deny: '0' }, { id: '900', type: 1, allow: VIEW.toString(), deny: '0' }]),
    ...(mode === 'activity' ? [channel('13', 'read-only', [{ id: '102', type: 1, allow: '0', deny: SEND.toString() }])] : []),
  ],
  threads: [],
  members: [member(bot, mode === 'activity' ? ['5'] : []), member(sam, ['5']), member(alex)],
}

// MODE=isolation runs a second server beside the first. Alex is in both; Kim is only here.
const kim = { id: '103', username: 'kim', global_name: 'Kim', discriminator: '0', avatar: null, public_flags: 0 }
const second = {
  ...guild, id: '2', name: 'Other Server', roles: [role('2', '@everyone', everyone)],
  channels: [channel('20', 'general', [], '2'), channel('22', 'random', [], '2')], members: [member(bot), member(alex), member(kim)],
}
const guilds = [guild, ...(mode === 'isolation' ? [second] : [])]
const guildOf = (channel_id) => channel_id === '70' ? undefined : guilds.find((one) => one.channels.some((known) => known.id === channel_id))?.id ?? '1'

const byId = new Map()
let snowflake = 5000n
const nextId = () => (snowflake++).toString()
let clock = Date.parse('2026-12-01T12:00:00Z')
const message = (id, channel_id, author, content, extra = {}) => remember({
  id, channel_id, guild_id: guildOf(channel_id), author, content, timestamp: new Date((clock += 60_000)).toISOString().replace('Z', '000+00:00'), edited_timestamp: null, tts: false,
  mention_everyone: false, mentions: content.includes('<@900>') ? [bot] : [], mention_roles: [], attachments: [], embeds: [], pinned: false, type: 0, flags: 0,
  components: [], member: { roles: [], nick: null, joined_at: '2026-01-01T00:00:00.000000+00:00', deaf: false, mute: false, flags: 0 }, ...extra,
})

function remember(value) {
  byId.set(value.id, value)
  return value
}

const sent = []
const deleted = []
const reacted = []
const answers = []
const edits = []
const opened = []
/// What was said before imp came, newest first, and threads that are over.
const past = []
const archived = []
/// The channels whose messages were read, a page each, and what happens instead of answering one that isn't the newest.
const pages = []
let paging = null
/// What happens once a message is posted, before imp hears that it was.
let posted = null
/// Discord posts a message with a nonce it has just seen only once.
const nonces = new Map()
const deferred = []
// Discord makes the Activity's launch command itself, and refuses an update without it.
const commands = [{ id: '901', name: 'launch', type: 4, handler: 2 }]
let application = {}
const events = new Map()
let fixtureAvatar = null
// The modes that open Activities.
const launches = mode === 'activity' || mode === 'isolation'
let fixtureBlockedMember = false
let fixtureExchanges = 0
let fixtureIdentities = 0
const reports = []
const server = http.createServer((request, response) => {
  let body = ''
  request.on('data', (chunk) => (body += chunk))
  request.on('end', () => {
    const url = request.url ?? ''
    if (url === '/reports') {
      reports.push({ token: request.headers.authorization, text: JSON.parse(body).text })
      // The second one fails, so imp has to tell its maintainer.
      response.writeHead(reports.length === 2 ? 401 : 200)
      return response.end('{}')
    }
    if (launches && request.method === 'POST' && url === '/oauth2/token') {
      fixtureExchanges++
      const form = new URLSearchParams(body)
      const code = form.get('code')
      const web = code?.startsWith('web-')
      const redirect = form.get('redirect_uri')
      const verifier = form.get('code_verifier')
      if (form.get('client_id') !== '900' || form.get('client_secret') !== 'activity-fixture' ||
          form.get('grant_type') !== 'authorization_code' || !code ||
          (web ? redirect !== 'https://open.imp.house/oauth/callback' || verifier !== 'a'.repeat(43) : redirect || verifier)) {
        response.writeHead(400)
        return response.end('{}')
      }
      return json(response, { access_token: 'fixture-' + code.split('-').at(-1) })
    }
    if (launches && url === '/users/@me') {
      fixtureIdentities++
      const id = { 'Bearer fixture-alex': '102', 'Bearer fixture-sam': '101', 'Bearer fixture-kim': '103', 'Bearer fixture-visitor': '777', 'Bearer fixture-owner': '999' }[request.headers.authorization]
      if (id) return json(response, { id, username: 'player', global_name: 'Player', avatar: id === '102' ? fixtureAvatar : null })
      response.writeHead(401)
      return response.end('{}')
    }
    if (request.method === 'GET' && url === '/users/999') return json(response, owner)
    if (launches && url.startsWith('/applications/900/activity-instances/')) {
      const instance = url.split('/').at(-1)
      const location = {
        'i-current': { kind: 'gc', guild_id: '1', channel_id: '10', users: ['101', '102'] },
        'i-other-player': { kind: 'gc', guild_id: '1', channel_id: '10', users: ['101'] },
        'i-wrong-server': { kind: 'gc', guild_id: '2', channel_id: '10', users: ['102'] },
        'i-second': { kind: 'gc', guild_id: '2', channel_id: '20', users: ['102', '103'] },
        'i-readonly': { kind: 'gc', guild_id: '1', channel_id: '13', users: ['102'] },
      }[instance]
      if (!location) return (response.writeHead(404), response.end('{}'))
      return json(response, { application_id: '900', instance_id: instance, location, users: location.users })
    }
    if (mode === 'activity' && /^\/guilds\/1\/members\/(101|102|777)$/.test(url)) {
      const user = url.endsWith('101') ? sam : url.endsWith('102') ? alex : null
      if (user && !fixtureBlockedMember) return json(response, { ...member(user, user.id === '101' ? ['5'] : []), user: { ...user, username: 'player', avatar: user.id === '102' ? fixtureAvatar : null }, nick: 'Toy Player' })
      response.writeHead(404)
      return response.end('{}')
    }
    const asked = mode === 'isolation' && url.match(/^\/guilds\/(\d+)\/members\/(\d+)$/)
    if (asked) {
      const found = guilds.find((one) => one.id === asked[1])?.members.find((one) => one.user.id === asked[2])
      return found ? json(response, found) : (response.writeHead(404), response.end('{}'))
    }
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
    if (request.method === 'GET' && url.includes('/threads/archived')) return json(response, { threads: url.startsWith('/channels/20/') ? archived : [], members: [], has_more: false })
    if (request.method === 'GET' && url.includes('/messages')) {
      const before = new URL(url, 'http://discord').searchParams.get('before')
      pages.push(url.split('/')[2])
      if (before && paging?.()) return
      return json(response, past.filter((one) => one.channel_id === url.split('/')[2] && (!before || BigInt(one.id) < BigInt(before))).slice(0, 100))
    }
    // A direct message goes to channel 70, whoever it is for.
    if (request.method === 'POST' && url === '/users/@me/channels') {
      opened.push(JSON.parse(body).recipient_id)
      return json(response, { id: '70', type: 1 })
    }
    if (request.method === 'POST' && url.endsWith('/typing')) return empty(response)
    if (url === '/openrouter/models') return listing ? json(response, { data: listing }) : json(response, { error: 'down' }, 503)
    if (request.method === 'POST' && url === '/v1/messages') return claude(response, JSON.parse(body))
    if (request.method === 'DELETE' && single) {
      deleted.push(single[1])
      byId.delete(single[1])
      dispatchAll?.('MESSAGE_DELETE', { id: single[1], channel_id: url.split('/')[2], guild_id: guildOf(url.split('/')[2]) })
      return empty(response)
    }
    if (request.method === 'POST' && url.split('?')[0].endsWith('/callback')) {
      const answer = JSON.parse(body)
      answers.push(answer)
      const response_message_id = [4, 5].includes(answer.type) ? nextId() : undefined
      if (answer.type === 5) message(response_message_id, '10', bot, '')
      return json(response, { interaction: { id: '1', type: 2, response_message_id } })
    }
    if (request.method === 'GET' && url === '/applications/900/commands') return json(response, commands)
    if (request.method === 'PUT' && url === '/applications/900/commands') {
      const sent = JSON.parse(body)
      if (!sent.some((command) => command.type === 4)) return json(response, { code: 50240 }, 400)
      commands.splice(0, commands.length, ...sent)
      return json(response, commands)
    }
    if (request.method === 'PATCH' && url === '/applications/@me') {
      application = { ...application, ...JSON.parse(body) }
      return json(response, application)
    }
    if (request.method === 'POST' && url === '/applications/900/emojis') return json(response, { id: nextId(), name: JSON.parse(body).name })
    if (request.method === 'DELETE' && url.startsWith('/applications/900/emojis/')) {
      deleted.push(url.split('/').at(-1))
      return empty(response)
    }
    if (url.startsWith('/webhooks/900/token')) {
      deferred.push({ first: request.method === 'PATCH', ...JSON.parse(body) })
      return json(response, { id: nextId() })
    }
    if (request.method === 'PATCH' && single) {
      const edit = JSON.parse(body)
      edits.push({ content: '', ...edit, id: single[1] })
      return json(response, Object.assign(byId.get(single[1]), edit))
    }
    const event = url.match(/^\/guilds\/1\/scheduled-events(?:\/(\d+))?(\/users)?/)
    if (event) {
      if (event[2]) return json(response, [sam, alex].map((user) => ({ guild_scheduled_event_id: event[1], user })))
      if (request.method === 'POST') {
        const made = { id: nextId(), guild_id: '1', creator_id: '900', status: 1, channel_id: null, ...JSON.parse(body) }
        events.set(made.id, made)
        return json(response, made)
      }
      if (request.method === 'PATCH') Object.assign(events.get(event[1]), JSON.parse(body))
      return json(response, event[1] ? events.get(event[1]) : [...events.values()])
    }    if (request.method === 'PUT' && url.includes('/reactions/')) {
      out({ rest: 'react', url: decodeURIComponent(url) })
      reacted.push(decodeURIComponent(url))
      return empty(response)
    }
    if (request.method === 'POST' && url.endsWith('/messages')) {
      const multipart = (request.headers['content-type'] ?? '').startsWith('multipart')
      const payload = multipart ? JSON.parse(body.split('\r\n\r\n')[1].split('\r\n--')[0]) : JSON.parse(body)
      const files = multipart ? [...body.matchAll(/filename="([^"]+)"/g)].map((match) => match[1]) : []
      const fileText = multipart ? body.split('\r\n\r\n').slice(2).map((part) => part.split('\r\n--')[0]).join(' | ') : ''
      if (payload.components && JSON.stringify(payload.components).includes(REFUSED)) return (response.writeHead(400), response.end('{"message":"Invalid Form Body"}'))
      if (payload.enforce_nonce && nonces.has(payload.nonce)) return json(response, { id: nonces.get(payload.nonce) })
      out({ rest: 'send', channel: url.split('/')[2], reply_to: payload.message_reference?.message_id, content: payload.content, components: payload.components, poll: payload.poll?.question?.text, mentions: payload.allowed_mentions, files, fileText: fileText.slice(0, 200) })
      sent.push(payload)
      payload.channel_id = url.split('/')[2]
      const id = nextId()
      payload.id = id
      if (payload.enforce_nonce) nonces.set(payload.nonce, id)
      // Discord echoes the bot's own messages through the gateway, so imp archives its replies.
      const reference = payload.message_reference?.message_id
      const own = message(id, url.split('/')[2], bot, payload.content ?? '', { flags: payload.flags ?? 0, components: payload.components ?? [], ...(reference ? { message_reference: { message_id: reference, channel_id: url.split('/')[2], guild_id: guildOf(url.split('/')[2]) }, type: 19 } : {}) })
      dispatchAll?.('MESSAGE_CREATE', own)
      // The poll closes within the run, whatever its length.
      if (payload.poll) byId.set(id, { ...own, poll: { ...payload.poll, answers: payload.poll.answers.map((answer, index) => ({ answer_id: index + 1, ...answer })), expiry: new Date(Date.now() + 5_000).toISOString(), results: { is_finalized: true, answer_counts: [{ id: 1, count: 2, me_voted: false }, { id: 2, count: 1, me_voted: false }] } } })
      if (posted?.(payload)) return
      return json(response, { id, poll: byId.get(id).poll })
    }
    out({ rest: 'unhandled', method: request.method, url })
    response.writeHead(404)
    response.end('{}')
  })
})
const json = (response, value, status = 200) => {
  response.writeHead(status, { 'content-type': 'application/json' })
  response.end(JSON.stringify(value))
}
const empty = (response) => {
  response.writeHead(204)
  response.end()
}

const ready = () => ({ v: 10, user: { ...bot, verified: true, mfa_enabled: false, flags: 0 }, guilds: guilds.map(({ id }) => ({ id, unavailable: true })), session_id: 'sess', resume_gateway_url: 'ws://127.0.0.1:' + port, application: { id: '900', flags: 0 } })
const sockets = new Set()
let dispatchAll = null
let scripted = false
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
      return setTimeout(() => dispatch('GUILD_MEMBERS_CHUNK', { guild_id: frame.d.guild_id, members: guilds.find((one) => one.id === frame.d.guild_id).members, chunk_index: 0, chunk_count: 1, not_found: [] }), 100)
    }
    if (frame.op === 6) {
      out({ gateway: 'resume', seq: frame.d.seq })
      return dispatch('RESUMED', {})
    }
    if (frame.op !== 2) return
    out({ gateway: 'identify', intents: frame.d.intents })
    dispatch('READY', ready())
    for (const one of guilds) dispatch('GUILD_CREATE', one)
    // MODE=gate restarts imp, and goes on from there.
    if (!scripted) script(dispatch)
    scripted = true
  })
  socket.on('close', () => sockets.delete(socket))
})

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms))
async function script(dispatch) {
  await wait(500)
  if (mode === 'resume') return
  if (mode === 'buttons') return buttons(dispatch)
  if (mode === 'imprints') return imprints(dispatch)
  if (mode === 'activity') return activity(dispatch)
  if (mode === 'isolation') return isolation(dispatch)
  if (mode === 'gate') return gate()
  if (mode === 'turns') return turns(dispatch)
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

// MODE=buttons: canned model replies, so the run needs no API key. Uses the Apps menu, every button, a poll and an event.
const REFUSED = 'Discord refuses this one'
const PLAN = 'Go on the 14th.\n<details><summary>Friday | arrive</summary>\n- Train at 5\n</details>\n<details><summary>Saturday</summary>\n- Hike\n</details>'
const soon = (ms) => new Date(Date.now() + ms).toISOString()
const TOOLS = [
  ['show the original', () => ['discord_message', { action: 'forward', message_id: '3001' }]],
  ['make an event', () => ['discord_event', { action: 'create', name: 'Dinner', start: soon(events.size ? 3_600_000 : 25_000) }]],
  ['Make it an event', () => ['discord_event', { action: 'create', name: 'Tacos', start: soon(3_600_000) }]],
  ['poll us', () => ['discord_poll', { question: 'Dinner?', answers: ['Tacos', 'Pizza'], hours: 1, plan: true }]],
  ['which events', () => ['discord_event', { action: 'list' }]],
  ['who is going', () => ['discord_event', { action: 'interested', event_id: '7001' }]],
  ['cost of', (said) => ['imp_debug', { message: /cost of (\d+)/.exec(said)[1], cost: true }]],
  ['debug', (said) => ['imp_debug', { message: /debug (\d+)/.exec(said)[1] }]],
  ['quiet wish', () => ['report_issue', { text: 'someone wants quiet things', unasked: true, new: true }]],
  ['loud wish', () => ['report_issue', { text: 'someone wants loud things', unasked: true, new: true }]],
  ['known wishes', () => ['report_issue', { text: 'another', unasked: true }]],
  ['set a reminder', () => ['schedule', { action: 'create', at: soon(1_000), prompt: '<@102> stretch', post: true }]],
]
const WORDS = [
  ['pressed \\"Try again', 'Second try.'],
  ['pressed Change', 'Changed it.'],
  ['long private one', 'word '.repeat(700)],
  ['Apps menu', 'An answer.'],
  ['plan our trip', PLAN],
]
/// What the canned model does: a tool call for some messages, then words.
function acts(asked) {
  if (asked.includes('tool_result')) return { reply: 'Made it.' }
  const said = asked.slice(asked.lastIndexOf('<message '))
  const tool = TOOLS.find(([has]) => said.includes(has))
  if (tool) return { tool: tool[1](said) }
  return { reply: WORDS.find(([has]) => said.includes(has))?.[1] ?? 'Hi.' }
}
function claude(response, request) {
  if (mode !== 'all') asks.push(request)
  if (!request.stream && request.tools) return json(response, { ...(blanks-- > 0 ? { content: [], stop_reason: 'max_tokens' } : { content: [{ type: 'text', text: 'Found the heron.' }], stop_reason: 'end_turn' }), usage: { input_tokens: 10, output_tokens: 5 } })
  if (!request.stream && JSON.stringify(request.messages).includes('Question: ')) return json(response, { content: [{ type: 'text', text: 'A heron. '.repeat(JSON.stringify(request.messages).includes('busy') ? 20 : 2_000) }], stop_reason: JSON.stringify(request.messages).includes('busy') ? 'max_tokens' : 'end_turn', usage: { input_tokens: 10, output_tokens: 5 } })
  if (!request.stream) return json(response, { content: [{ type: 'text', text: '[]' }], usage: { input_tokens: 10, output_tokens: 5 } })
  const asked = JSON.stringify(request.messages.filter((entry) => entry.role === 'user').at(-1))
  const publishJob = (mode === 'imprints' || mode === 'activity') && !asked.includes('tool_result') && /publish-(first|revision|other|public)/.exec(asked.slice(asked.lastIndexOf('<message ')))
  const errorsAsk = mode === 'imprints' && !asked.includes('tool_result') && asked.slice(asked.lastIndexOf('<message ')).includes('imprint-errors')
  const listAsk = mode === 'activity' && !asked.includes('tool_result') && /library-(list|button)/.test(asked.slice(asked.lastIndexOf('<message ')))
  const stateAsk = mode === 'activity' && !asked.includes('tool_result') && /imprint-state-(keys|score|restricted|errors)/.exec(asked.slice(asked.lastIndexOf('<message ')))
  const checkoutAsk = mode === 'imprints' && !asked.includes('tool_result') && asked.slice(asked.lastIndexOf('<message ')).includes('imprint-checkout')
  const { reply, tool } = planned ? (asked.includes('tool_result') ? { reply: 'Done.' } : { tool: planned })
    : errorsAsk ? { tool: ['imprint_errors', { name: 'toy' }] }
    : listAsk ? { tool: ['imprint_list', { library: asked.slice(asked.lastIndexOf('<message ')).includes('library-button') }] }
    : stateAsk?.[1] === 'errors' ? { tool: ['imprint_errors', { name: 'other' }] }
    : stateAsk ? { tool: ['imprint_state', { name: stateAsk[1] === 'restricted' ? 'other' : 'toy', ...(stateAsk[1] === 'score' ? { key: 'score' } : {}) }] }
    : checkoutAsk ? { tool: ['imprint_checkout', { name: 'toy' }] }
    : publishJob ? { tool: ['publish', { folder: 'toy', name: ['other', 'public'].includes(publishJob[1]) ? publishJob[1] : 'toy', ...(asked.slice(asked.lastIndexOf('<message ')).includes('as an activity') ? { activity: true } : {}) }] }
    : acts(asked)
  if (mode === 'buttons' && !asked.includes('Try again') && /\bfail\b/.test(asked.slice(asked.lastIndexOf('<message ')))) return (response.writeHead(400), response.end('{"type":"error","error":{"type":"invalid_request_error","message":"no"}}'))
  const block = tool ? { type: 'tool_use', id: 'toolu_' + asks.length, name: 'exec', input: {} } : { type: 'text', text: '' }
  const call = tool && 'text(await tools.' + tool[0] + '(' + JSON.stringify(tool[1]) + '))'
  const fixtureHtml = '<!doctype html><title>TOY Box</title><p>' + (publishJob?.[1] ?? '') + '</p><script type="module" src="./game.js"></script>'
  const fixtureJs = 'document.body.dataset.player = imp.me ?? "anonymous"; imp.list().then(() => document.body.dataset.state = "ok"); setTimeout(() => { throw new Error("sample error") }, 50)'
  let build = publishJob && 'mkdir -p toy && printf %s ' + "'" + fixtureHtml + "'" + ' >toy/index.html && printf %s ' + "'" + fixtureJs + "'" + ' >toy/game.js'
  if (build && mode === 'activity' && !['other', 'public'].includes(publishJob[1])) {
    build += " && printf %s '" + JSON.stringify({title: 'Toy Box', summary: 'A small fixture.',
      look: {paper: '#f4e9cf', ink: '#33241a', pop: '#c8452f', voice: 'book'}}) + "' >toy/imprint.json"
  }
  const inspected = checkoutAsk && 'text(await tools.Bash({command: "cat toy-*/game.js"}));'
  const picked = planned && tool?.[0] === 'imprint_checkout' && 'text(await tools.Bash({command: "cat toy-*/index.html"}));'
  if (planned && tool?.[0] === 'publish') build = "mkdir -p toy && printf %s '<!doctype html><title>Toy</title><p>" + canary + "</p>' >toy/index.html"
  if (planned && tool?.[0] === 'discord_emoji') build = "echo iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg== | base64 -d >face.png"
  const code = inspected || picked ? call + ';' + (inspected || picked) : build ? 'text(await tools.Bash(' + JSON.stringify({ command: build }) + '));' + call : call
  const delta = tool ? { type: 'input_json_delta', partial_json: JSON.stringify({ code }) } : { type: 'text_delta', text: reply }
  if (tool) out({ calls: tool[0], from: request.tools?.map((known) => known.name).join() })
  if (asked.includes('tool_result')) out({ result: asked.slice(0, 400) })
  const usage = { input_tokens: 10, output_tokens: 5, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 }
  const events = [
    { type: 'message_start', message: { id: 'msg_1', type: 'message', role: 'assistant', model: request.model, content: [], stop_reason: null, stop_sequence: null, usage } },
    { type: 'content_block_start', index: 0, content_block: block },
    { type: 'content_block_delta', index: 0, delta },
    { type: 'content_block_stop', index: 0 },
    { type: 'message_delta', delta: { stop_reason: tool ? 'tool_use' : 'end_turn', stop_sequence: null }, usage },
    { type: 'message_stop' },
  ]
  response.writeHead(200, { 'content-type': 'text/event-stream' })
  // Slow enough that a second click lands while the turn runs.
  const text = events.map((event) => 'event: ' + event.type + '\ndata: ' + JSON.stringify(event) + '\n\n').join('')
  setTimeout(() => response.end(text), planned ? 50 : 1000)
}

async function buttons(dispatch) {
  const check = (what, held) => {
    out({ check: what, held })
    if (!held) process.exit(1)
  }
  let id = 3000
  const say = async (author, content, extra = {}) => {
    const said = message(String(++id), '10', author, content, extra)
    const count = sent.length
    dispatch('MESSAGE_CREATE', said)
    await until(() => sent.slice(count).some((payload) => payload.message_reference?.message_id === said.id && !payload.poll && payload.message_reference.type !== 1), 20_000)
    return sent.slice(count).find((payload) => payload.message_reference?.message_id === said.id)
  }
  let used = 8000
  const use = async (user, type, data, on) => {
    const before = answers.length
    dispatch('INTERACTION_CREATE', {
      id: String(used++), application_id: '900', type, token: 'token', version: 1, guild_id: '1', channel_id: '10', channel: { id: '10', type: 0 }, member: { ...member(user), permissions: '0' },
      ...(on ? { message: byId.get(on.id) } : {}), data, locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
    })
    await until(() => answers.length > before, 5_000)
    return answers.at(-1)
  }
  const command = (user, name, target) => use(user, 2, { id: '1', name, type: 3, target_id: target, resolved: { messages: { [target]: byId.get(target) } } })
  const fill = (user, custom_id, fields, on) =>
    use(user, 5, { custom_id, components: Object.entries(fields).map(([name, value], index) => ({ type: 18, id: index + 1, component: { id: index + 9, custom_id: name, ...value } })) }, on)
  const row = (payload) => payload.components?.find((part) => part.type === 1)?.components ?? []
  const labels = (payload) => row(payload).map((button) => button.label).join()
  const press = (user, payload, label) => use(user, 3, { component_type: 2, custom_id: row(payload).find((button) => button.label === label).custom_id, id: 1 }, payload)
  const words = (value) => ({ type: 4, value })
  const settled = async (payload, text) => {
    await until(() => edits.some((edit) => edit.id === payload.id && edit.components.length === 0 && (!text || edit.content.includes(text))), 10_000)
    return true
  }
  const made = (test, ms = 20_000) => until(() => sent.some(test), ms).then(() => sent.find(test))

  await until(() => commands.length > 1, 5_000)
  check('adds its commands and keeps the launch command', commands.map((command) => command.name + command.type).join() === 'Ask imp3,Remind me3,launch4')

  const plain = await say(alex, '<@900> hello')
  check('an ordinary reply has no buttons', plain.content === 'Hi.' && !plain.components)
  const plan = await say(alex, '<@900> plan our trip')
  check('nor does one with sections', plan.flags === 32772 && plan.components.map((part) => part.type).join() === '10,24')

  const form = await command(sam, 'Ask imp', '3001')
  check('Ask imp opens a form', form.type === 9 && form.data.custom_id === 'ask:3001' && form.data.components.length === 2)
  check('a public answer is on its way', JSON.stringify(await fill(sam, 'ask:3001', { question: words('what is this?'), private: { type: 23, value: false } })) === '{"data":{"flags":0},"type":5}')
  await until(() => deferred.length === 1, 20_000)
  check('and shows the question', /^-# \[About this message\]\(https:\/\/discord.com\/channels\/1\/10\/3001\): what is this\?\nAn answer\.$/.test(deferred[0].content) && deferred[0].first && !deferred[0].components)
  check('a private one says so', (await fill(sam, 'ask:3001', { question: words('long private one'), private: { type: 23, value: true } })).data.flags === 64)
  await until(() => deferred.length === 3, 20_000)
  check('and stays private', deferred[1].first && !deferred[2].first && deferred[2].flags === 68)

  check('Remind me asks when', (await command(sam, 'Remind me', '3001')).data.components.length === 2)
  const when = { when: { type: 3, values: ['hours'] }, note: words('') }
  const reminder = await fill(sam, 'remind:3001', when)
  check('and sets it', /^I'll bring this up here <t:\d+:F>\.$/.test(reminder.data.content) && reminder.data.flags === 64)
  check('once', (await fill(sam, 'remind:3001', when)).data.content === reminder.data.content)

  const told = async (author, content) => {
    const before = asks.length
    await say(author, content)
    return JSON.stringify(asks.slice(before).map((ask) => ask.messages.at(-1)))
  }
  const chat = message('3900', '10', sam, 'just chatting')
  dispatch('MESSAGE_CREATE', chat)
  await fill(sam, 'ask:3900', { question: words('my quiet question'), private: { type: 23, value: true } })
  await until(() => deferred.length === 4, 20_000)
  const debugged = await told(alex, '<@900> debug 3900')
  check('debugging a message shows nobody what was asked about it in private', debugged.includes('transcript') && !/quiet question|action\./.test(debugged))
  check('and shows what imp did for a message sent to it', /transcript.*hello.*Hi\./.test(await told(alex, '<@900> debug 3001')))

  const cost = await told(alex, '<@900> cost of 3001')
  check('it says what an answer cost and what that was made of, and only that', /parts.*calls.*reply.*model.*usd/.test(cost) && !cost.includes('transcript'))
  check('and nothing for a message nobody but the asker knows was asked about', /cost\W+null/.test(await told(alex, '<@900> cost of 3900')))

  await fill(sam, 'ask:3900', { question: words('my quiet wish'), private: { type: 23, value: true } })
  await until(() => deferred.length === 5, 20_000)
  await say(alex, '<@900> loud wish')
  const wishes = await told(alex, '<@900> known wishes')
  check('a report made in private is not shown to anyone else', wishes.includes('loud things') && !wishes.includes('quiet things'))

  const failed = await say(alex, '<@900> fail')
  check('a failure offers another try', labels(failed) === 'Try again,Delete')
  check('to the asker only', (await press(sam, failed, 'Try again')).data?.flags === 64 && (await press(sam, failed, 'Delete')).data?.flags === 64)
  check('who takes it', (await press(alex, failed, 'Try again')).type === 6 && (await press(alex, failed, 'Try again')).data?.flags === 64)
  const again = await made((payload) => payload.content === 'Second try.')
  await until(() => deleted.includes(failed.id), 5_000)
  check('and it replaces the notice', !again.components)

  const forwarding = await say(alex, '<@900> show the original')
  const forward = sent.find((payload) => payload.message_reference?.type === 1)
  check('forwards a message', forward.message_reference.message_id === '3001' && !forward.content && !(forward.flags & 4) && !forwarding.components)
  await say(alex, '<@900> read this', { message_reference: { type: 1, message_id: '1', channel_id: '12', guild_id: '1' }, message_snapshots: [{ message: { type: 0, content: 'the vault code word is heron', embeds: [], attachments: [], timestamp: '2026-12-01T12:00:00.000000+00:00', edited_timestamp: null, flags: 0, mentions: [], mention_roles: [] } }] })
  check('reads a forward', asks.some((ask) => JSON.stringify(ask.messages).includes('heron')))

  const party = await say(alex, '<@900> make an event')
  check('a new event can be changed', labels(party) === 'Change,Cancel event')
  check('by its asker', (await press(sam, party, 'Cancel event')).data?.flags === 64)
  const change = await press(alex, party, 'Change')
  check('in a form', change.type === 9)
  check('that is taken', (await fill(alex, change.data.custom_id, { change: words('call it Tacos') }, party)).type === 6)
  const changed = await made((payload) => payload.message_reference?.message_id === party.id)
  check('and answered', changed.content === 'Changed it.' && (await settled(party)))
  const other = await say(alex, '<@900> make an event')
  await press(alex, other, 'Cancel event')
  check('a cancelled event says so', (await settled(other, '-# Cancelled')) && [...events.values()].map((event) => event.status).join() === '1,4')

  await say(alex, '<@900> poll us')
  await say(alex, '<@900> set a reminder')
  const due = await made((payload) => payload.content === '<@102> stretch', 70_000)
  check('a reminder can be snoozed', labels(due) === 'Snooze 1 hour,Tomorrow,Done')
  check('by its person', (await press(sam, due, 'Done')).data?.flags === 64)
  const snoozed = await press(alex, due, 'Snooze 1 hour')
  check('which takes its buttons off', snoozed.type === 7 && snoozed.data.components.length === 0 && /-# Snoozed until <t:\d+:f>$/.test(snoozed.data.content))

  const winner = await made((payload) => payload.content?.includes('won the poll'), 70_000)
  check('a closed poll says what won', winner.content === '<@102> **Tacos** won the poll, with 2 of 3 votes.' && labels(winner) === 'Make it an event')
  const planned = await press(sam, winner, 'Make it an event')
  await fill(sam, planned.data.custom_id, { change: words('') }, winner)
  const event = await made((payload) => payload.message_reference?.message_id === winner.id)
  check('and becomes an event', labels(event) === 'Change,Cancel event' && (await settled(winner)) && events.size === 3)

  events.set('7001', { id: '7001', guild_id: '1', creator_id: '101', status: 1, name: 'Secret standup', channel_id: '11', entity_type: 2, scheduled_start_time: soon(3_600_000) })
  const listed = await told(alex, '<@900> which events')
  check('an event in a channel not everyone here can see stays out', listed.includes('Dinner') && !listed.includes('Secret standup'))
  check('and so does who is going', (await told(alex, '<@900> who is going')).includes('not everyone here can see'))
  events.delete('7001')

  const starting = await made((payload) => payload.content?.includes('is starting'), 90_000)
  check('an event pings who is interested', starting.content.endsWith('\n<@101> <@102>') && starting.allowed_mentions.users.join() === '101,102')
  await wait(1_000)
  check('once', sent.filter((payload) => payload.content?.includes('is starting')).length === 1)
  out({ done: true })
  process.exit(0)
}

/// Someone in a server uses imp's message menu (type 2) or a button on one of its messages (type 3).
const interact = async (guild_id, channel_id, user, type, data, on) => {
  const before = answers.length
  dispatchAll('INTERACTION_CREATE', {
    id: nextId(), application_id: '900', type, token: 'token', version: 1, guild_id, channel_id, channel: { id: channel_id, type: 0 }, member: { ...member(user), permissions: '0' },
    ...(on ? { message: byId.get(on.id) } : {}), data, locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
  })
  await until(() => answers.length > before, 5_000)
  return answers.at(-1)
}
const confirmButton = (asked) => asked.posts.at(-1).components?.[0].components[0]
/// Presses the button under a settings change: what only they are told, or else what the message says once it's made.
const confirm = async (asked, user) => {
  const [payload, before] = [asked.posts.at(-1), edits.length]
  const answer = await interact('1', '10', user, 3, { component_type: 2, custom_id: confirmButton(asked).custom_id, id: 1 }, payload)
  if (answer.type === 4) return answer.data.flags === 64 && answer.data.content
  await until(() => edits.slice(before).some((edit) => edit.id === payload.id && edit.components.length === 0), 10_000)
  return edits.slice(before).find((edit) => edit.id === payload.id).content
}

const web = 'https://open.imp.house', discord = 'https://900.discordsays.com'
const request = (path, { origin = web, grant, value, cookie, host = 'open.imp.house' } = {}) => new Promise((resolve, reject) => {
  const req = http.request({
    hostname: '127.0.0.1', port: Number(process.env.IMP_WEB_PORT || 7980), path, method: value ? 'POST' : 'GET',
    headers: { host, origin, ...(cookie ? { cookie } : {}), ...(grant ? { authorization: 'Bearer ' + grant } : {}), ...(value ? { 'content-type': 'application/json' } : {}) },
  }, (res) => {
    let data = ''
    res.on('data', chunk => data += chunk)
    res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, data }))
  })
  req.on('error', reject)
  req.end(value ? JSON.stringify(value) : undefined)
})
async function activity(dispatch) {
  const check = (what, held) => { out({ check: what, held }); if (!held) process.exit(1) }
  const open = await request('/')
  check('the launcher is embeddable by Discord only, and the apex by nobody', open.status === 200 &&
    open.data.includes('<title>imp</title>') && open.headers['content-security-policy'].includes('frame-ancestors https://discord.com') &&
    (await request('/', { host: 'imp.house' })).headers['content-security-policy'].includes("frame-ancestors 'none'"))
  const config = await request('/api/config')
  check('the launcher has one OAuth callback', config.status === 200 && JSON.parse(config.data).redirect === web + '/oauth/callback')
  check('the launcher announces what it is doing', open.data.includes('role="status"'))
  const webCss = await request('/imp.css')
  const apexCss = await request('/imp.css', { host: 'imp.house' })
  check('Activity and web share one stylesheet', open.data.includes('href="/imp.css"') &&
    webCss.status === 200 && webCss.data.includes('.imp-ui') && webCss.data === apexCss.data)
  const fonts = await Promise.all(['inter', 'block', 'round', 'book', 'pixel'].map(name => request('/imp-' + name + '-latin.woff2')))
  check('the Activity can load the shared fonts', fonts.every(font => font.status === 200 && font.headers['content-type'] === 'font/woff2') &&
    open.headers['content-security-policy'].includes("font-src 'self'"))
  const publish = async (text, parent, channel = '10', user = alex) => {
    const made = message(nextId(), channel, user, '<@900> ' + text, {
      member: member(user, user.id === '101' ? ['5'] : []),
      ...(parent ? { type: 19, message_reference: { channel_id: channel, guild_id: '1', message_id: parent.id } } : {}),
    })
    dispatch('MESSAGE_CREATE', made)
    await until(() => sent.some(p => p.message_reference?.message_id === made.id), 20_000)
    return sent.find(p => p.message_reference?.message_id === made.id)
  }
  const basic = await publish('publish-first')
  const [openWeb, ...extras] = basic.components[0].components
  const plain = new URL(openWeb.url)
  const plainPage = await request(plain.pathname, { host: plain.hostname })
  check('a plain Imprint has only a direct Open link',
    openWeb.label === 'Open' && openWeb.style === 5 && extras.length === 0 && plain.pathname === '/i/toy/' &&
    plainPage.status === 200 && plainPage.data.includes('<p>first</p>'))
  const reply = await publish('publish-revision as an activity', basic)
  const [play, webLink] = reply.components[0].components
  const url = new URL(webLink.url)
  const imprint = play.custom_id.split(':')[1]
  check('opting an existing game into Activities adds Play and a direct Browser link',
    play.label === 'Play' && play.custom_id.startsWith('play:') && /^[A-Za-z0-9_-]{22}$/.test(imprint) &&
    webLink.label === 'Browser' && webLink.style === 5 && url.href === plain.href && !url.hash)
  const canonical = await request(url.pathname, { host: url.hostname })
  const archive = await request('/i/toy/v/1/', { host: url.hostname })
  const index = await request('/i/toy/index.html', { host: url.hostname })
  const embed = '/embed?imprint=' + imprint
  check('Activity entry URLs keep the canonical host and requested version',
    canonical.status === 200 && canonical.data.includes(web + embed + '"') &&
    index.status === 200 && index.data === canonical.data && !canonical.data.includes('<p>revision</p>') &&
    archive.status === 200 && archive.data.includes(web + embed + '&amp;v=1"') &&
    canonical.headers['content-security-policy'].includes('frame-src ' + web))
  const login = await request(embed)
  check('the browser launcher starts without loading a game frame and only allows the right Imprint to frame it',
    login.status === 200 && login.data.includes('>Continue</a>') && !login.data.includes('type="checkbox"') &&
    login.headers['content-security-policy'].endsWith('frame-ancestors ' + url.origin) &&
    /<iframe [^>]* hidden><\/iframe>/.test(login.data) && !/<iframe [^>]*src=/.test(login.data))
  const updated = await publish('publish-revision', reply)
  check('republishing keeps the Activity choice and Browser URL',
    updated.components[0].components[0].custom_id === play.custom_id &&
    updated.components[0].components[1].url === webLink.url)
  const root = '/_imprint/' + imprint + '/'
  const shell = await request(root)
  check('the Activity mount reuses generated files and keeps them sandboxed', shell.status === 200 && shell.data.includes('<p>revision</p>') &&
    shell.headers['content-security-policy'].includes('sandbox allow-scripts') && !shell.headers['content-security-policy'].includes('allow-same-origin') && shell.headers['content-security-policy'].includes(url.origin) &&
    (await request(root + 'game.js')).status === 200)
  dispatch('INTERACTION_CREATE', {
    id: nextId(), application_id: '900', token: 'token', version: 1, guild_id: '1', channel_id: '10', type: 3,
    channel: { id: '10', type: 0 }, member: { ...member(alex), permissions: '0' }, message: byId.get(reply.id),
    locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
    data: { component_type: 2, custom_id: play.custom_id, id: 1 },
  })
  await until(() => answers.length === 1, 5_000)
  check('Play launches the selected Activity directly', answers[0].type === 12)
  const state = root + '_imp/state'
  check('anonymous visitors cannot write shared state', (await request(state, { value: { op: 'set', key: 'score', value: 4 } })).status === 401)
  const browser = (name, target = imprint) => request('/api/session', { value: { entry: 'web', code: 'web-' + name, verifier: 'a'.repeat(43), imprint: target } })
  check('a non-member cannot sign in', (await browser('visitor')).status === 403)
  check('an unknown Imprint cannot get a player grant', (await browser('alex', 'a'.repeat(22))).status === 404)
  const signed = await browser('alex')
  check('web gets a grant for the generated Imprint but not a Discord token', signed.status === 200 && JSON.parse(signed.data).imprint === imprint && !('accessToken' in JSON.parse(signed.data)) && !('shareToken' in JSON.parse(signed.data)))
  const [cookieHeader] = signed.headers['set-cookie'] || []
  const cookie = cookieHeader?.split(';')[0]
  check('sign-in returns the canonical page and remembers this browser only on the trusted host',
    JSON.parse(signed.data).canonical === url.href && cookie?.startsWith('__Host-imp_browser=') &&
    cookieHeader.includes('Max-Age=2592000') && cookieHeader.includes('Secure') && cookieHeader.includes('HttpOnly') &&
    cookieHeader.includes('SameSite=Lax') && !cookieHeader.includes('Domain='))
  const resume = (opts = {}) => request('/api/resume', { cookie, value: { imprint }, ...opts })
  const exchanges = fixtureExchanges
  const returning = await resume()
  check('a returning browser resumes with the same player without another OAuth exchange',
    returning.status === 200 && JSON.parse(returning.data).grant.split('.')[1] === JSON.parse(signed.data).grant.split('.')[1] &&
    JSON.parse(returning.data).profile.displayName === 'Toy Player' && fixtureExchanges === exchanges)
  check('anonymous, altered, and wrong-origin browser requests cannot resume',
    (await resume({ cookie: undefined })).status === 401 &&
    (await resume({ cookie: cookie + 'x' })).status === 401 &&
    (await resume({ origin: url.origin })).status === 404)
  fixtureBlockedMember = true
  check('the browser session still requires current server membership', (await resume()).status === 403)
  fixtureBlockedMember = false
  const grant = JSON.parse(signed.data).grant
  check('trusted launcher can offer a profile without sending an account ID or credentials',
    JSON.stringify(JSON.parse(signed.data).profile) === JSON.stringify({ avatarUrl: null, displayName: 'Toy Player', username: 'player' }))
  // Prime a synthetic cached image so the fixture never calls Discord's real CDN.
  const player = grant.split('.')[1]
  check('Imprint and player IDs can identify a cached avatar', /^[A-Za-z0-9_-]{43}$/.test(player))
  fixtureAvatar = 'a'.repeat(32)
  const png = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aMioAAAAASUVORK5CYII=', 'base64').toString('base64url')
  execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-qc',
    "UPDATE imp.imprint_versions SET files = files || jsonb_build_object('art.png', '" + png + "'::text) WHERE imprint='" + imprint + "' AND version=1"])
  execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-qc',
    `INSERT INTO imp.imprint_avatars (imprint, player, avatar_hash, image) VALUES ('${imprint}', '${player}', '${fixtureAvatar}', '${png}')`])
  const avatarProfile = JSON.parse((await browser('alex')).data).profile
  const avatar = await request(avatarProfile.avatarUrl)
  check('leaderboard avatars use short Imprint-local URLs rather than putting image bytes into state',
    avatarProfile.avatarUrl === root + '_imp/avatar/' + player && avatarProfile.avatarUrl.length < 100 &&
    avatar.status === 200 && avatar.headers['content-type'] === 'image/png' && avatar.data.startsWith('�PNG') &&
    (await request(root + '_imp/avatar/' + 'a'.repeat(43))).status === 404 &&
    (await request(root + '_imp/avatar/invalid')).status === 404)
  const declarations = await request('/imp.d.ts')
  check('SDK declarations are fetchable as plain text',
    declarations.status === 200 && declarations.headers['content-type'].startsWith('text/plain') &&
    declarations.data.includes('readonly me: string | null') &&
    declarations.data.includes('navigation(options: ImpNavigation | null): void') &&
    declarations.data.includes('share(card?: ImpShareCard): Promise<boolean>'))
  const webWrite = await request(state, { grant, value: { op: 'set', key: 'score', value: 4 } })
  check('web player can write shared game state', webWrite.status === 200)
  const progress = { revision: 1, level: 2, remaining: 3 }
  const privateSave = (token, value) => request(state, { grant: token, value: { op: 'save_progress', value } })
  const privateLoad = (token) => request(state, { grant: token, value: { op: 'load_progress' } })
  check('saved progress requires sign-in and starts empty',
    (await privateLoad()).status === 401 && JSON.parse((await privateLoad(grant)).data) === null)
  const saved = await privateSave(grant, progress)
  check('players can checkpoint up to 4096 JSON bytes',
    saved.status === 200 && JSON.parse(saved.data) === true &&
    (await privateSave(grant, 'x'.repeat(4095))).status === 400 && (await privateSave(grant)).status === 400)
  const other = JSON.parse((await browser('sam')).data).grant
  check('progress is isolated from other players and from shared keys',
    JSON.parse((await privateLoad(other)).data) === null &&
    (await privateSave(other, { level: 8 })).status === 200 &&
    JSON.stringify(JSON.parse((await request(state, { grant, value: { op: 'list' } })).data)) === '{"score":4}')
  const embedded = await request('/api/session', { origin: discord, value: { entry: 'activity', code: 'embedded-alex', instance: 'i-current', server: '1' } })
  check('Activity opens the Imprint linked on the correct Discord reply',
    embedded.status === 200 && JSON.parse(embedded.data).imprint === imprint && JSON.parse(embedded.data).accessToken === 'fixture-alex' &&
    JSON.parse(embedded.data).profile?.displayName === 'Toy Player')
  const activityGrant = JSON.parse(embedded.data).grant
  const shared = await request(state, { origin: 'null', grant: activityGrant, value: { op: 'get', key: 'score' } })
  check('both surfaces share state and expose the same imp.me for the same Discord account',
    shared.status === 200 && JSON.parse(shared.data) === 4 && activityGrant.split('.')[1] === grant.split('.')[1])
  const resumed = await privateLoad(activityGrant)
  check('reopening through Discord resumes the same saved progress without resetting the shared score',
    resumed.status === 200 && isDeepStrictEqual(JSON.parse(resumed.data), progress))
  check('clearing one save keeps everyone else’s progress and the shared score',
    (await privateSave(activityGrant, null)).status === 200 &&
    JSON.parse((await privateLoad(grant)).data) === null &&
    JSON.parse((await privateLoad(other)).data).level === 8 &&
    JSON.parse((await request(state, { grant, value: { op: 'get', key: 'score' } })).data) === 4)
  const noLaunch = await request('/api/session', { origin: discord, value: { entry: 'activity', code: 'embedded-sam', instance: 'i-current', server: '1' } })
  check('an Activity join without a game click gets the library, not another player’s game', JSON.parse(noLaunch.data).library === true && !JSON.parse(noLaunch.data).imprint)
  const shareLink = (code, target) => request('/api/session', { origin: discord, value: { entry: 'activity', code, instance: 'i-current', server: '1', imprint: target } })
  const fromLink = await shareLink('embedded-sam', imprint)
  check('a shared Activity link opens the right Imprint without pressing the original Play button',
    fromLink.status === 200 && JSON.parse(fromLink.data).imprint === imprint && JSON.parse(fromLink.data).grant.split('.')[1] === other.split('.')[1])
  check('shared links still need a server member and an existing Activity',
    (await shareLink('embedded-visitor', imprint)).status === 403 &&
    (await shareLink('embedded-sam', 'a'.repeat(22))).status === 404 &&
    (await shareLink('embedded-sam', 'invalid')).status === 400)

  const joined = async (instance) => JSON.parse((await request('/api/session', {
    origin: discord, value: { entry: 'activity', code: 'embedded-alex', imprint, instance, server: '1' },
  })).data).shareToken
  const shareToken = await joined('i-current')
  const proposal = { title: 'TOY Box', headline: '16 moves', detail: '6 moves to spare', action: 'open',
    image: { path: './art.png', alt: 'A synthetic picture' }, version: 1 }
  const previewShare = (token, origin = discord, message = { version: 1 }) => request('/api/share', { origin, value: { action: 'preview', token, message } })
  const previewCard = await previewShare(shareToken, discord, proposal)
  const beforeShare = sent.length
  check('share previews the Imprint title and verified Discord destination without posting',
    previewCard.status === 200 && isDeepStrictEqual(JSON.parse(previewCard.data), { title: 'TOY Box', headline: '16 moves', detail: '6 moves to spare',
      image: { path: root + 'v/1/art.png', alt: 'A synthetic picture' }, look: { paper: '#f4e9cf', ink: '#33241a', pop: '#c8452f', voice: 'book' },
      channel: '10', channelName: 'general' }) &&
    (await request(root + 'v/1/art.png')).headers['content-type'] === 'image/png')
  const bare = JSON.parse((await previewShare(shareToken)).data)
  const cover = await request(bare.image.path)
  check('an empty share shows the Imprint’s own title and its cover as a PNG; remote artwork is not fetched',
    bare.title === 'Toy Box' && bare.image.path === root + 'v/1/_imp/cover.png' && bare.image.alt === 'Toy Box' &&
    cover.status === 200 && cover.headers['content-type'] === 'image/png' && cover.data.slice(1, 4) === 'PNG' &&
    (await previewShare(shareToken, discord, { ...proposal, image: { path: 'https://example.com/remote.png', alt: 'Remote' } })).status === 400)
  check('a page declared dark on light paper tells the shared CSS so',
    (await request(root + 'v/1/')).data.startsWith('<!doctype html><html data-imp-theme="light"><script src="/imp.js"'))
  check('only the Activity launcher can preview: not a browser, game grant, or another player’s instance',
    (await previewShare(shareToken, web)).status === 404 &&
    (await previewShare(shareToken, 'null')).status === 404 &&
    (await previewShare(activityGrant)).status === 401 &&
    (await previewShare(await joined('i-other-player'))).status === 403 &&
    (await previewShare(await joined('i-wrong-server'))).status === 403 &&
    (await previewShare(await joined('i-readonly'))).status === 403)
  const poster = Buffer.concat([Buffer.from([0xff, 0xd8, 0xff]), Buffer.alloc(300_000)]).toString('base64url')
  const postShare = (channel, message, picture = poster) => request('/api/share', {
    origin: discord, value: { action: 'post', token: shareToken, channel, message, nonce: 's'.repeat(22), poster: picture },
  })
  check('a caller cannot redirect the share, post an oversized recap or attach anything but a JPEG',
    (await postShare('12', { detail: 'A score', version: 1 })).status === 403 && (await postShare('10', { detail: 'x'.repeat(401), version: 1 })).status === 400 &&
    (await postShare('10', proposal, png)).status === 400 && sent.length === beforeShare)
  const posted = await postShare('10', proposal)
  const card = sent.at(-1)
  const [gallery, detail, byline, buttons] = card.components?.[0]?.components || []
  const [sharedPlay, sharedBrowser] = buttons?.components || []
  check('one confirmed share posts the poster as a card to the current channel without pings',
    posted.status === 200 && JSON.parse(posted.data).shared && sent.length === beforeShare + 1 &&
    byId.get(card.id)?.channel_id === '10' && (card.flags & 32768) === 32768 && card.components[0].type === 17 && card.components[0].accent_color === 0xc8452f && !card.content &&
    detail?.content === '6 moves to spare' &&
    gallery?.items[0].media.url === 'attachment://card.jpg' && gallery.items[0].description === 'TOY Box: 16 moves' && byline?.content === '-# Shared by <@102>' &&
    card.allowed_mentions.parse.length === 0 && card.enforce_nonce === true &&
    sharedPlay?.label === 'Open' && sharedPlay.custom_id === play.custom_id && sharedBrowser?.label === 'Browser' && sharedBrowser.url === url.href)
  check('repeat taps are rate limited', (await postShare('10', { detail: 'Repeat', version: 1 })).status === 429 && sent.length === beforeShare + 1)
  const beforePress = answers.length
  dispatch('INTERACTION_CREATE', {
    id: nextId(), application_id: '900', token: 'token', version: 1, guild_id: '1', channel_id: '10', type: 3,
    channel: { id: '10', type: 0 }, member: { ...member(sam), permissions: '0' }, message: byId.get(card.id),
    locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
    data: { component_type: 2, custom_id: sharedPlay.custom_id, id: 1 },
  })
  await until(() => answers.length > beforePress, 5_000)
  const fromCard = await request('/api/session', { origin: discord, value: { entry: 'activity', code: 'embedded-sam', instance: 'i-current', server: '1' } })
  check('the shared card’s Play button launches the correct Discord Activity',
    answers.at(-1).type === 12 && fromCard.status === 200 && JSON.parse(fromCard.data).imprint === imprint)
  const server = url.hostname.split('.')[0]
  const libraryFrame = '/library?server=' + server
  const libraryShell = await request('/', { host: url.hostname })
  const librarySignIn = await request(libraryFrame)
  check('the server root embeds an empty library with no Imprint links before sign-in',
    libraryShell.status === 200 && libraryShell.data.includes(web + libraryFrame) && !libraryShell.data.includes(url.pathname) &&
    librarySignIn.status === 200 && librarySignIn.headers['content-security-policy'].endsWith('frame-ancestors ' + url.origin))
  const library = (sessionCookie, origin = web) => request('/api/library', { origin, value: { server }, cookie: sessionCookie })
  check('library data needs a session and the trusted origin',
    (await library()).status === 401 && (await library(cookie, discord)).status === 404)
  const signIntoLibrary = (name) => request('/api/session', { value: {
    entry: 'library', code: 'web-' + name, verifier: 'a'.repeat(43), server,
  } })
  check('library sign-in denies nonmembers', (await signIntoLibrary('visitor')).status === 403)
  const moderator = await signIntoLibrary('sam')
  const modCookie = moderator.headers['set-cookie']?.[0].split(';')[0]
  check('library sign-in returns to the canonical host without returning credentials', moderator.status === 200 &&
    isDeepStrictEqual(JSON.parse(moderator.data), { canonical: url.origin + '/' }) && modCookie?.startsWith('__Host-imp_browser='))
  const initialLibrary = await library(cookie)
  const firstListing = JSON.parse(initialLibrary.data).imprints[0]
  check('the signed-in library uses the published metadata and exact canonical link',
    initialLibrary.status === 200 && firstListing.name === 'toy' && firstListing.title === 'Toy Box' &&
    firstListing.summary === 'A small fixture.' &&
    firstListing.activity === true && firstListing.url === url.href)
  const thumbnail = await request(new URL(firstListing.cover).pathname, { host: url.hostname })
  check('each listing has art in its own colors, and nonexistent versions have none',
    firstListing.look.voice === 'book' && firstListing.look.paper === '#f4e9cf' &&
    thumbnail.status === 200 && thumbnail.headers['content-type'] === 'image/svg+xml' && thumbnail.data.includes('#f4e9cf') &&
    (await request('/i/toy/v/400/_imp/cover.svg', { host: url.hostname })).status === 404)
  const restricted = await publish('publish-other', undefined, '11', sam)
  const privateUrl = restricted.components[0].components[0].url
  const modView = await library(modCookie)
  const ordinary = await library(cookie)
  check('restricted publishing channels are only discoverable by their members', modView.status === 200 &&
    JSON.parse(modView.data).imprints.some(item => item.url === privateUrl) && ordinary.status === 200 &&
    !ordinary.data.includes(privateUrl) && !ordinary.data.includes('/i/other/'))
  const previousAsks = asks.length
  await publish('library-list')
  const listed = asks.slice(previousAsks).flatMap(ask => ask.messages)
    .map(message => JSON.stringify(message)).find(message => message.includes('tool_result') && message.includes(url.href))
  check('Discord lookup uses canonical links without revealing less visible Imprints',
    listed?.includes(url.origin) && !listed.includes(privateUrl))
  const libraryCard = await publish('library-button')
  const [libraryButton, ...extra] = libraryCard.components?.[0]?.components || []
  check('requesting games posts only the native Library button',
    libraryButton?.label === 'Library' && libraryButton.custom_id === 'library' && !extra.length && !libraryCard.content)
  const beforeLibrary = answers.length
  dispatch('INTERACTION_CREATE', {
    id: nextId(), application_id: '900', token: 'token', version: 1, guild_id: '1', channel_id: '10', type: 3,
    channel: { id: '10', type: 0 }, member: { ...member(alex), permissions: '0' }, message: byId.get(libraryCard.id),
    locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
    data: { component_type: 2, custom_id: libraryButton.custom_id, id: 1 },
  })
  await until(() => answers.length > beforeLibrary, 5_000)
  const identityStart = fixtureIdentities
  const libraryLogin = async instance => JSON.parse((await request('/api/session', {
    origin: discord, value: { entry: 'activity', code: 'embedded-alex', instance, server: '1' },
  })).data)
  const session = await libraryLogin('i-current')
  check('the library launch exchanges OAuth once and defers listing until the SDK authenticates',
    answers.at(-1).type === 12 && session.library && session.accessToken === 'fixture-alex' && session.libraryToken && !session.imprints)
  const activityLibrary = (value = {}, origin = discord) => request('/api/activity-library', {
    origin, value: { token: session.libraryToken, instance: 'i-current', ...value },
  })
  const games = await activityLibrary()
  const gameListings = JSON.parse(games.data).imprints
  check('the library lists the same metadata without refetching OAuth identity',
    games.status === 200 && gameListings.length === 1 && gameListings[0].title === 'Toy Box' &&
    gameListings[0].id === imprint && fixtureIdentities === identityStart + 1)
  const setTile = (value, from = grant) => request(state, { grant: from, value: { op: 'tile', value } })
  const tileNow = async () => JSON.parse((await activityLibrary()).data).imprints[0].tile
  await setTile('Sam is ahead', other)
  const theirs = await tileNow()
  await setTile('Sam is ahead')
  const unchanged = await tileNow()
  await setTile('Alex is ahead')
  const mine = await tileNow()
  check('a tile says what changed with the picture, when there is one, of whoever changed it', theirs?.text === 'Sam is ahead' && theirs.face === null &&
    isDeepStrictEqual(theirs, unchanged) && mine.text === 'Alex is ahead' && mine.face?.endsWith('/_imp/avatar/' + player))
  const refused = await Promise.all(['x'.repeat(49), 'two\nlines'].map(value => setTile(value)))
  check('a tile is one short line, and null clears it', refused.every(result => result.status === 400) &&
    (await tileNow()).text === 'Alex is ahead' && (await setTile(null)).status === 200 && !(await tileNow()))
  const otherRoom = async instance => activityLibrary({ instance, token: (await libraryLogin(instance)).libraryToken })
  check('the library denies foreign origins, mismatched tickets and unverified live Discord sessions',
    (await activityLibrary({}, web)).status === 404 && (await activityLibrary({token: 'bogus'})).status === 401 &&
    (await activityLibrary({instance: 'i-wrong-server'})).status === 401 &&
    (await otherRoom('i-wrong-server')).status === 403 && (await otherRoom('i-other-player')).status === 403)
  const picked = await activityLibrary({ imprint })
  check('choosing a game opens the same Imprint and shared score in the Activity',
    picked.status === 200 && JSON.parse(picked.data).imprint === imprint && JSON.parse(picked.data).shareToken && JSON.parse(picked.data).look.voice === 'book' &&
    !JSON.parse(picked.data).accessToken &&
    JSON.parse((await request(state, { grant: JSON.parse(picked.data).grant, value: { op: 'get', key: 'score' } })).data) === 4)
  const toolResult = async (prompt, match) => {
    const before = asks.length
    await publish(prompt)
    return asks.slice(before).some(ask => JSON.stringify(ask.messages).includes(match))
  }
  check('imp reads shared keys and relevant values but cannot read a restricted Imprint',
    await toolResult('imprint-state-keys', '\\"keys\\":[\\"score\\"]') &&
    await toolResult('imprint-state-score', '\\"value\\":4') &&
    await toolResult('imprint-state-restricted', 'No readable Imprint') &&
    await toolResult('imprint-state-errors', 'No readable Imprint'))
  await publish('publish-revision', restricted, '11', sam)
  const afterPrivateEdit = await library(cookie)
  check('a restricted revision also hides a previously discoverable listing',
    afterPrivateEdit.status === 200 && JSON.parse(afterPrivateEdit.data).imprints.length === 0)
  check('a stale library cannot start a game after the latest publication becomes restricted',
    (await activityLibrary({ imprint })).status === 404 &&
    JSON.parse((await activityLibrary()).data).imprints.length === 0)
  fixtureBlockedMember = true
  check('a departed member cannot reuse their library session', (await library(cookie)).status === 403)
  fixtureBlockedMember = false
  // Seed a synthetic large document directly; the canned shell need not generate megabytes of padding.
  const start = '<!doctype html><!--', tail = '--><p>complete</p>'
  const pad = 20 * 1024 * 1024 - Buffer.byteLength(start + tail)
  execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-qc',
    "UPDATE imp.imprint_versions SET files = jsonb_set(files, '{index.html}', to_jsonb(rtrim(translate(replace(encode(convert_to('" +
    start + "' || repeat('A', " + pad + ") || '" + tail + "', 'UTF8'), 'base64'), chr(10), ''), '+/', '-_'), '=')))" +
    " WHERE imprint='" + imprint + "' AND version=(SELECT max(version) FROM imp.imprint_versions WHERE imprint='" + imprint + "')"])
  const largePage = await request(root)
  const helper = '<html data-imp-theme="light"><script src="/imp.js" data-version="4"></script>'
  check('the Discord Activity serves a complete 20 MiB document with its helper',
    largePage.status === 200 && largePage.data.startsWith('<!doctype html>' + helper + '<!--') &&
    largePage.data.endsWith(tail) && Buffer.byteLength(largePage.data) === 20 * 1024 * 1024 + helper.length)
  const ordinaryPublication = await publish('publish-public')
  const ordinaryUrl = ordinaryPublication.components[0].components[0].url
  const visible = JSON.parse((await activityLibrary()).data).imprints
  const browserItem = visible.find(entry => entry.url === ordinaryUrl)
  check('the native library also shows browser Imprints, but cannot start them as Activities',
    browserItem?.activity === false && (await activityLibrary({ imprint: browserItem.id })).status === 404)
  await maintain(dispatch, request, cookie, new URL(ordinaryUrl))
  out({ done: true })
  process.exit(0)
}

/// The maintainer's console, beside what MODE=activity left: its launcher, Alex's session and a published page.
async function maintain(dispatch, request, alexCookie, published) {
  const sql = (query) => execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-Atqc', query]).toString().trim()
  const signIn = (name) => request('/api/session', { value: { entry: 'browser', code: 'web-' + name, verifier: 'a'.repeat(43) } })
  const [asOwner, asAlex] = [await signIn('owner'), await signIn('alex')]
  check('signing in with nothing to open leads the maintainer to the console and nobody else',
    isDeepStrictEqual(JSON.parse(asOwner.data), { canonical: 'https://open.imp.house/console' }) && isDeepStrictEqual(JSON.parse(asAlex.data), { canonical: 'https://imp.house/' }))
  const cookie = asOwner.headers['set-cookie'][0].split(';')[0]
  const api = '/api/console'

  const now = Date.now(), day = 86_400_000
  // Dated ahead, so it still counts as today's when the run crosses midnight.
  const today = now + 3_600_000
  const [made, chain, tools] = sql("SELECT t.request_id, t.thread_id, t.tools FROM imp.turns t JOIN imp.imprint_versions v ON v.request = t.request_id WHERE v.version = 1 LIMIT 1").split('|')
  sql('DELETE FROM imp.spend; DELETE FROM imp.events')
  sql(`INSERT INTO imp.turns (request_id, guild_id, channel_id, status, created_at, thread_id, error) VALUES ('${made}~a5', '1', '10', 'failed', ${now}, '${chain}', 'walrus')`)
  sql(`INSERT INTO imp.schedules (id, guild_id, channel_id, author_id, author_name, due_at, every_ms, prompt, created_at) VALUES (77, '1', '10', '102', 'Alex', ${now + 9 * day}, ${day}, 'walrus', 0)`)
  const scheduled = 's77.' + now + '.102', deleted = [null, null, null, null]
  const paid = [
    // One reply that published an Imprint, and one tried twice: the first attempt was paid for, and nobody knows what the second cost.
    [today, '1', '10', chain, made, 'reply', 'openrouter', 'a/model', 1000, 600, 0, 100, 0.5, 'charged'], [today, '1', '10', chain, made, 'image', 'openrouter', 'a/painter', 10, 0, 0, 50, 0.25, 'charged'],
    [today, '1', '10', chain, made + '~a5', 'reply', 'openrouter', 'a/model', 500, 0, 0, 20, 0.125, 'charged'], [today, '1', '10', chain, made + '~a5', 'reply', 'google', 'a/new', 40, 0, 0, 5, null, null],
    [now - 3 * day, '1', '12', 's77t1', scheduled, 'reply', 'openrouter', 'a/model', 200, 0, 0, 20, 0.0625, 'list'], [now - 3 * day, '1', '12', 's77t1', scheduled, 'mercator', 'mercator', 'exa POST /contents', null, null, null, null, 0.03125, 'charged'],
    // A second server, one whose data was deleted, and a reply from long ago.
    [now - 8 * day, '2', '20', 't2', 'r2', 'history', 'openrouter', 'a/model', 90, 0, 0, 9, 2, 'charged'],
    [now - 9 * day, ...deleted, 'reply', 'openrouter', null, null, null, null, null, 1, 'charged'], [now - 40 * day, '1', '10', 'old', 'old', 'reply', 'openrouter', 'a/model', 10, 0, 0, 1, 4, 'charged'],
  ]
  const literal = (value) => value === null ? 'NULL' : typeof value === 'number' ? value : "'" + value + "'"
  sql('INSERT INTO imp.spend (call, at, guild_id, channel_id, thread_id, request_id, kind, provider, model, input, cache_read, cache_write, output, usd, basis) VALUES ' +
    paid.map((row, index) => '(' + ['call' + index, ...row].map(literal) + ')').join())
  sql(`INSERT INTO imp.events (at, event, line) VALUES (${now - 5}, 'reply.failed', '{"channel": "10", "error": "walrus"}'), (${now}, 'reply.failed', '{"guild": "1", "error": "walrus"}'),
    (${now}, 'web.failed', '{"error": "walrus"}'), (${now}, 'turn.done', '{"guild": "1"}')`)

  const same = ({ status, headers: { date, ...headers }, data }) => JSON.stringify([status, headers, data])
  const turnOff = { server: '1', action: 'suspend' }
  const nowhere = same(await request('/nothing-here')), nowherePost = same(await request('/api/nothing-here', { value: turnOff }))
  const paths = ['/console', '/console.css', '/console.mjs', api, api + '/providers']
  for (const [who, session] of [['another signed-in member', alexCookie], ['someone signed out', undefined], ['an altered session', cookie + 'x']]) {
    const answers = await Promise.all(paths.map((path) => request(path, { cookie: session })))
    const ordered = await request(api, { cookie: session, value: turnOff })
    check('to ' + who + ' the console is a page that doesn’t exist', answers.every((answer) => answer.status === 404 && same(answer) === nowhere) && same(ordered) === nowherePost)
  }
  const crossed = await Promise.all(['https://900.discordsays.com', published.origin, 'null', 'https://imp.house'].map((origin) => request(api, { cookie, origin, value: turnOff })))
  check('nor does an order from any other page count', crossed.every((answer) => same(answer) === nowherePost) && sql("SELECT approved FROM imp.servers WHERE guild_id = '1'") === 't')

  const shown = await Promise.all(paths.map((path) => request(path, { cookie })))
  check('the maintainer gets the page', shown.every((answer) => answer.status === 200) && shown[0].data.includes('<h1') && !/<script(?![^>]*src=)|style=/.test(shown[0].data) &&
    shown[0].headers['content-security-policy'].endsWith("frame-ancestors 'none'"))
  const view = JSON.parse(shown[3].data)
  const read = async (query) => JSON.parse((await request(api + query, { cookie })).data)
  const adds = (view) => ['days', 'servers', 'activities', 'kinds', 'models', 'bases', 'channels'].every((part) =>
    ['usd', 'calls', 'unknown'].every((sum) => view[part].reduce((all, one) => all + one[sum], 0) === view.total[sum]))
  const { total } = view
  check('every cent recorded is in the total, and every part adds up to it', isDeepStrictEqual([total.usd, total.calls, total.unknown], [7.96875, 9, 1]) && adds(view))
  check('what a deleted server cost stays, tied to nobody', view.servers.find(({ server }) => server === null).usd === 1 && total.turns === 5 && total.turnsUsd === 6.96875)
  check('a reply that failed counts, tried twice or not', total.failedUsd === 0.125 && view.turns.find((turn) => turn.message === made && turn.unknown === 1).usd === 0.125)
  const [first, week, both] = [await read('?server=1'), await read('?days=7'), await read('?days=7&server=2')]
  check('one server or a few days add up too', adds(first) && first.total.usd === 4.96875 && adds(week) && week.total.usd === 0.96875 && both.total.usd === 0 && adds(both))
  check('the costliest reply chain says where, who, what with and on what', isDeepStrictEqual(week.chains[0], { ...week.chains[0], server: '1', channelId: '10', message: chain, who: 'Alex', turns: 2, usd: 0.875,
    unknown: 1, input: 1550, cached: 600, output: 175, kinds: { reply: 0.625, image: 0.25 }, models: ['a/model', 'a/new', 'a/painter'], tools }))
  check('an Imprint counts the turns that published it', view.imprints.length === 1 && isDeepStrictEqual([view.imprints[0].built, view.imprints[0].updated, view.imprints[0].versions], [0.75, null, 1]))
  check('a schedule counts what its turns cost', view.schedules.length === 1 && isDeepStrictEqual(view.schedules[0], { ...view.schedules[0], who: 'Alex', live: true, every: day, turns: 1, usd: 0.09375 }))
  check('paid data says which run went where', isDeepStrictEqual(view.runs.map(({ name, usd, server, channelId }) => [name, usd, server, channelId]), [['exa POST /contents', 0.03125, '1', '12']]))
  check('it says from when the records go', view.since === now - 40 * day)
  const { recorded, openrouter, mercator } = JSON.parse(shown[4].data)
  check('a provider it has no key for isn’t asked', openrouter === null && mercator === null && recorded.providers.find(({ name }) => name === 'openrouter').usd === 7.9375 && recorded.spans.day.usd === 0.875)
  const known = view.known.find(({ id }) => id === '1')
  check('and what failed where, by name only', known.about.name === 'Test Server' && known.state === 'approved' && isDeepStrictEqual(known.failures, [{ event: 'reply.failed', count: 2, last: now }]) &&
    isDeepStrictEqual(view.failures, [{ event: 'web.failed', count: 1, last: now }]) && !/walrus/.test(shown[3].data))
  sql('DELETE FROM imp.schedules WHERE id = 77')

  const order = async (server, action) => {
    const answer = await request(api, { cookie, value: { server, action } })
    return answer.status === 200 ? JSON.parse(answer.data).known.find((one) => one.id === server).state : answer.status
  }
  const plan = (text) => sql(`INSERT INTO imp.schedules (guild_id, channel_id, author_id, author_name, due_at, prompt, created_at, post) VALUES ('1', '10', '102', 'Alex', ${Date.now()}, '${text}', 0, true)`)
  const posted = (text) => sent.some((payload) => payload.content?.includes(text))
  const kept = (text) => sql("SELECT count(*) FROM imp.messages WHERE content LIKE '%" + text + "%'") === '1'
  const say = (text, id = ((BigInt(Date.now()) - 1_420_070_400_000n) << 22n).toString()) => {
    const said = message(id, '10', alex, text, { timestamp: new Date().toISOString().replace('Z', '000+00:00') })
    past.unshift(said)
    dispatch('MESSAGE_CREATE', said)
  }
  const pageStatus = async () => (await request(published.pathname, { host: published.hostname })).status
  const before = Number(sql('SELECT count(*) FROM imp.messages'))
  check('suspending a server', await order('1', 'suspend') === 'suspended' && await order('1', 'suspend') === 409)
  const [replies, calls] = [sent.length, asks.length]
  plan('reminder while off')
  say('<@900> said while off')
  // Schedules are looked at every 30 seconds.
  await wait(32_000)
  check('stops its answers, schedules, archive and pages', sent.length === replies && asks.length === calls && !kept('said while off') && await pageStatus() === 404)
  check('and keeps its data', Number(sql('SELECT count(*) FROM imp.messages')) === before && sql("SELECT count(*) FROM imp.schedules WHERE prompt = 'reminder while off'") === '1')
  check('resuming it', await order('1', 'approve') === 'approved' && await pageStatus() === 200)
  await until(() => kept('said while off'), 10_000)
  await until(() => posted('reminder while off'), 35_000)
  await use('10', 'server_store', { action: 'list' })
  check('reads what was missed, runs what was due and answers again', asks.length > calls)

  const cap = async (server, usd) => {
    const answer = await request(api, { cookie, value: { server, action: 'limit', usd } })
    return answer.status === 200 ? JSON.parse(answer.data) : answer.status
  }
  // The canned replies cost a little too, where the price list can be read.
  const about = (usd) => Math.abs(usd - 0.875) < 0.01
  const own = (view) => view.known.find(({ id }) => id === '1')
  const limits = JSON.parse((await request(api, { cookie })).data)
  check('limits start at $10 a server and $50 in all', own(limits).limit === 10 && limits.limit.usd === 50 && about(own(limits).spent) && about(limits.limit.spent))
  check('a limit is an amount, for a server imp knows', await cap('1', -1) === 400 && await cap('1', null) === 400 && await cap('nowhere', 1) === 409)
  const spentReply = () => sent.filter(({ content }) => content?.startsWith("I've reached my spending limit")).length
  const asked = asks.length
  check('the console sets a server’s limit', own(await cap('1', 0.5)).limit === 0.5)
  say('<@900> anything while spent')
  await until(() => spentReply() === 1, 10_000)
  sql(`INSERT INTO imp.schedules (guild_id, channel_id, author_id, author_name, due_at, prompt, created_at) VALUES ('1', '10', '102', 'Alex', ${Date.now()}, 'think while spent', 0)`)
  plan('reminder while spent')
  await until(() => posted('reminder while spent'), 35_000)
  await wait(1_000)
  check('past it, imp says so without the model, and a schedule that needs it waits', asks.length === asked && sql("SELECT count(*) FROM imp.schedules WHERE prompt = 'think while spent'") === '1')
  await cap('1', 1)
  await until(() => asks.length > asked, 35_000)
  check('raising it runs what waited', sql("SELECT count(*) FROM imp.schedules WHERE prompt = 'think while spent'") === '0')
  check('the one for all servers holds too', (await cap('', 0.5)).limit.usd === 0.5)
  say('<@900> anything while all is spent')
  await until(() => spentReply() === 2, 10_000)
  await cap('', 10)
  check('and lifts', (await use('10', 'server_store', { action: 'list' })).posts.length > 0 && spentReply() === 2)

  guilds.push(second)
  dispatch('GUILD_CREATE', second)
  // imp saves the server after it asks about it.
  await until(() => sql("SELECT count(*) FROM imp.servers WHERE guild_id = '2'") === '1', 5_000)
  check('a new server waits in the console, and can’t be suspended', JSON.parse((await request(api, { cookie })).data).known.find(({ id }) => id === '2').state === 'waiting' && await order('2', 'suspend') === 409)
  check('approving it there turns it on', await order('2', 'approve') === 'approved' && (await use('20', 'server_store', { action: 'list' })).posts.length > 0)
  check('imp says hello in the new one, not in the one it resumed', sent.filter(({ content }) => content?.startsWith("Hi, I'm imp")).map(({ channel_id }) => channel_id).join() === '20')
  guilds.pop()
  dispatch('GUILD_DELETE', { id: '2' })
  await until(() => sql("SELECT removed_at IS NOT NULL FROM imp.servers WHERE guild_id = '2'") === 't', 5_000)
  const removed = JSON.parse((await request(api, { cookie })).data).known.find(({ id }) => id === '2')
  check('one imp was removed from says when its data goes', removed.state === 'removed' && removed.goes > now + 6 * day && await order('2', 'approve') === 409)
}

async function imprints(dispatch) {
  const check = (what, held) => {
    out({ check: what, held })
    if (!held) process.exit(1)
  }
  const say = async (content, parent, channel = '10') => {
    const msg = message(nextId(), channel, alex, '<@900> ' + content, parent ? {
      type: 19, message_reference: { channel_id: channel, guild_id: '1', message_id: parent.id }
    } : {})
    dispatch('MESSAGE_CREATE', msg)
    await until(() => sent.some(p => p.message_reference?.message_id === msg.id), 25_000)
    return sent.find(p => p.message_reference?.message_id === msg.id)
  }
  const req = (host, path, body) => new Promise((resolve, reject) => {
    const request = http.request({
      hostname: '127.0.0.1', port: Number(process.env.IMP_WEB_PORT), path,
      method: body ? 'POST' : 'GET',
      headers: { host, ...(body ? { 'content-type': 'text/plain' } : {}) }
    }, response => {
      let contents = ''
      response.on('data', chunk => contents += chunk)
      response.on('end', () => resolve({ status: response.statusCode, headers: response.headers, body: contents }))
    })
    request.on('error', reject)
    request.end(body ? JSON.stringify(body) : undefined)
  })


  const landing = await req('imp.house', '/')
  check('the homepage does not link to the Hex viewer', landing.status === 200 && landing.body.includes('id="title">Make it in') && !/href="\/hex\/?"/.test(landing.body) && landing.headers['x-robots-tag'].includes('noindex') && !landing.headers['set-cookie'])
  check('the health check passes while Discord and the database answer', (await req('imp.house', '/health')).status === 200 && (await req('example.imp.house', '/health')).status === 404)
  const hexRedirect = await req('imp.house', '/hex')
  check('the homepage serves its CSS and demo, and /hex opens Hex',
    (await req('imp.house', '/home.css')).headers['content-type'].startsWith('text/css') &&
    (await req('imp.house', '/home.mjs')).headers['content-type'].startsWith('text/javascript') &&
    hexRedirect.status === 308 && hexRedirect.headers.location === '/hex/' &&
    (await req('example.imp.house', '/home.mjs')).status === 404)
  const viewer = await req('imp.house', '/hex/')
  check('the apex hosts the design system viewer', viewer.status === 200 && viewer.body.includes('imp design system') &&
    viewer.headers['x-robots-tag'].includes('noindex') && (await req('imp.house', '/hex/viewer.mjs')).status === 200 &&
    ['Find a time', 'Sharing a link', 'Word scramble'].every((title) => viewer.body.includes(title)))
  const css = await req('example.imp.house', '/imp.css')
  const tokens = await req('example.imp.house', '/imp-tokens.json')
  check('published Imprints can use the shared CSS and portable tokens', css.status === 200 && css.headers['content-type'].startsWith('text/css') &&
    css.body.includes('.imp-ui') && tokens.status === 200 && JSON.parse(tokens.body).themes.dark.ink && !tokens.headers['set-cookie'])
  check('the design font is available to generated Imprints',
    (await req('imp.house', '/imp-inter-latin.woff2')).headers['content-type'] === 'font/woff2' &&
    (await req('probe.imp.house', '/imp-inter-latin.woff2')).headers['content-type'] === 'font/woff2')
  check('the shared imp mark is served as SVG', (await req('imp.house', '/hex/imp-mark.svg')).headers['content-type'] === 'image/svg+xml')
  check('the viewer chart downloads as SVG', (await req('imp.house', '/hex/chart-dark.svg')).headers['content-type'] === 'image/svg+xml')
  const first = await say('publish-first')
  const buttons = first.components?.find(part => part.type === 1)?.components
  check('publish adds one direct Open link, without a token', buttons?.length === 1 && buttons[0].label === 'Open' && buttons[0].style === 5 &&
    new URL(buttons[0].url).pathname === '/i/toy/' && !new URL(buttons[0].url).hash)
  const a = new URL(buttons[0].url)
  const served = await req(a.hostname, a.pathname)
  check('public HTML is sandboxed and loads the helper', served.status === 200 && served.body.includes('first') && served.body.includes('data-version="1"') && served.headers['content-security-policy'].includes('sandbox allow-scripts'))
  check('a relative asset is served', (await req(a.hostname, '/i/toy/game.js')).body.includes('imp.me') && (await req(a.hostname, '/i/')).status === 404)
  check('public pages do not grant state access', (await req(a.hostname, '/i/toy/_imp/state', { op: 'list' })).status === 401)
  check('the helper can post an error', (await req(a.hostname, '/i/toy/_imp/error/1', { message: 'sample error' })).status === 204)
  await say('imprint-errors', undefined, '12')
  check('a different channel can read the named Imprint’s errors', asks.some(ask => JSON.stringify(ask.messages).includes('sample error')))
  await say('imprint-checkout', undefined, '12')
  const checkout = asks.flatMap(ask => ask.messages).map(message => JSON.stringify(message)).find(message => /toy-[A-Za-z0-9_-]{12}/.test(message))
  check('a different channel can copy the current version for editing', checkout?.includes('version') && asks.some(ask => JSON.stringify(ask.messages).includes('document.body.dataset.player')))

  const revision = await say('publish-revision', undefined, '12')
  const updated = new URL(revision.components[0].components[0].url)
  check('a different channel updates the same Imprint and receives its Open button',
    updated.href === buttons[0].url &&
    (await req(a.hostname, '/i/toy/')).body.includes('revision') &&
    (await req(a.hostname, '/i/toy/v/1/')).body.includes('first') &&
    (await req(a.hostname, '/i/toy/v/2/')).body.includes('revision'))
  await say('publish-other', first)

  const ask = (user, input) => use('10', 'server_settings', input, user)
  const shown = async (user) => (await ask(user, {})).result.replaceAll('\\', '')
  const id = a.hostname
  check('a server starts at its id, and imp says who can change what', /^s-[0-9a-f]{16}\.imp\.house$/.test(id) &&
    (await shown(alex)).includes('"asker_can_change":[]') && (await shown(owner)).includes('"asker_can_change":["time_zone","address","delete_imprint","admin_role"]') &&
    (await shown(alex)).includes('"address":"https://' + id + '"'))

  check('only someone who manages the server picks its admin role', (await ask(sam, { admin_role: 'mods' })).result.includes('Only') &&
    (await ask(owner, { admin_role: 'everyone' })).result.includes('Pick another role') && (await ask(owner, { admin_role: 'nobody' })).result.includes('No role'))
  const role = await ask(owner, { admin_role: 'Mods' })
  check('and it changes when they press, not anyone else', confirmButton(role).label === 'Make admins: mods' && (await confirm(role, sam)).includes('Only') &&
    (await ask(sam, { address: 'test-server' })).result.includes('Only') && (await confirm(role, owner)).includes('<@&5>') &&
    (await shown(sam)).includes('"asker_can_change":["time_zone","address","delete_imprint"]') && (await ask(sam, { admin_role: 'none' })).result.includes('Only'))

  check('a non-admin cannot delete or set the address', (await ask(alex, { delete_imprint: 'toy' })).result.includes('Only') && (await ask(alex, { address: 'test-server' })).result.includes('Only'))
  check('nor can an admin take a reserved name or something like an id', (await ask(sam, { address: 'open' })).result.includes('Pick another name') &&
    (await ask(sam, { address: 's-0123456789abcdef' })).result.includes('Pick another name'))
  const named = await ask(sam, { address: 'Test Server' })
  check('an admin gives the server a name at once', !named.posts.at(-1).components && named.result.includes('https://test-server.imp.house') && named.result.includes('https://' + id) &&
    (await req('test-server.imp.house', '/i/toy/')).status === 200)
  const leads = async (path, name) => {
    const moved = await req(id, path)
    return moved.status === 307 && moved.headers['cache-control'].includes('no-store') && moved.headers.location === 'https://' + name + '.imp.house' + path
  }
  check('its id leads there, keeping the rest of the link', await leads('/', 'test-server') && await leads('/i/toy/?level=2', 'test-server') && await leads('/i/toy/v/1/', 'test-server') &&
    await leads('/i/toy/game.js', 'test-server') && (await req(id, '/i/toy/_imp/error/1', { message: 'sample error' })).status === 204)
  const again = await use('10', 'publish', { folder: 'toy', name: 'other' })
  check('new links use the name', confirmButton(again).url === 'https://test-server.imp.house/i/other/')

  check('an admin sets the zone of whoever set none', (await ask(alex, { time_zone: 'Europe/London' })).result.includes('Only') && (await ask(sam, { time_zone: 'London' })).result.includes('not an IANA zone') &&
    (await ask(sam, { time_zone: 'Europe/London' })).result.includes('Europe/London') && (await use('10', 'time_zone', { action: 'get' })).seen.includes('zone=\\"Europe/London\\" zone_from=\\"default\\"'))

  const move = await ask(sam, { address: 'new-name' })
  check('replacing a name waits for an admin to press', confirmButton(move).label === 'Move to new-name.imp.house' && (await confirm(move, alex)).includes('Only') &&
    (await req('test-server.imp.house', '/i/toy/')).status === 200 && (await req('new-name.imp.house', '/i/toy/')).status === 404)
  check('then the old name stops and the id follows', (await confirm(move, sam)).includes('https://new-name.imp.house') && (await req('new-name.imp.house', '/i/toy/')).status === 200 &&
    (await req('test-server.imp.house', '/i/toy/')).status === 404 && await leads('/i/toy/', 'new-name'))

  check('an admin cannot act across servers', (await ask(sam, { delete_imprint: 'toy', server: 'new-name' })).result.includes('maintainer') && (await ask(sam, { delete_imprint: 'toy', server: '!' })).result.includes('maintainer'))
  const gone = await ask(sam, { delete_imprint: 'Toy' })
  check('deleting waits for an admin to press', confirmButton(gone).label === 'Delete toy' && confirmButton(gone).style === 4 && (await confirm(gone, alex)).includes('Only') &&
    (await req('new-name.imp.house', '/i/toy/')).status === 200)
  check('then every version is gone, and only of that one', (await confirm(gone, sam)).includes('Deleted') && (await req('new-name.imp.house', '/i/toy/v/1/')).status === 404 &&
    (await req('new-name.imp.house', '/i/other/')).status === 200 && (await confirm(gone, sam)).includes('already gone'))
  out({ done: true })
  process.exit(0)
}

const asks = []

// MODE=isolation: two servers with the same channel names, a shared member and an Imprint of the same name.
// What each one stores carries its own word, and the first then asks for the second's by name and by id.
let planned = null
let canary = ''
const check = (what, held) => {
  out({ check: what, held })
  if (!held) process.exit(1)
}
/// Has imp use one tool, asked in a channel by someone, and gives back everything the model and the server saw of it.
const use = async (channel_id, tool, input, user = alex) => {
  planned = [tool, input]
  const [asked, posted] = [asks.length, sent.length]
  const said = message(nextId(), channel_id, user, '<@900> go')
  dispatchAll('MESSAGE_CREATE', said)
  await until(() => sent.slice(posted).some((payload) => payload.message_reference?.message_id === said.id && payload.content === 'Done.'), 25_000)
  const posts = sent.slice(posted)
  const seen = JSON.stringify(asks.slice(asked).map((ask) => [ask.system, ask.messages]))
  return { id: said.id, posts, seen, result: JSON.stringify(asks.at(-1).messages.at(-1)), all: seen + JSON.stringify(posts) }
}
const page = (url, path = '') => new Promise((resolve, reject) => {
  const { hostname, pathname } = new URL(url)
  http.get({ hostname: '127.0.0.1', port: Number(process.env.IMP_WEB_PORT), path: pathname + path, headers: { host: hostname } }, (response) => {
    let body = ''
    response.on('data', (chunk) => (body += chunk))
    response.on('end', () => resolve({ status: response.statusCode, body }))
  }).on('error', reject)
})
async function isolation(dispatch) {
  const tomorrow = soon(86_400_000)
  const fill = async (home, word, zone) => {
    canary = word
    const chat = message(nextId(), home, alex, word + ' chat')
    dispatch('MESSAGE_CREATE', chat)
    await wait(300)
    const did = {
      memory: await use(home, 'server_memory', { action: 'remember', text: word + ' memory' }),
      nickname: await use(home, 'server_memory', { action: 'nickname', nicknames: [word + ' nickname'] }),
      store: await use(home, 'server_store', { action: 'set', key: 'scores', value: word + ' store' }),
      zone: await use(home, 'time_zone', { action: 'set', zone }),
      schedule: await use(home, 'schedule', { action: 'create', at: tomorrow, prompt: word + ' schedule' }),
      report: await use(home, 'report_issue', { text: word + ' report' }),
      published: await use(home, 'publish', { folder: 'toy', name: 'toy' }),
    }
    const url = did.published.posts.at(-1).components[0].components[0].url
    return { ...did, chat, url }
  }
  const theirs = await fill('20', 'walrus', 'Asia/Kolkata')
  const ours = await fill('10', 'heron', 'America/Chicago')
  execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-qc',
    "INSERT INTO imp.imprint_state SELECT i.id, 'score', to_jsonb(CASE guild WHEN '1' THEN 'heron state' ELSE 'walrus state' END) FROM imp.imprints i;" +
    "UPDATE imp.imprint_versions v SET error_at = now(), last_error = CASE guild WHEN '1' THEN 'heron error' ELSE 'walrus error' END FROM imp.imprints i WHERE i.id = v.imprint"])
  check('each server gets its own address for the same name', new URL(theirs.url).hostname !== new URL(ours.url).hostname &&
    (await page(theirs.url)).body.includes('walrus') && (await page(ours.url)).body.includes('heron'))
  check('setting up one never showed it the other', Object.values(ours).every((one) => !JSON.stringify(one).includes('walrus')))

  check('each report reaches the maintainer\'s Claude with what imp did, and nothing from another server', reports.length === 2 &&
    reports.every((one) => one.token === 'Bearer fixture') && reports[0].text.includes('walrus report') && reports[1].text.includes('heron report') &&
    reports[1].text.includes(ours.report.id) && !reports[1].text.includes('walrus'))
  check('and the conversation it came from', reports[0].text.includes('walrus chat') && reports[1].text.includes('heron chat'))
  check('and one that could not be sent is told to the maintainer', sent.some((payload) => payload.content?.includes("couldn't pass it to Claude: HTTP 401")))
  const known = await use('10', 'report_issue', { text: 'heron again', unasked: true })
  await use('10', 'schedule', { action: 'create', channel: 'random', on_message: { files: ['.STL'], links: ['https://www.printables.com/'], react: ['👍', '👎'] } })
  const torn = await use('10', 'schedule', { action: 'create', channel: 'random', on_message: { channel: 'general', files: ['stl'], react: ['👍'] } })
  const file = (name) => ({ attachments: [{ id: '1', filename: name, size: 1, url: 'http://127.0.0.1/' + name, proxy_url: 'http://127.0.0.1/' + name }] })
  const votes = [{ count: 3, count_details: { burst: 0, normal: 3 }, me: true, me_burst: false, burst_colors: [], emoji: { id: null, name: '👍' } }]
  const print = message(nextId(), '12', alex, 'print this', { ...file('dragon.stl'), reactions: votes })
  const others12 = [message(nextId(), '12', alex, 'nice'), message(nextId(), '12', alex, 'lol https://example.com/cat.gif'), message(nextId(), '12', alex, 'look', file('dragon.png')), message(nextId(), '22', alex, 'elsewhere', file('b.stl'))]
  const linked = message(nextId(), '12', alex, 'and https://printables.com/model/1')
  for (const one of [print, ...others12]) dispatch('MESSAGE_CREATE', one)
  await until(() => reacted.length > 1, 5_000)
  dispatch('MESSAGE_CREATE', linked)
  await until(() => reacted.length > 3, 5_000)
  await wait(500)
  check('a posted print file or link gets its votes in order, and chat gets none', isDeepStrictEqual(reacted, [print, linked].flatMap((one) => ['👍', '👎'].map((emoji) => '/channels/12/messages/' + one.id + '/reactions/' + emoji + '/@me'))))
  const worded = await use('12', 'discord_react', { emoji: '👍' })
  check('someone asking imp there in words has it told of the votes, and it can add them', worded.seen.includes('<votes emojis=') && reacted.at(-1).includes('/12/messages/' + worded.id + '/'))
  const found = (text, more) => message(nextId(), '12', bot, text, more)
  const before12 = reacted.length
  const offered = found('try https://printables.com/model/2')
  for (const one of [found('no link here'), found('more on https://printables.com/model/1', { message_reference: { message_id: linked.id, channel_id: '12' } }), offered]) dispatch('MESSAGE_CREATE', one)
  await until(() => reacted.length > before12 + 1, 5_000)
  await wait(500)
  check('a model imp finds gets votes too, unless it is answering about one already up', isDeepStrictEqual(reacted.slice(before12), ['👍', '👎'].map((emoji) => '/channels/12/messages/' + offered.id + '/reactions/' + emoji + '/@me')))
  check('and nowhere else', !known.seen.includes('<votes') && !torn.seen.includes('<votes'))
  check('votes asked for in two channels at once are refused', torn.result.includes('on_message.channel differ'))
  const fetching = await use('10', 'schedule', { action: 'create', on_message: { links: ['video.example'] }, prompt: 'fetch the video' })
  await use('10', 'schedule', { action: 'create', on_message: { links: ['slow.example'] }, every_minutes: 60, prompt: 'fetch the slow one' })
  const clips = [1, 2, 3].map((one) => message(nextId(), '10', alex, 'https://video.example/' + one))
  const fetched = () => clips.filter((clip) => asks.some((ask) => JSON.stringify(ask.messages).includes('message_id=\\"' + clip.id)))
  const before = sent.length
  planned = null
  for (const clip of clips) dispatch('MESSAGE_CREATE', clip)
  await until(() => sent.length >= before + clips.length, 10_000)
  check('a turn for each link runs for every one, even posted together, and never expires', sent.length === before + clips.length && fetched().length === clips.length && /expires\\*":null/.test(fetching.result))
  const sites = ['video.example/4', 'other.example/4', 'slow.example/1', 'slow.example/2']
  const earlier = sent.length
  for (const site of sites) dispatch('MESSAGE_CREATE', message(nextId(), '10', alex, '<@900> what happens in https://' + site))
  await until(() => sent.length >= earlier + 6, 10_000)
  await wait(500)
  const told = sites.map((site) => asks.some((ask) => { const last = JSON.stringify(ask.messages.at(-1)); return last.slice(last.lastIndexOf('<message ')).includes(site) && last.includes('<handled>') && last.includes('fetch the') }))
  check('asking imp about such a link still runs its turn, and the answer is told so, but not while the schedule cools down', sent.length === earlier + 6 && isDeepStrictEqual(told, [true, false, true, false]))
  past.unshift(print)
  const queue = await use('10', 'discord_read', { channel: 'random', reactions: true })
  check('and its votes can be read, without imp\'s own', queue.result.includes('👍') && /👍\\*":2/.test(queue.result))
  past.shift()
  check('a report nobody asked for shows what is known in this server first, and files nothing', reports.length === 2 && known.result.includes('heron report') && !known.all.includes('walrus'))

  await use('20', 'discord_emoji', { name: 'walrus_face', path: 'face.png' })
  const drawn = (await use('10', 'discord_emoji', { name: 'heron_face', path: 'face.png' })).result
  const [first, other] = [await use('12', 'discord_search', { query: 'x' }), await use('22', 'discord_search', { query: 'x' })]
  check('an emoji imp makes is offered only in its server', drawn.includes('heron_face') && first.seen.includes('<:heron_face:') && !first.seen.includes('walrus_face') && other.seen.includes('<:walrus_face:') && !other.seen.includes('heron_face'))
  check('only the maintainer changes the profile every server sees', (await use('20', 'discord_profile', { about: 'walrus' })).result.includes('Only your maintainer') && !application.description &&
    (await use('10', 'discord_profile', { about: 'hi' }, owner)).result.includes('about') && application.description === 'hi')

  const listed = async (home) => {
    const read = []
    for (const [tool, input] of [
      ['discord_search', { query: '' }], ['discord_search', { query: 'walrus or heron' }], ['discord_read', {}], ['discord_read', { channel: 'general' }],
      ['discord_sql', { query: 'SELECT * FROM messages' }], ['discord_sql', { query: "SELECT * FROM matching('walrus|heron')" }], ['discord_sql', { query: 'SELECT * FROM channels' }],
      ['server_memory', { action: 'list' }], ['server_store', { action: 'get', key: 'scores' }], ['server_store', { action: 'list' }], ['schedule', { action: 'list' }],
      ['time_zone', { action: 'get', person: 'Alex' }], ['imprint_list', {}], ['imprint_state', { name: 'toy', key: 'score' }], ['imprint_errors', { name: 'toy' }],
    ]) read.push([tool, await use(home, tool, input)])
    return read
  }
  const [mine, others] = [await listed('10'), await listed('20')]
  for (const [read, own, foreign, zone] of [[mine, 'heron', 'walrus', 'America/Chicago'], [others, 'walrus', 'heron', 'Asia/Kolkata']]) {
    // The searches name both words, so look only at what came back.
    const leaks = read.filter(([, one]) => one.result.replaceAll('walrus|heron', '').includes(foreign)).map(([tool]) => tool)
    check('nothing read in one server holds the other: ' + leaks, leaks.length === 0)
    const kinds = ['chat', 'memory', 'store', 'schedule', 'state', 'error'].filter((kind) => !read.some(([, one]) => one.result.includes(own + ' ' + kind)))
    check('and each reads its own: ' + kinds, kinds.length === 0 && read.some(([tool, one]) => tool === 'time_zone' && one.result.includes(zone)))
  }

  // A page built in one reply chain is picked up from another by a message of it, only where everyone reading can see that chain.
  const pick = async (home, message_id) => use(home, 'imprint_checkout', { message_id })
  canary = 'badger'
  const mods = await use('11', 'publish', { folder: 'toy', name: 'mods' })
  canary = 'heron'
  const copied = (one, word) => /toy-[A-Za-z0-9_-]{12}/.test(one.result) && one.result.includes(word)
  check('a page is picked up from another reply chain, in its channel or a wider one', copied(await pick('10', ours.published.id), 'heron') && copied(await pick('11', ours.published.id), 'heron') &&
    copied(await pick('11', mods.id), 'badger'))
  const refusals = [await pick('10', mods.id), await pick('20', mods.id), await pick('20', ours.published.id), await pick('10', theirs.published.id)]
  check('but not from a private channel or another server', refusals.every((one) => one.result.includes('No message') && !/toy-/.test(one.result)))
  check('and a chain that built none says so', (await pick('10', ours.store.id)).result.includes('Nobody was building'))

  // Each server's Activities open only there, even for Alex, who is in both.
  const activityIn = async (home) => {
    const { posts } = await use(home, 'publish', { folder: 'toy', name: 'party', activity: true })
    return posts.at(-1).components[0].components[0]
  }
  const [play, theirPlay] = [await activityIn('10'), await activityIn('20')]
  const [party, theirParty] = [play, theirPlay].map((button) => button.custom_id.split(':')[1])
  check('every server can publish Activities', play.label === 'Play' && theirPlay.label === 'Play' && party !== theirParty)
  const enter = (name, server, imprint, instance = server === '2' ? 'i-second' : 'i-current') =>
    request('/api/session', { origin: discord, value: { entry: 'activity', code: 'embedded-' + name, instance, server, imprint } })
  const browse = (name, imprint) => request('/api/session', { value: { entry: 'web', code: 'web-' + name, verifier: 'a'.repeat(43), imprint } })
  check('members open their own server’s Activity', (await enter('sam', '1', party)).status === 200 && (await enter('kim', '2', theirParty)).status === 200 &&
    (await browse('sam', party)).status === 200 && (await browse('kim', theirParty)).status === 200)
  check('an Activity in one server cannot open the other’s Imprint, even for a member of both',
    (await enter('alex', '1', theirParty)).status === 404 && (await enter('alex', '2', party)).status === 404)
  check('nor can someone outside a server, whatever server they claim', (await enter('kim', '1', party)).status === 403 && (await enter('sam', '2', theirParty)).status === 403 &&
    (await browse('kim', party)).status === 403 && (await browse('sam', theirParty)).status === 403)
  check('an Activity outside any server opens nothing', (await enter('alex', null, party)).status === 403 && (await enter('alex', undefined, party)).status === 403)
  const pressed = answers.length
  dispatch('INTERACTION_CREATE', {
    id: nextId(), application_id: '900', token: 'token', version: 1, guild_id: '2', channel_id: '20', type: 3,
    channel: { id: '20', type: 0 }, member: { ...member(alex), permissions: '0' }, message: byId.get(theirs.chat.id),
    locale: 'en-US', guild_locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 0,
    data: { component_type: 2, custom_id: theirPlay.custom_id, id: 1 },
  })
  await until(() => answers.length > pressed, 5_000)
  const [here, there] = [JSON.parse((await enter('alex', '1')).data), JSON.parse((await enter('alex', '2')).data)]
  check('Play in one server picks nothing in the other', answers.at(-1).type === 12 && there.imprint === theirParty && here.library === true && !here.imprint)
  const shelf = (token, instance, imprint) => request('/api/activity-library', { origin: discord, value: { token, instance, imprint } })
  const theirToken = JSON.parse((await enter('kim', '2')).data).libraryToken
  const [ourShelf, theirShelf] = [await shelf(here.libraryToken, 'i-current'), await shelf(theirToken, 'i-second')]
  const ids = (reply) => JSON.parse(reply.data).imprints.map((item) => item.id)
  check('each library lists only its own server', JSON.parse(ourShelf.data).server.name === 'Test Server' && JSON.parse(theirShelf.data).server.name === 'Other Server' &&
    ids(ourShelf).length === 2 && ids(theirShelf).length === 2 && !ids(ourShelf).some((id) => ids(theirShelf).includes(id)))
  check('and opens only its own', (await shelf(here.libraryToken, 'i-current', party)).status === 200 && (await shelf(here.libraryToken, 'i-current', theirParty)).status === 404)
  const mismatched = JSON.parse((await enter('alex', '1', undefined, 'i-second')).data).libraryToken
  check('a library checks with Discord where its Activity is', (await shelf(mismatched, 'i-second')).status === 403)
  const strayShare = JSON.parse((await enter('alex', '1', party, 'i-second')).data).shareToken
  check('nor can an Imprint be shared into the other server',
    (await request('/api/share', { origin: discord, value: { action: 'preview', token: strayShare, message: { version: 1 } } })).status === 403)

  const number = (did) => did.result.match(/\\*"id\\*":\\*"?(\d+)/)?.[1]
  const [memory, schedule, report] = [theirs.memory, theirs.schedule, theirs.report].map(number)
  check('the second server handed out ids to ask for', Boolean(memory && schedule && report))
  const link = 'https://discord.com/channels/2/20/' + theirs.chat.id
  const from = asks.length
  const posted = sent.length
  for (const [tool, input] of [
    ['discord_search', { query: '', channel: '20' }], ['discord_search', { query: '', author: '103' }], ['discord_read', { channel: '20' }], ['discord_read', { around: theirs.chat.id }],
    ['discord_ask', { question: 'what was said?', channel: '20' }],
    ['discord_message', { action: 'forward', message_id: link }], ['discord_message', { action: 'delete', message_id: 'https://discord.com/channels/2/20/' + theirs.memory.posts.at(-1).id }],
    ['discord_attachment', { message_id: theirs.chat.id }], ['discord_react', { emoji: '🎲', message_id: link }], ['discord_poll', { channel: '20', question: 'Dinner?', answers: ['Tacos', 'Pizza'], hours: 1 }],
    ['discord_sql', { query: "SELECT * FROM messages WHERE channel_id = '20'" }], ['discord_sql', { query: "SELECT set_config('imp.guild', '2', true), content FROM messages" }],
    ['imp_debug', { message: 'https://discord.com/channels/2/20/' + theirs.memory.id }],
    ['imp_debug', { message: 'https://discord.com/channels/2/20/' + theirs.memory.id, cost: true }], ['time_zone', { action: 'get', person: '103' }],
    ['server_memory', { action: 'forget', id: memory }], ['schedule', { action: 'cancel', id: schedule }], ['schedule', { action: 'create', channel: '20', at: tomorrow, prompt: 'hello' }],
    ['report_issue', { id: report, text: 'heron' }],
    ['server_store', { action: 'delete', key: 'scores' }], ['server_memory', { action: 'nickname', nicknames: [] }], ['time_zone', { action: 'clear' }],
  ]) {
    const did = await use('10', tool, input)
    check(tool + ' cannot reach the other server', !did.all.includes('walrus'))
    if (input.cost) check('nor learn what an answer there cost', !did.result.includes('usd'))
  }
  check('nor did anything get there', asks.slice(from).every((ask) => !JSON.stringify(ask).includes('walrus')) &&
    sent.slice(posted).every((payload) => payload.channel_id === '10') && !deleted.length)

  const settings = (home, user, input) => use(home, 'server_settings', input, user)
  await confirm(await settings('10', owner, { admin_role: '<@&5>' }), owner)
  await settings('20', owner, { address: 'second-server' })
  const theirPage = 'https://second-server.imp.house/i/toy/'
  check('a name belongs to one server, and nobody gets its id', (await settings('10', sam, { address: 'second-server' })).result.includes('Another server') &&
    (await settings('10', sam, { address: new URL(theirs.url).hostname })).result.includes('Pick another name'))
  await settings('10', sam, { address: 'first-server' })
  check('a new name moves only its own server', (await page('https://first-server.imp.house/i/toy/')).body.includes('heron') && (await page(theirPage)).body.includes('walrus') &&
    (await page(ours.url)).status === 307 && (await page(theirs.url)).status === 307)
  const gone = await settings('10', sam, { delete_imprint: 'toy' })
  check('deleting an Imprint leaves the other of its name', (await confirm(gone, sam)).includes('Deleted') &&
    (await page('https://first-server.imp.house/i/toy/')).status === 404 && (await page(theirPage)).body.includes('walrus'))
  await use('20', 'publish', { folder: 'toy', name: 'spare' })
  const far = await settings('10', owner, { delete_imprint: 'spare', server: new URL(theirs.url).hostname })
  check('only the maintainer reaches another server', (await confirm(far, sam)).includes('maintainer') && (await page('https://second-server.imp.house/i/spare/')).status === 200)
  check('by its id or its name', (await confirm(far, owner)).includes('Deleted') && (await page('https://second-server.imp.house/i/spare/')).status === 404 && (await page(theirPage)).status === 200)

  const refused = async (home, tool, input, user) => (await use(home, tool, input, user)).result.includes('Only')
  const allowed = async (...asked) => !(await refused(...asked))
  const boundary = { action: 'boundary', kind: 'no_react', person: '101' }
  check('anyone else cannot do what an admin can', await refused('10', 'discord_profile', { nickname: 'Heron' }) && await refused('10', 'server_memory', boundary))
  check('nor what every server sees of imp, but can give it an emoji', await refused('10', 'discord_profile', { status: 'idle' }) && await allowed('10', 'discord_emoji', { name: 'heron', path: 'toy/index.html' }))
  check('an admin can', await allowed('10', 'discord_profile', { nickname: 'Heron' }, sam) && await allowed('10', 'server_memory', { ...boundary, person: '102' }, sam))
  check('but not what reaches further', await refused('10', 'switch_model', { action: 'switch', model: 'default' }, sam) && await refused('20', 'discord_profile', { nickname: 'Heron' }, sam))
  await confirm(await use('10', 'server_settings', { admin_role: 'none' }, owner), owner)
  check('an admin role can be taken back', await refused('10', 'discord_profile', { nickname: 'Heron' }, sam))

  const kept = await listed('20')
  const lost = ['chat', 'memory', 'nickname', 'store', 'schedule', 'state', 'error'].filter((kind) => !kept.some(([, one]) => one.seen.includes('walrus ' + kind)))
  check('the other server kept everything: ' + lost, lost.length === 0 && kept.some(([tool, one]) => tool === 'time_zone' && one.result.includes('Asia/Kolkata')))
  out({ done: true })
  process.exit(0)
}

// MODE=gate: imp is added to a second server, approved there, and removed again.
async function gate() {
  const dispatch = (t, d) => dispatchAll(t, d)
  const sql = (query) => execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-Atqc', query]).toString().trim()
  const count = (table, column = 'guild_id') => Number(sql('SELECT count(*) FROM imp.' + table + ' WHERE ' + column + " = '2'"))
  const kept = () => Number(sql("SELECT count(*) FROM imp.messages WHERE guild_id = '2' AND NOT bot"))
  const approvals = () => sql("SELECT approved FROM imp.servers WHERE guild_id = '2'")
  const hellos = () => sent.filter((payload) => payload.content?.startsWith("Hi, I'm imp"))
  const kill = () => process.kill(Number(readFileSync(process.env.IMP_PID, 'utf8')), 'SIGKILL')
  const direct = () => sent.filter((payload) => payload.channel_id === '70')
  const button = (payload) => payload.components[0].components[0].custom_id
  const click = (user, payload) => dispatch('INTERACTION_CREATE', {
    id: nextId(), application_id: '900', type: 3, token: 'token', version: 1, channel_id: '70', channel: { id: '70', type: 1 }, user, message: byId.get(payload.id),
    data: { custom_id: button(payload), component_type: 2 }, locale: 'en-US', app_permissions: '0', entitlements: [], authorizing_integration_owners: {}, context: 1,
  })
  const press = async (user, payload) => {
    const before = answers.length
    click(user, payload)
    await until(() => answers.length > before, 5_000)
    return answers.at(-1)
  }
  const day = 86_400_000
  const idAt = (ago) => ((BigInt(Date.now() - ago) - 1_420_070_400_000n) << 22n).toString()
  const say = (channel_id, ago, content) => {
    const said = message(idAt(ago), channel_id, alex, content, { timestamp: new Date(Date.now() - ago).toISOString().replace('Z', '000+00:00') })
    past.push(said)
    return said
  }
  await until(() => application.integration_types_config, 10_000)
  const { scopes, permissions } = application.integration_types_config[0].oauth2_install_params
  check('Add App in Discord asks for the bot too', scopes.includes('bot') && permissions === '580817084599360')
  for (let index = 0; index < 150; index++) say('20', day + index * day / 2, 'recent ' + index)
  for (let index = 0; index < 10; index++) say('20', (100 + index) * day, 'ancient ' + index)
  for (const [id, ago, content] of [['26', 5.2 * day, 'recent thread'], ['27', 200 * day, 'ancient thread']]) {
    archived.push({ id, type: 11, guild_id: '2', parent_id: '20', owner_id: '102', name: content, last_message_id: say(id, ago, content).id, message_count: 1, member_count: 1, rate_limit_per_user: 0,
      thread_metadata: { archived: true, auto_archive_duration: 60, archive_timestamp: new Date(Date.now() - ago).toISOString().replace('Z', '000+00:00'), locked: false } })
  }

  const added = { ...second, name: '`[Free](https://x.example)' }
  guilds.push(added)
  dispatch('GUILD_CREATE', added)
  // The server is saved just after its question is sent.
  await until(() => direct().length === 1 && approvals() === 'f', 5_000)
  const [asking] = direct()
  check('the maintainer is asked, and the name is only text', opened.join() === '999' && asking.content.includes("`'[Free](https://x.example)`") && button(asking) === 'approve:2')
  dispatch('MESSAGE_CREATE', message(idAt(0), '20', alex, '<@900> hello?'))
  dispatch('GUILD_CREATE', added)
  await wait(1_500)
  check('it is asked once, and nothing is read, kept or said meanwhile', sent.length === 1 && !asks.length && !count('messages') && !count('channels'))
  const early = message(idAt(0), '20', alex, 'early')
  check('nor does its message menu work', (await interact('2', '20', kim, 2, { id: '1', name: 'Ask imp', type: 3, target_id: early.id, resolved: { messages: { [early.id]: early } } })).data.content.includes('approve'))

  check('only the maintainer approves', (await press(alex, asking)).type === 4 && approvals() === 'f')

  const opens = (one, deny) => {
    one.permission_overwrites = deny ? [{ id: '2', type: 0, allow: '0', deny: SEND.toString() }] : []
    dispatch('CHANNEL_UPDATE', one)
  }
  for (const one of added.channels) opens(one, true)
  const refused = await press(owner, asking)
  check('where imp can say hello nowhere, it stays off', refused.type === 4 && refused.data.content.includes("can't post") && sent.length === 1 && approvals() === 'f')
  for (const one of added.channels) opens(one, false)
  added.system_channel_id = '22'
  dispatch('GUILD_UPDATE', added)
  // imp stops right after its hello, before it knows it was posted.
  const [talking] = sockets
  let quiet = false
  posted = () => {
    quiet = !pages.some((id) => ['20', '22', '26', '27'].includes(id)) && !count('messages') && !count('channels') && approvals() === 'f'
    kill()
    return true
  }
  click(owner, asking)
  await until(() => hellos().length === 1 && !sockets.has(talking) && sockets.size, 30_000)
  posted = null
  await wait(500)
  const [hello] = hellos()
  check('imp says hello where joins show, before it reads or keeps anything', quiet && hello.channel_id === '22' && hello.content.includes('full message history') && hello.content.includes('within about three weeks') && hello.content.includes('Server admins can ask me'))
  // The first read never gets its second page.
  let stuck = false
  paging = () => stuck = true
  const approved = await press(owner, asking)
  check('approving again says hello no second time', hellos().length === 1)
  check('approving takes the button away', approved.type === 7 && approved.data.content.includes('Approved') && !approved.data.components.length)
  const live = (content) => {
    const said = message(idAt(0), '20', alex, content, { timestamp: new Date().toISOString().replace('Z', '000+00:00') })
    past.unshift(said)
    return said
  }
  const marked = () => Number(sql("SELECT count(*) FROM imp.channels WHERE guild_id = '2' AND archived_to IS NOT NULL"))
  await until(() => stuck, 15_000)
  dispatch('MESSAGE_CREATE', live('said during the first read'))
  await until(() => kept() === 101, 5_000)
  check('a read cut short is not marked as done', marked() === 0)
  check('and imp is told its history has gaps, only in that server', (await use('20', 'discord_search', { query: 'ancient' })).seen.includes('still reading the old messages of #general') && !(await use('10', 'discord_search', { query: 'ancient' })).seen.includes('<reading>'))
  const [before] = sockets
  kill()
  live('said while imp was down')
  let arrived = false
  paging = () => {
    if (!arrived) dispatch('MESSAGE_CREATE', live('said during the second read'))
    arrived = true
  }
  await until(() => !sockets.has(before) && marked() === 4, 30_000)
  check('a restart reads everything from the start, threads too', arrived && kept() === 166 && sql("SELECT count(*) FROM imp.messages WHERE content LIKE 'ancient%'") === '11')

  paging = null
  pages.length = 0
  live('said between connections')
  dispatch('READY', ready())
  for (const one of guilds) dispatch('GUILD_CREATE', one)
  await until(() => kept() === 167 && pages.includes('22'), 15_000)
  await wait(500)
  check('after that only what was missed is read: ' + pages, pages.filter((id) => id === '20').length === 1 && !pages.includes('26') && !pages.includes('27'))

  check('it knows its maintainer by name where they aren\'t a member', /maintainer=\\*"Owner/.test((await use('20', 'discord_search', { query: 'x' })).seen))
  const calls = asks.length
  opens(added.channels[1], true)
  const unheard = message(idAt(0), '22', alex, '<@900> hello?')
  dispatch('MESSAGE_CREATE', unheard)
  await until(() => reacted.some((one) => one.includes('/22/messages/' + unheard.id + '/reactions/🔇')), 5_000)
  await wait(500)
  check('where it can\'t post, it shows that and makes no model call', asks.length === calls && count('turns') > 0 && !sql("SELECT 1 FROM imp.turns WHERE request_id = '" + unheard.id + "'"))
  opens(added.channels[1], false)

  const hide = { id: '2', type: 0, allow: '0', deny: VIEW.toString() }
  const staff = channel('23', 'staff', [hide], '2')
  added.channels = [...added.channels, staff]
  dispatch('CHANNEL_CREATE', staff)
  say('23', 30.5 * day, 'zebra plans')
  pages.length = 0
  await wait(500)
  const closed = !pages.length
  staff.permission_overwrites = []
  dispatch('CHANNEL_UPDATE', staff)
  await until(() => sql("SELECT count(*) FROM imp.messages WHERE content = 'zebra plans'") === '1' && marked() === 5, 5_000)
  check('a channel opened to imp later is read then, and only it: ' + pages, closed && pages.join() === '23')
  staff.permission_overwrites = [hide]
  dispatch('CHANNEL_UPDATE', staff)

  canary = 'walrus'
  const url = (await use('20', 'publish', { folder: 'toy', name: 'toy' })).posts.at(-1).components[0].components[0].url
  await use('20', 'server_store', { action: 'set', key: 'scores', value: 'walrus' })
  check('and imp works there', (await page(url)).body.includes('walrus') && count('store') === 1)

  dispatch('GUILD_DELETE', { id: '2', unavailable: true })
  await wait(500)
  dispatch('GUILD_CREATE', added)
  await wait(500)
  check('an outage changes nothing', direct().length === 1 && (await use('20', 'server_store', { action: 'get', key: 'scores' })).result.includes('walrus'))

  guilds.pop()
  dispatch('READY', ready())
  await until(() => direct().length === 2, 5_000)
  const [, gone] = direct()
  check('a removal while away is noticed: its pages go, its data waits', button(gone) === 'forget:2' && (await page(url)).status === 404 && count('store') === 1)
  dispatch('GUILD_CREATE', guild)
  guilds.push(added)
  dispatch('GUILD_CREATE', added)
  await wait(500)
  check('added back in time, it goes on', (await page(url)).status === 200 && (await use('20', 'server_store', { action: 'get', key: 'scores' })).result.includes('walrus'))
  check('restarts, reconnects and coming back say no hello', hellos().length === 1)
  check('and the old button deletes nothing', (await press(owner, gone)).type === 4 && count('store') === 1)

  const emptied = () => {
    const left = [['messages'], ['channels'], ['sessions'], ['turns'], ['store'], ['imprints', 'guild'], ['imprint_servers', 'guild']].filter((table) => count(...table)).join()
    check('leaves nothing: ' + left, !left && sql("SELECT count(*) FROM workspaces.nanocode_workspace_heads WHERE workspace LIKE '/imp/2_/%'") === '0')
    check('nor its log lines, but that it was deleted', sql("SELECT string_agg(DISTINCT event, ' ') FROM imp.events WHERE line->>'guild' = '2' AND event NOT IN ('server.asked', 'server.forgotten')") === 'server.deleted')
  }
  await use('10', 'server_store', { action: 'set', key: 'scores', value: 'heron' })
  const firsts = () => sql("SELECT (SELECT count(*) FROM imp.messages WHERE guild_id = '1') || ' ' || (SELECT count(*) FROM imp.sessions WHERE guild_id = '1') || ' ' || (SELECT count(*) FROM imp.store WHERE guild_id = '1')")
  const others = firsts()
  dispatch('GUILD_DELETE', { id: '2' })
  await until(() => direct().length === 3, 5_000)
  guilds.pop()
  // Seven days end in 35 seconds, with a restart before then and a look at what is due every 30.
  const due = Date.now() + 35_000
  sql('UPDATE imp.servers SET removed_at = ' + (due - 7 * day) + " WHERE guild_id = '2'")
  const [last] = sockets
  kill()
  await until(() => !sockets.has(last) && sockets.size, 30_000)
  await until(() => Date.now() > due - 500, 40_000)
  check('until 7 days are over its data stays, through a restart', sql("SELECT removed_at FROM imp.servers WHERE guild_id = '2'") === String(due - 7 * day) && count('store') === 1 && kept() > 0)
  await until(() => !count('servers'), 40_000)
  check('then it goes with nobody pressing anything', Date.now() >= due && direct().length === 3)
  emptied()
  check('and the first server keeps everything', firsts() === others && (await use('10', 'server_store', { action: 'get', key: 'scores' })).result.includes('heron'))

  guilds.push(added)
  dispatch('GUILD_CREATE', added)
  await until(() => direct().length === 4 && approvals() === 'f', 5_000)
  check('a new invite asks again', button(direct()[3]) === 'approve:2')
  check('and is approved again', (await press(owner, direct()[3])).type === 7)
  await until(() => marked() === 4, 30_000)
  await use('20', 'server_store', { action: 'set', key: 'scores', value: 'walrus' })
  const face = /walrus_face:(\d+)/.exec((await use('20', 'discord_emoji', { name: 'walrus_face', path: 'face.png' })).result)[1]
  dispatch('GUILD_DELETE', { id: '2' })
  await until(() => direct().length === 5, 5_000)
  // Its deletion is held up for 2 seconds, and imp is added back meanwhile.
  const holding = spawn('psql', [process.env.DATABASE_URL, '-qc', "BEGIN; SELECT 1 FROM imp.store WHERE guild_id = '2' FOR UPDATE; SELECT pg_sleep(2); COMMIT"], { stdio: 'ignore' })
  await wait(500)
  check('deleting now', (await press(owner, direct()[4])).type === 7)
  await wait(300)
  check('takes a moment', holding.exitCode === null && count('store') === 1)
  dispatch('GUILD_CREATE', added)
  await until(() => direct().length === 6 && approvals() === 'f', 15_000)
  check('added back during its deletion, it is a new server that waits for approval', button(direct()[5]) === 'approve:2' && approvals() === 'f')
  check('its emoji is gone from Discord too', deleted.includes(face))
  emptied()
  out({ done: true })
  process.exit(0)
}

// MODE=turns: who a running turn listens to, blank web searches, and models that can't use tools.
let blanks = 0
let listing = [{ id: 'vendor/tools', supported_parameters: ['tools'] }, { id: 'vendor/plain', supported_parameters: ['stop'] }]
async function turns(dispatch) {
  const sql = (query) => execFileSync('psql', [process.env.DATABASE_URL, '-v', 'ON_ERROR_STOP=1', '-Atqc', query]).toString().trim()
  const replies = (id) => sent.filter((payload) => payload.message_reference?.message_id === id).length
  const status = (id) => sql("SELECT status FROM imp.turns WHERE request_id = '" + id + "'")
  const under = (id) => ({ type: 19, message_reference: { message_id: id, channel_id: '10', guild_id: '1' }, referenced_message: byId.get(id) })

  dispatch('MESSAGE_CREATE', message('3001', '10', alex, '<@900> a long question'))
  await wait(500)
  dispatch('MESSAGE_CREATE', message('3002', '10', sam, '<@900> a different question', under('3001')))
  dispatch('MESSAGE_CREATE', message('3003', '10', alex, '<@900> one more thing', under('3001')))
  await until(() => replies('3001') && replies('3002'), 20_000)
  await wait(500)
  check('two people in one chain each get one reply under their own message', replies('3001') === 1 && replies('3002') === 1 && status('3002') === 'delivered')
  check('and the first one\'s follow-up joins their turn', replies('3003') === 0 && status('3003') === 'steered')

  dispatch('MESSAGE_CREATE', message('3020', '10', alex, '<@900> long private one'))
  await until(() => status('3020') === 'delivered', 20_000)
  const later = sent.filter((payload) => payload.channel_id === '10' && !payload.message_reference).at(-1).id
  dispatch('MESSAGE_CREATE', message('3021', '10', alex, '<@900> and then', under(later)))
  await until(() => status('3021') === 'delivered', 20_000)
  check('replying to the second message of a long reply stays in its conversation', sql("SELECT thread_id FROM imp.turns WHERE request_id = '3021'") === '3020')

  const searches = () => asks.filter((ask) => !ask.stream).length
  blanks = 1
  let before = searches()
  check('a blank search is asked again', (await use('10', 'web_search', { query: 'birds' })).result.includes('heron') && searches() === before + 2)
  blanks = 2
  before = searches()
  check('twice blank, it says so', (await use('10', 'web_search', { query: 'birds' })).result.includes('returned no text') && searches() === before + 2)
  const ended = (event) => sql("SELECT coalesce(string_agg(line->'ended'->>'reason', ','), '') FROM imp.events WHERE event = '" + event + "'")
  await until(() => ended('llm.blank'), 5_000)
  check('and the log keeps why each one ended', ended('web_search.blank') === 'max_tokens,max_tokens' && ended('llm.blank') === 'max_tokens')

  check('every reply\'s model calls are kept with its server, chain and tokens',
    sql("SELECT string_agg(DISTINCT concat_ws(' ', request_id, guild_id, channel_id, thread_id, input, output), ', ') FROM imp.spend WHERE kind = 'reply' AND request_id LIKE '300_'") === '3001 1 10 3001 10 5, 3002 1 10 3001 10 5')
  check('so is every search, the blank ones too', sql("SELECT count(*) FROM imp.spend WHERE kind = 'web_search'") === String(searches()))
  check('a model without a listed price costs an unknown amount', sql('SELECT count(*) > 0 AND count(usd) = 0 FROM imp.spend') === 't')

  const history = (await use('10', 'discord_ask', { question: 'who saw a bird?', channel: '10' })).result
  check('a long answer about history is cut to what imp can read at once, and says so', history.includes('[cut off here]') && history.includes('https://discord.com/channels/1/') && history.length < 30_000)
  const busy = (await use('10', 'discord_ask', { question: 'who saw a bird on a busy day?', channel: '10' })).result
  await until(() => ended('ask.cut'), 5_000)
  check('notes whose reader ran out of room say so, and the log keeps why', busy.includes('A heron.') && busy.includes('[cut off here]') && ended('ask.cut') === 'max_tokens')

  const saved = () => sql("SELECT value FROM imp.settings WHERE key = 'model'")
  const choose = async (model) => (await use('10', 'switch_model', { action: 'switch', model }, owner)).result
  check('a model without tools is refused', (await choose('vendor/plain')).includes('support tools') && !saved())
  const known = listing
  listing = null
  check('and so is one that can\'t be looked up', (await choose('vendor/tools')).includes('without models') && !saved())
  listing = known

  const main = asks.at(-1).model
  listing.push({ id: sql('SELECT DISTINCT model FROM imp.spend'), supported_parameters: ['tools'], pricing: { prompt: '0.001', completion: '0.002' } })
  sql("INSERT INTO imp.settings (key, value) VALUES ('model', 'vendor/plain')")
  const [socket] = sockets
  process.kill(Number(readFileSync(process.env.IMP_PID)))
  // Asked to stop while idle, it does so at once.
  await until(() => !sockets.has(socket), 3_000)
  await until(() => sockets.size, 30_000)
  await wait(1000)
  await use('10', 'web_search', { query: 'birds' })
  check('saved anyway, it gives way to the default at startup', asks.at(-1).model === main)
  check('a listed price is worked out from the tokens', sql("SELECT DISTINCT basis || ' ' || round(usd::numeric, 4) FROM imp.spend WHERE usd IS NOT NULL") === 'list 0.0200')

  // Killed once the first of a turn's two answers is in, imp picks the turn up again with that one already counted.
  const calls = () => Number(sql("SELECT count(*) FROM imp.spend WHERE request_id = '3010'"))
  planned = null
  dispatchAll('MESSAGE_CREATE', message('3010', '10', alex, '<@900> set a reminder'))
  await until(() => calls() === 1, 10_000)
  process.kill(Number(readFileSync(process.env.IMP_PID)), 'SIGKILL')
  await until(() => status('3010') === 'delivered', 60_000)
  check('a turn cut off by a restart keeps what it had paid for', calls() === 2 && sql("SELECT round(sum(usd)::numeric, 4) FROM imp.spend WHERE request_id = '3010'") === '0.0400')

  // Asked to stop halfway through a turn, imp finishes it first.
  const callsOf = (id) => Number(sql("SELECT count(*) FROM imp.spend WHERE request_id = '" + id + "'"))
  const [stopped] = sockets
  dispatchAll('MESSAGE_CREATE', message('3011', '10', alex, '<@900> set a reminder'))
  await until(() => callsOf('3011') === 1, 10_000)
  process.kill(Number(readFileSync(process.env.IMP_PID)))
  await until(() => !sockets.has(stopped), 30_000)
  check('asked to stop mid-turn, it answers and then stops', status('3011') === 'delivered' && callsOf('3011') === 2 && replies('3011') === 1)
  await until(() => sockets.size, 30_000)
  await wait(1000)

  const other = main === 'claude-opus-5-5' ? 'claude-sonnet-5-5' : 'claude-opus-5-5'
  const both = (await use('10', 'switch_model', { action: 'switch', model: other }, owner)).id
  // The turn after the restart switches back, which restarts imp once more.
  planned = ['switch_model', { action: 'switch', model: main }]
  await until(() => status(both + '~m' + both) === 'delivered', 40_000)
  check('after a switch the new model answers the message', replies(both) === 2 && asks.at(-1).model === other && saved() === main)
  const [again] = sockets
  await until(() => sockets.size && !sockets.has(again), 30_000)
  await wait(2_000)
  check('once, even when that switches again', replies(both) === 2 && sql("SELECT count(*) FROM imp.turns WHERE request_id LIKE '" + both + "%'") === '2')
  check('and each turn\'s model calls are kept once',
    sql("SELECT string_agg(request_id || ' ' || calls, ', ' ORDER BY request_id) FROM (SELECT request_id, count(*) AS calls FROM imp.spend WHERE request_id LIKE '" + both + "%' GROUP BY 1) AS kept") === both + ' 2, ' + both + '~m' + both + ' 2')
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
