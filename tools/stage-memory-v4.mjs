import assert from 'node:assert/strict'
import { cp, mkdir, realpath, writeFile } from 'node:fs/promises'
import { join, relative, resolve, isAbsolute } from 'node:path'
import { backup, DatabaseSync } from 'node:sqlite'
import { EMOTION_TABLES } from '../backend/memory/service/lib/emotion2/store.mjs'

const [sourceArg, outputArg] = process.argv.slice(2)
assert.ok(sourceArg && outputArg, 'Usage: node tools/stage-memory-v4.mjs <3.0 data directory> <new output directory>')
const source = await realpath(sourceArg)
const output = resolve(outputArg)
const outParent = await realpath(resolve(output, '..'))
const fromSource = relative(source, outParent)
assert.ok(fromSource === '..' || fromSource.startsWith('..\\') || fromSource.startsWith('../') || isAbsolute(fromSource),
  'The destination must be outside the source data directory')
await mkdir(output)

async function copyDatabase(input, target) {
  const db = new DatabaseSync(input, { readOnly: true })
  try {
    db.exec('PRAGMA busy_timeout = 5000')
    await backup(db, target)
  } finally {
    db.close()
  }
  const copied = new DatabaseSync(target, { readOnly: true })
  try {
    assert.equal(copied.prepare('PRAGMA quick_check').get().quick_check, 'ok')
  } finally {
    copied.close()
  }
}

const snapshots = join(output, 'snapshots')
const staged = join(output, 'memory')
await mkdir(snapshots)
await mkdir(join(staged, 'agents'), { recursive: true })
await mkdir(join(staged, 'emotion'))

for (const file of ['mem.db', 'agent.db', 'user.db', 'handover.db']) {
  await copyDatabase(join(source, file), join(snapshots, file))
}
await copyDatabase(join(snapshots, 'mem.db'), join(staged, 'mem.db'))
await copyDatabase(join(snapshots, 'agent.db'), join(staged, 'agents', 'fish.db'))
await copyDatabase(join(snapshots, 'user.db'), join(staged, 'user.db'))
for (const dir of ['attachments', 'aliases']) {
  await cp(join(source, dir), join(staged, dir), { recursive: true, errorOnExist: true, force: false })
}

const db = new DatabaseSync(join(staged, 'mem.db'))
const emotion = new DatabaseSync(join(staged, 'emotion', 'fish.db'))
const report = { source, staged, items: 0, emotion: {}, handover: 'snapshot-only: ownership review required' }
try {
  const sourceCounts = db.prepare('SELECT source, count(*) AS count FROM items GROUP BY source ORDER BY source').all()
  const fields = db.prepare('PRAGMA table_info(items)').all().map((c) => c.name)
  for (const key of ['author_id', 'author_name']) {
    if (!fields.includes(key)) db.exec(`ALTER TABLE items ADD COLUMN ${key} TEXT`)
  }
  db.prepare('UPDATE items SET author_id = ?, author_name = ?').run('fish', '维护 Agent')
  assert.deepEqual(db.prepare('SELECT source, count(*) AS count FROM items GROUP BY source ORDER BY source').all(), sourceCounts)
  report.items = sourceCounts.reduce((sum, row) => sum + row.count, 0)
  assert.equal(db.prepare('SELECT count(*) AS count FROM items WHERE author_id = ? AND author_name = ?')
    .get('fish', '维护 Agent').count, report.items)

  emotion.prepare('ATTACH DATABASE ? AS legacy').run(join(snapshots, 'mem.db'))
  emotion.exec('BEGIN')
  for (const table of EMOTION_TABLES) {
    const schema = emotion.prepare('SELECT sql FROM legacy.sqlite_schema WHERE type = ? AND name = ?').get('table', table)
    if (!schema) continue
    emotion.exec(schema.sql)
    emotion.exec(`INSERT INTO main."${table}" SELECT * FROM legacy."${table}"`)
    const count = (database) => emotion.prepare(`SELECT count(*) AS count FROM ${database}."${table}"`).get().count
    assert.equal(count('main'), count('legacy'))
    report.emotion[table] = count('main')
  }
  emotion.exec('COMMIT')
} finally {
  emotion.close()
  db.close()
}
await writeFile(join(output, 'report.json'), JSON.stringify(report, null, 2) + '\n', { flag: 'wx' })
console.log(JSON.stringify(report, null, 2))
