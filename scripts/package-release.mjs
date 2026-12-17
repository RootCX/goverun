// Build the same distribution for a private registry and for a public release.
import { execFileSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve, basename } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'

const [directory, manifest] = process.argv.slice(2)
if (!directory || !manifest) throw new Error('Usage: node scripts/package-release.mjs OUT IMAGES.json')
const out = resolve(directory)
const input = JSON.parse(readFileSync(manifest, 'utf8'))
const images = {}
for (const name of ['core','sql','connector']) {
  images[name] = input[name]
  if (!/^[a-z0-9][a-z0-9._:/-]+@sha256:[a-f0-9]{64}$/.test(images[name]))
    throw new Error(name + ' requires an immutable image reference')
}
process.chdir(fileURLToPath(new URL('../', import.meta.url)))
const read = file => readFileSync(file, 'utf8')
const pkg = JSON.parse(read('cli/package.json'))
if (!/^\d+\.\d+\.\d+$/.test(pkg.version)) throw new Error('Expected a stable version')
const stage = mkdtempSync(join(tmpdir(), 'goverun-package-'))
mkdirSync(join(out,'npm'), { recursive: true })
const dist = join(stage, 'package')
const copy = (from, to) => cpSync(from, to, { recursive: true, filter: path =>
  !['node_modules','.git','.next','dist','__pycache__','.DS_Store','.npmrc'].includes(basename(path))
  && !basename(path).startsWith('.env') })
const save = (path, data) => writeFileSync(join(dist, path), data)
try {
  for (const dir of ['runtime/docker','operator','templates']) mkdirSync(join(dist,dir), { recursive: true })
  for (const file of ['package.json','bin.mjs','remote.mjs','schema.mjs','source.mjs','demo.mjs']) copy('cli/'+file, join(dist,file))
  copy('skills/goverun',join(dist,'skills/goverun'))
  copy('NOTICE',join(dist,'NOTICE'))
  copy('LICENSE.md',join(dist,'LICENSE.md'))
  copy('cli/README.md',join(dist,'README.md'))
  copy('goverun',join(dist,'runtime/goverun'))
  for (const file of ['operator.ts','web.ts'])
    save('runtime/docker/'+file, read('docker/'+file).replaceAll('./goverun ', 'goverun '))
  copy('next',join(dist,'templates/next'))
  copy('playground',join(dist,'runtime/playground'))
  for (const file of ['Dockerfile','.dockerignore','package.json','package-lock.json','next.config.mjs',
    'tsconfig.json','postcss.config.mjs','app/database.ts'])
    copy('next/'+file,join(dist,'runtime/playground/expenses',file))
  copy('crates/rootcx-cli/assets/onprem.py', join(dist,'operator/onprem.py'))
  for (const file of ['recovery','managed_recovery','bootstrap'])
    copy('deploy/onprem/'+file+'.py', join(dist,'operator/'+file+'.py'))
  save('runtime/images.json', JSON.stringify({sql: images.sql}))
  const compose = read('compose.yaml')
    .replace('    build: .\n', '')
    .replaceAll('goverun-core:local', images.core)
    .replaceAll('pull_policy: never', 'pull_policy: missing')
  if (compose.includes('build:') || compose.split(images.core).length !== 3)
    throw new Error('The local distribution must only use prebuilt server images.')
  save('runtime/compose.yaml', compose)
  for (const [source, name] of [['chart','goverun'], ['workload','goverun-workload'], ['database','goverun-database']]) {
    const target = join(stage,name)
    copy('deploy/onprem/'+source,target)
    const chart = join(target,'Chart.yaml')
    const values = join(target,'values.yaml')
    writeFileSync(chart,read(chart).replace('annotations:', 'annotations:\n  org.opencontainers.image.source: https://github.com/RootCX/goverun').replace(/^name: .+$/m,'name: '+name)
      .replace(/^version: .+$/m,'version: '+pkg.version).replace('RootCX shared native application tenant','Goverun tenant'))
    writeFileSync(values,read(values).replace('coreImage: ""','coreImage: '+images.core)
      .replace('connectorImage: ""','connectorImage: '+images.connector))
    execFileSync('helm',['package',target,'--destination',out],{stdio:'inherit'})
    copy(join(out,name+'-'+pkg.version+'.tgz'),join(dist,'operator',name+'.tgz'))
  }
  execFileSync('npm',['pack','--ignore-scripts','--pack-destination',join(out,'npm'),'--loglevel','error'],{cwd:dist,stdio:'inherit'})
  writeFileSync(join(out,'images.json'),JSON.stringify(images,null,2)+'\n')
} finally {
  rmSync(stage,{recursive:true,force:true})
}
