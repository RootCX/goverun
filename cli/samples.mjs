import { lstatSync, readFileSync, realpathSync } from 'node:fs'
import { sep } from 'node:path'

// A private development link can carry a small synthetic starter dataset.
// Never discover files in a checkout or fetch example rows from the source.
export function loadSamples(project, filename, contract) {
  const stat = lstatSync(filename)
  if (!stat.isFile() || stat.size > 65536 || realpathSync(filename).startsWith(realpathSync(project) + sep))
    throw new Error('Provide a regular synthetic JSON file outside the project, up to 64 KiB.')
  let samples
  try { samples = JSON.parse(readFileSync(filename, 'utf8')) }
  catch { throw new Error('Invalid local sample JSON.') }
  validateSamples(samples, contract)
  console.log('Prepared synthetic data for the first local deployment only.')
  return samples
}

export function validateSamples(samples, {version, tables}) {
  if (version !== 2 || !samples || typeof samples !== 'object' || Array.isArray(samples) || !Object.keys(samples).length)
    throw new Error('Use an object of synthetic row arrays for a version 2 policy.')
  let identity = false
  for (const [name, rows] of Object.entries(samples)) {
    const table = tables[name]
    const mapped = table?.scope === 'mapped' && table.owner === 'id'
    if (mapped && table.provision)
      throw new Error('Automatic profiles must start empty. Link the development database again without a profile sample.')
    if ((!mapped && table?.scope !== 'shared') || table.protectedRead)
      throw new Error('Samples require ordinary read-only catalogs or mapped identity tables.')
    if (!Array.isArray(rows) || rows.length < 1 || rows.length > 20)
      throw new Error('Supply 1 to 20 synthetic rows per table.')
    const allowed = new Set(['id', ...(table.select ?? []), ...(table.importOnly ?? [])])
    const ids = new Set()
    for (const row of rows) {
      if (!row || typeof row !== 'object' || Array.isArray(row) || row.id == null || ids.has(row.id)
          || Object.keys(row).some(k => !allowed.has(k))
          || table.columns.some(c => c.required && c.default === null && row[c.name] == null))
        throw new Error(name + ': provide distinct IDs and required fields using only readable or importOnly columns.')
      ids.add(row.id)
    }
    if (mapped) {
      if (identity || rows.length !== 1 || !Number.isSafeInteger(rows[0].id) || rows[0].id < 1)
        throw new Error('Supply a single synthetic identity with a positive integer ID for the local developer.')
      identity = true
    }
  }
}
