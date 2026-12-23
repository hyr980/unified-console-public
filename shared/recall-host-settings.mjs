// Runtime-only member overrides; tracked host templates remain unchanged.
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

export function memberRecallEnabled(dataRoot, agentId, legacyEnabled = false) {
  if (!dataRoot || !agentId) return Boolean(legacyEnabled)
  try {
    const doc = JSON.parse(readFileSync(join(dataRoot, 'memory', 'recall-host-settings.json'), 'utf8'))
    if (doc?.version !== 1 || !doc.members || Array.isArray(doc.members) || typeof doc.members !== 'object') return false
    const id = String(agentId).trim().toLowerCase()
    if (Object.prototype.hasOwnProperty.call(doc.members, id)) return doc.members[id] === true
    return Boolean(legacyEnabled)
  } catch (err) {
    return err?.code === 'ENOENT' ? Boolean(legacyEnabled) : false
  }
}
