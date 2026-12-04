import * as sqlite from 'node:sqlite'

export type StoredMessage = {
  attachments: readonly Attachment[]
  authorId: string
  authorName: string
  bot: boolean
  channelId: string
  content: string
  createdAt: number
  guildId: string | null
  id: string
  replyTo: string | null
}

export type Attachment = { name: string; size: number; type: string | null; url: string }

export type SearchFilter = {
  after?: number | undefined
  authorIds?: readonly string[] | undefined
  before?: number | undefined
  channelIds: readonly string[]
  limit: number
  query?: string | undefined
}

export type TurnStatus = 'delivered' | 'pending' | 'steered'

export type Db = ReturnType<typeof open>

const schema = `
CREATE TABLE IF NOT EXISTS messages (
  id TEXT PRIMARY KEY,
  guild_id TEXT,
  channel_id TEXT NOT NULL,
  author_id TEXT NOT NULL,
  author_name TEXT NOT NULL,
  bot INTEGER NOT NULL,
  content TEXT NOT NULL,
  attachments TEXT NOT NULL,
  reply_to TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS messages_channel ON messages (channel_id, created_at);
CREATE INDEX IF NOT EXISTS messages_author ON messages (author_id, created_at);
CREATE VIRTUAL TABLE IF NOT EXISTS messages_fts USING fts5 (
  content, author_name, content = 'messages', content_rowid = 'rowid', tokenize = 'porter unicode61'
);
CREATE TRIGGER IF NOT EXISTS messages_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts (rowid, content, author_name) VALUES (new.rowid, new.content, new.author_name);
END;
CREATE TRIGGER IF NOT EXISTS messages_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts (messages_fts, rowid, content, author_name) VALUES ('delete', old.rowid, old.content, old.author_name);
END;
CREATE TRIGGER IF NOT EXISTS messages_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts (messages_fts, rowid, content, author_name) VALUES ('delete', old.rowid, old.content, old.author_name);
  INSERT INTO messages_fts (rowid, content, author_name) VALUES (new.rowid, new.content, new.author_name);
END;
CREATE TABLE IF NOT EXISTS sessions (
  channel_id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL,
  seen_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS turns (
  request_id TEXT PRIMARY KEY,
  channel_id TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS turns_pending ON turns (status, channel_id);
`

type Row = Record<string, sqlite.SQLOutputValue>

