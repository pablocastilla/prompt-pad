import { DatabaseSync, type SQLInputValue } from 'node:sqlite';
import * as fs from 'node:fs';
import * as path from 'node:path';

export type { SQLInputValue };
export { DatabaseSync };

/**
 * Opens a SQLite database via Node 22's built-in `node:sqlite`, creating parent
 * directories when needed.
 */
export function openSqliteDb(dbPath: string): DatabaseSync {
  fs.mkdirSync(path.dirname(dbPath), { recursive: true });
  return new DatabaseSync(dbPath);
}

/**
 * Executes a SQL statement (DDL or parameterized DML) on `dbPath` and closes it.
 */
export function execSql(
  dbPath: string,
  statement: string,
  parameters: SQLInputValue[] = [],
): void {
  const db = openSqliteDb(dbPath);
  try {
    if (parameters.length > 0) {
      db.prepare(statement).run(...parameters);
    } else {
      db.exec(statement);
    }
  } finally {
    db.close();
  }
}

/**
 * Runs a SELECT query against `dbPath` and returns all rows.
 */
export function queryAll<T = Record<string, unknown>>(
  dbPath: string,
  statement: string,
  parameters: SQLInputValue[] = [],
): T[] {
  const db = openSqliteDb(dbPath);
  try {
    return db.prepare(statement).all(...parameters) as T[];
  } finally {
    db.close();
  }
}

/**
 * Initializes the OpenCode SQLite schema (WAL mode) at `dbPath`.
 */
export function initOpenCodeSchema(dbPath: string): void {
  execSql(
    dbPath,
    `
    PRAGMA journal_mode = WAL;
    CREATE TABLE IF NOT EXISTS session (
      id TEXT PRIMARY KEY,
      title TEXT,
      directory TEXT,
      parent_id TEXT,
      time_created INTEGER,
      time_updated INTEGER,
      time_archived INTEGER
    );
    CREATE TABLE IF NOT EXISTS message (
      id TEXT PRIMARY KEY,
      session_id TEXT,
      time_created INTEGER,
      time_updated INTEGER,
      data TEXT
    );
    CREATE TABLE IF NOT EXISTS part (
      id TEXT PRIMARY KEY,
      message_id TEXT,
      session_id TEXT,
      time_created INTEGER,
      time_updated INTEGER,
      data TEXT
    );
    CREATE INDEX IF NOT EXISTS message_session_time_created_id_idx
      ON message(session_id, time_created, id);
    CREATE INDEX IF NOT EXISTS part_message_id_id_idx
      ON part(message_id, id);
    `,
  );
}

export interface AntigravitySeedConversation {
  id: string;
  title: string;
  ageMinutes: number;
  marked?: boolean;
  status?: string;
  payloadMarker?: boolean;
  parent?: string;
  agent?: string;
  markerBlob?: boolean;
}

/**
 * Seeds an Antigravity `conversation_summaries.db` and per-conversation
 * `conversations/<id>.db` files under `storeDir` (mirrors IDE and CLI layouts).
 */
