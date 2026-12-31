import { loadConfig } from './lib/codex-config.mjs'
import { disableDot, enrollDot } from './lib/dot-member.mjs'

const [action, existingId] = process.argv.slice(2)
const cfg = loadConfig()
if (action === 'enroll') {
  const id = await enrollDot(cfg, existingId)
  console.log('Personal Dot registered in lobby:', id)
} else if (action === 'disable') {
  disableDot(cfg, existingId)
  console.log('Direct Dot delivery disabled:', existingId)
} else {
  throw Error('Usage: node dot.mjs enroll [existing-remote-member-id] | disable <member-id>')
}