export function open(file: string) {
  const db = new sqlite.DatabaseSync(file)
  db.exec('PRAGMA journal_mode = WAL')
  db.exec('PRAGMA busy_timeout = 10000')
  db.exec('PRAGMA synchronous = NORMAL')
  db.exec(schema)

  const upsert = db.prepare(`
    INSERT INTO messages (id, guild_id, channel_id, author_id, author_name, bot, content, attachments, reply_to, created_at)
    VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    ON CONFLICT (id) DO UPDATE SET content = excluded.content, attachments = excluded.attachments, author_name = excluded.author_name
  `)

  return {
    close: () => db.close(),

    saveMessage(message: StoredMessage) {
      upsert.run(
        message.id,
        message.guildId,
        message.channelId,
        message.authorId,
        message.authorName,
        message.bot ? 1 : 0,
        message.content,
        JSON.stringify(message.attachments),
        message.replyTo,
        message.createdAt,
      )
    },

    deleteMessage(id: string) {
      db.prepare('DELETE FROM messages WHERE id = ?').run(id)
    },

    message(id: string): StoredMessage | null {
      const row = db.prepare('SELECT * FROM messages WHERE id = ?').get(id) as Row | undefined
      return row ? toMessage(row) : null
    },

    oldest(channelId: string): StoredMessage | null {
      const row = db
        .prepare('SELECT * FROM messages WHERE channel_id = ? ORDER BY created_at ASC LIMIT 1')
        .get(channelId) as Row | undefined
      return row ? toMessage(row) : null
    },

    recent(options: { after?: number; before?: number; channelId: string; limit: number }): StoredMessage[] {
      const rows = db
        .prepare(
          `SELECT * FROM messages WHERE channel_id = ? AND created_at > ? AND created_at < ?
           ORDER BY created_at DESC LIMIT ?`,
        )
        .all(options.channelId, options.after ?? -1, options.before ?? Number.MAX_SAFE_INTEGER, options.limit) as Row[]
      return rows.map(toMessage).reverse()
    },

    search(filter: SearchFilter): (StoredMessage & { snippet: string })[] {
      if (filter.channelIds.length === 0) return []

      const where = ['m.channel_id IN (' + filter.channelIds.map(() => '?').join(', ') + ')']
      const values: sqlite.SQLInputValue[] = [...filter.channelIds]
      if (filter.authorIds?.length) {
        where.push('m.author_id IN (' + filter.authorIds.map(() => '?').join(', ') + ')')
        values.push(...filter.authorIds)
      }
      if (filter.after !== undefined) {
        where.push('m.created_at > ?')
        values.push(filter.after)
      }
      if (filter.before !== undefined) {
        where.push('m.created_at < ?')
        values.push(filter.before)
      }

      if (!filter.query) {
        const rows = db
          .prepare(
            'SELECT m.*, m.content AS snippet FROM messages m WHERE ' + where.join(' AND ') + ' ORDER BY m.created_at DESC LIMIT ?',
          )
          .all(...values, filter.limit) as Row[]
        return rows.map((row) => ({ ...toMessage(row), snippet: String(row.snippet) }))
      }

      const rows = db
        .prepare(
          `SELECT m.*, snippet(messages_fts, 0, '**', '**', '…', 48) AS snippet
           FROM messages_fts JOIN messages m ON m.rowid = messages_fts.rowid
           WHERE messages_fts MATCH ? AND ` + where.join(' AND ') + ' ORDER BY bm25(messages_fts) LIMIT ?',
        )
        .all(ftsQuery(filter.query), ...values, filter.limit) as Row[]
      return rows.map((row) => ({ ...toMessage(row), snippet: String(row.snippet) }))
    },

    session(channelId: string): { seenAt: number; sessionId: string } | null {
      const row = db.prepare('SELECT session_id, seen_at FROM sessions WHERE channel_id = ?').get(channelId) as Row | undefined
      return row ? { seenAt: Number(row.seen_at), sessionId: String(row.session_id) } : null
    },

    saveSession(channelId: string, sessionId: string, seenAt: number) {
      db.prepare(
        'INSERT INTO sessions (channel_id, session_id, seen_at) VALUES (?, ?, ?) ON CONFLICT (channel_id) DO UPDATE SET seen_at = excluded.seen_at',
      ).run(channelId, sessionId, seenAt)
    },

    saveTurn(requestId: string, channelId: string, status: TurnStatus) {
      db.prepare(
        'INSERT INTO turns (request_id, channel_id, status, created_at) VALUES (?, ?, ?, ?) ON CONFLICT (request_id) DO UPDATE SET status = excluded.status',
      ).run(requestId, channelId, status, Date.now())
    },

    turnStatus(requestId: string): TurnStatus | null {
      const row = db.prepare('SELECT status FROM turns WHERE request_id = ?').get(requestId) as Row | undefined
      return row ? (String(row.status) as TurnStatus) : null
    },

    pendingTurns(): { channelId: string; requestId: string }[] {
      const rows = db.prepare("SELECT request_id, channel_id FROM turns WHERE status = 'pending' ORDER BY created_at").all() as Row[]
      return rows.map((row) => ({ channelId: String(row.channel_id), requestId: String(row.request_id) }))
    },
  }
}

export function ftsQuery(query: string): string {
  const terms = query.match(/"[^"]+"|[\p{L}\p{N}_'-]+/gu) ?? []
  return terms
    .map((term) => (term.startsWith('"') ? term : '"' + term.replaceAll('"', '') + '"'))
    .join(' OR ')
}

function toMessage(row: Row): StoredMessage {
  return {
    attachments: JSON.parse(String(row.attachments)) as Attachment[],
    authorId: String(row.author_id),
    authorName: String(row.author_name),
    bot: row.bot === 1,
    channelId: String(row.channel_id),
    content: String(row.content),
    createdAt: Number(row.created_at),
    guildId: row.guild_id === null ? null : String(row.guild_id),
    id: String(row.id),
    replyTo: row.reply_to === null ? null : String(row.reply_to),
  }
}