export function seedAntigravityStore(
  storeDir: string,
  conversations: AntigravitySeedConversation[],
): void {
  fs.mkdirSync(storeDir, { recursive: true });
  const db = openSqliteDb(path.join(storeDir, 'conversation_summaries.db'));
  try {
    db.exec(`
      CREATE TABLE IF NOT EXISTS conversation_summaries (
        conversation_id text,
        title text NOT NULL DEFAULT "",
        preview text NOT NULL DEFAULT "",
        step_count integer NOT NULL DEFAULT 0,
        last_modified_time datetime NOT NULL,
        workspace_uris text NOT NULL,
        status text NOT NULL DEFAULT "",
        source text NOT NULL DEFAULT "",
        project_id text NOT NULL DEFAULT "",
        agent_name text NOT NULL DEFAULT "",
        parent_conversation_id text NOT NULL DEFAULT "",
        nesting_depth integer NOT NULL DEFAULT 0,
        not_fully_idle numeric NOT NULL DEFAULT false,
        killed numeric NOT NULL DEFAULT false
      );
    `);

    const convDir = path.join(storeDir, 'conversations');
    fs.mkdirSync(convDir, { recursive: true });

    const insertSummary = db.prepare(`
      INSERT INTO conversation_summaries (
        conversation_id, title, preview, step_count, last_modified_time,
        workspace_uris, status, source, agent_name, parent_conversation_id,
        nesting_depth, not_fully_idle, killed
      ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
    `);

    for (const conversation of conversations) {
      const stamp = new Date(Date.now() - conversation.ageMinutes * 60_000)
        .toISOString()
        .replace('T', ' ')
        .replace(/(\.\d{3})Z/, '$1000+00:00');
      const status =
        conversation.status ??
        (conversation.ageMinutes === 0
          ? 'CASCADE_RUN_STATUS_RUNNING'
          : 'CASCADE_RUN_STATUS_IDLE');
      const notFullyIdle = status === 'CASCADE_RUN_STATUS_RUNNING' ? 1 : 0;

      insertSummary.run(
        conversation.id,
        conversation.title,
        conversation.title,
        3,
        stamp,
        JSON.stringify(['file:///c%3A/projects/demo']),
        status,
        '',
        conversation.agent || '',
        conversation.parent || '',
        conversation.parent ? 1 : 0,
        notFullyIdle,
        0,
      );

      const convDbPath = path.join(convDir, `${conversation.id}.db`);
      const conv = openSqliteDb(convDbPath);
      try {
        conv.exec(`
          CREATE TABLE IF NOT EXISTS trajectory_meta (
            trajectory_id text,
            cascade_id text,
            trajectory_type integer,
            source integer
          );
          CREATE TABLE IF NOT EXISTS steps (
            idx integer PRIMARY KEY,
            step_type integer NOT NULL DEFAULT 0,
            status integer NOT NULL DEFAULT 0,
            has_subtrajectory numeric NOT NULL DEFAULT false,
            metadata blob,
            error_details blob,
            permissions blob,
            task_details blob,
            render_info blob,
            step_payload blob,
            step_format integer NOT NULL DEFAULT 0
          );
          CREATE TABLE IF NOT EXISTS trajectory_metadata_blob (
            id text PRIMARY KEY,
            data blob
          );
        `);

        if (conversation.marked) {
          const marker = JSON.stringify({
            AbsolutePath: 'C:\\tmp\\pp-launch-1\\pp-prompt-1.txt',
            toolAction: 'Reading prompt file',
          });
          conv
            .prepare('INSERT INTO steps (idx, metadata) VALUES (?, ?)')
            .run(2, new Uint8Array(Buffer.from(marker, 'utf8')));
        } else if (conversation.markerBlob) {
          conv
            .prepare('INSERT INTO trajectory_metadata_blob (id, data) VALUES (?, ?)')
            .run(
              'mirror',
              new Uint8Array(
                Buffer.from(
                  JSON.stringify({ prompt: 'C:\\tmp\\pp-launch-1\\pp-prompt-1.txt' }),
                  'utf8',
                ),
              ),
            );
        } else if (conversation.payloadMarker) {
          const promptPayload = new Uint8Array(
            Buffer.from(
              'Read the file at C:\\tmp\\pp-launch-2\\pp-prompt-2.txt as prompt',
              'utf8',
            ),
          );
          conv
            .prepare('INSERT INTO steps (idx, step_payload) VALUES (?, ?)')
            .run(0, promptPayload);
        }
      } finally {
        conv.close();
      }

      const convStamp = new Date(Date.now() - conversation.ageMinutes * 60_000);
      fs.utimesSync(convDbPath, convStamp, convStamp);
    }
  } finally {
    db.close();
  }
}
