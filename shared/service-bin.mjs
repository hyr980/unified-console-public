import { statSync } from 'node:fs'
import { join } from 'node:path'

export function resolveServiceBin(root, service) {
  const name = process.platform === 'win32' ? service + '.exe' : service
  return [
    join(root, 'bin', name),
    join(root, 'rust', 'target', 'release', name),
    join(root, 'rust', 'target', 'debug', name),
  ].find((path) => statSync(path, { throwIfNoEntry: false })?.isFile())
}
