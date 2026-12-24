// Build the same distribution for a private registry and for a public release.
import { execFileSync } from 'node:child_process'
import { copyFileSync, lstatSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'

const [directory, manifest] = process.argv.slice(2)
if (!directory || !manifest) throw new Error('Usage: node scripts/package-release.mjs OUT IMAGES.json')
const out = resolve(directory)
const input = JSON.parse(readFileSync(manifest, 'utf8'))
const images = {}
for (const name of ['core','sql','connector', ...(input.builder ? ['builder'] : [])]) {
  images[name] = input[name]
  if (!/^[a-z0-9][a-z0-9._:/-]+@sha256:[a-f0-9]{64}$/.test(images[name]))
    throw new Error(name + ' requires an immutable image reference')
}
process.chdir(fileURLToPath(new URL('../', import.meta.url)))
const read = file => readFileSync(file, 'utf8')
const pkg = JSON.parse(read('cli/package.json'))
if (!/^\d+\.\d+\.\d+(?:-dev\.\d+)?$/.test(pkg.version)) throw new Error('Expected a stable or development version')
const stage = mkdtempSync(join(tmpdir(), 'goverun-package-'))
mkdirSync(join(out,'npm'), { recursive: true })
const dist = join(stage, 'package')
// Copy only runtime inputs. A local checkout may also contain keys, builds or test data.
function copy(from, to) {
  if (!lstatSync(from).isFile()) throw new Error('Expected a regular file: ' + from)
  mkdirSync(dirname(to), { recursive: true })
  copyFileSync(from, to)
}
function copyFiles(source, target, files) {
  for (const file of files) copy(join(source, file), join(target, file))
}
const save = (path, data) => writeFileSync(join(dist, path), data)
try {
  mkdirSync(join(dist,'runtime/docker'), { recursive: true })
  for (const file of ['package.json','bin.mjs','project.mjs','remote.mjs','schema.mjs','source.mjs','compose-source.mjs','samples.mjs','check.mjs','trial.mjs','console.mjs','company.mjs','local.mjs','down.mjs','display.mjs','accounts.mjs','authenticator.mjs','passkeys.mjs','vendor/uqr.mjs','mounts.mjs']) copy('cli/'+file, join(dist,file))
  copyFiles('cli', dist, ['package-lock.json','platform.mjs','docker.mjs','pg-inspect.mjs','compose.mjs','guide.mjs','prompts.mjs','install.mjs','build-setup.mjs'])
  copyFiles('skills/goverun', join(dist,'skills/goverun'), ['SKILL.md', 'scripts/ready.mjs', 'agents/openai.yaml', 'references/postgresql.md', 'references/operations.md', 'references/assistants.md'])
  copy('NOTICE',join(dist,'NOTICE'))
  copy('LICENSE.md',join(dist,'LICENSE.md'))
  const docs = `https://github.com/RootCX/goverun/blob/v${pkg.version}/`
  save('README.md', read('cli/README.md').replaceAll('](../', `](${docs}`))
  for (const file of ['operator.ts','web.ts'])
    save('runtime/docker/'+file, read('docker/'+file).replaceAll('./goverun ', 'goverun '))
  copyFiles('examples/hello', join(dist,'templates/hello'), ['Dockerfile', '.dockerignore', 'server.mjs'])
  copyFiles('examples/expenses', join(dist,'templates/expenses'), ['Dockerfile', '.dockerignore', 'app.py', 'index.html', 'manifest.json'])
  const shared = ['Dockerfile', '.dockerignore', 'package.json', 'package-lock.json',
    'next.config.mjs', 'tsconfig.json', 'postcss.config.mjs', 'app/database.ts']
  copyFiles('next', join(dist,'templates/next'), [
    ...shared, 'manifest.json', 'app/Tasks.tsx', 'app/actions.ts', 'app/globals.css', 'app/layout.tsx', 'app/page.tsx'
  ])
  copy('crates/rootcx-cli/assets/onprem.py', join(dist,'operator/onprem.py'))
  for (const file of ['recovery','managed_recovery','bootstrap'])
    copy('deploy/onprem/'+file+'.py', join(dist,'operator/'+file+'.py'))
  save('runtime/images.json', JSON.stringify({sql: images.sql, core: images.core}))
  const compose = read('compose.yaml')
    .replace('    build: .\n', '')
    .replaceAll('goverun-core:local', images.core)
    .replaceAll('pull_policy: never', 'pull_policy: missing')
  if (compose.includes('build:') || compose.split(images.core).length !== 3)
    throw new Error('The local distribution must only use prebuilt server images.')
  save('runtime/compose.yaml', compose)
  const charts = {
    database: ['cluster.yaml', 'network.yaml'],
    chart: ['NOTES.txt', '_helpers.tpl', 'autoscaling.yaml', 'bootstrap.yaml', 'builds.yaml', 'builder.yaml', 'isolation.yaml', 'kata.yaml', 'openshift.yaml', 'budget.yaml', 'console.yaml', 'core.yaml', 'network.yaml',
      'postgres.yaml', 'services.yaml', 'storage.yaml', 'web.yaml'],
    workload: ['_helpers.tpl', 'app.yaml']
  }
  for (const [source, templates] of Object.entries(charts)) {
    const dir = join('deploy/onprem', source === 'database' ? 'chart/charts/goverun-database' : source)
    // Keep an explicit allowlist, and fail if it omits a new chart policy.
    for (const file of readdirSync(join(dir, 'templates'))) {
      if (/\.(ya?ml|tpl|txt)$/.test(file) && !templates.includes(file))
        throw new Error('Review unlisted Helm template: ' + join(dir, 'templates', file))
    }
    const target = join(stage,source)
    copyFiles(dir, target, ['Chart.yaml', 'values.yaml', ...templates.map(file => 'templates/' + file)])
    if (source === 'chart') {
      copyFiles(dir, target, ['files/pg-entrypoint.sh'])
      const db = 'goverun-database-' + pkg.version + '.tgz'
      copy(join(out, db), join(target, 'charts', db))
    }
    const chart = read(join(target,'Chart.yaml'))
    const name = source === 'chart' ? 'goverun' : 'goverun-' + source
    if (!chart.split('\n').includes('name: ' + name) || !chart.split('\n').includes('version: ' + pkg.version))
      throw new Error(dir + '/Chart.yaml must match ' + name + '@' + pkg.version)
    const values = join(target,'values.yaml')
    writeFileSync(values,read(values).replace('coreImage: ""','coreImage: '+images.core)
      .replace('workerImage: ""',images.builder ? 'workerImage: '+images.builder : 'workerImage: ""')
      .replace('connectorImage: ""','connectorImage: '+images.connector))
    execFileSync('helm',['package',target,'--destination',out],{stdio:'inherit'})
    copy(join(out,name+'-'+pkg.version+'.tgz'),join(dist,'operator',name+'.tgz'))
  }
  // Bundle only the locked driver tree from a clean staging directory, including its licenses.
  execFileSync('npm',['ci','--ignore-scripts','--omit=dev','--no-fund','--no-audit'],{cwd:dist,stdio:'inherit'})
  execFileSync('npm',['pack','--ignore-scripts','--pack-destination',join(out,'npm'),'--loglevel','error'],{cwd:dist,stdio:'inherit'})
  writeFileSync(join(out,'images.json'),JSON.stringify(images,null,2)+'\n')
} finally {
  rmSync(stage,{recursive:true,force:true})
}
